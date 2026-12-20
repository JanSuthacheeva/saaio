//! Every file operation on a store: flow logs, heartbeats, `waits/` and the master's turn

#![allow(
    clippy::disallowed_methods,
    reason = "the store writes its own logs and marks"
)]

use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{Context, Result, bail};

use crate::event::{Event, unix_ms};
use crate::id::{FlowId, SessionId};
use crate::live::{Call, Context as ContextUse, Live};
use crate::private::{self, write_atomic};
use crate::view::MasterTurn;
use crate::wake::Seen;

/// What the waiters keep: each session's waiter pid, deliveries, the master's seen marks.
const WAITS_DIR: &str = "waits";
/// Each flow's hook logs: hooks/<id>/<hook>.log.
const HOOKS_DIR: &str = "hooks";
const SEEN_FILE: &str = "master.seen";
const MASTER_SESSION_FILE: &str = "master.session";
const MASTER_TURN_FILE: &str = "master.turn";
const MASTER_CONTEXT_FILE: &str = "master.context";
const BUSY_TURN: &str = "turn";
const BUSY_TYPED: &str = "typed";

/// One flow's events, its last heartbeat and what its session does now, as read from disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlowLog {
    pub id: FlowId,
    pub events: Vec<Event>,
    pub beat: Option<u64>,
    pub live: Live,
}

/// What tells whether a flow's files changed: the log's size and the newest change of log or heartbeat.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stamp {
    pub modified: SystemTime,
    pub len: u64,
}

impl Stamp {
    /// The file's size and time; None when it is missing or unreadable.
    pub fn of(path: &Path) -> Option<Stamp> {
        let metadata = fs::metadata(path).ok()?;
        Some(Stamp {
            modified: metadata.modified().ok()?,
            len: metadata.len(),
        })
    }
}

/// Whose wait: the master's or a flow's worker's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Waiter {
    Master,
    Flow(FlowId),
}

impl Waiter {
    fn key(&self) -> String {
        match self {
            Waiter::Master => "master".to_string(),
            Waiter::Flow(id) => id.to_string(),
        }
    }
}

/// Whether a session runs a turn, as `waits/<key>.busy` says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Busy {
    /// At its prompt: no busy file.
    Idle,
    /// A hook or `saaio wait` began a turn ("turn", or an empty file an earlier saaio wrote).
    Turn,
    /// The server typed into the pane, or opened it with a first prompt, and no turn began yet
    /// ("typed").
    Typed,
}

#[derive(Debug, Clone)]
pub struct Store {
    root: PathBuf, // holds flows/<id>.jsonl and flows/<id>.alive
}

impl Store {
    /// The store in this folder, as the registry lists it.
    pub fn at(root: PathBuf) -> Store {
        Store { root }
    }

    /// The state directory itself, for server.sock, server.log and master.json.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// A new flow with a fresh UUID v4 and its first event; returns the id.
    pub fn create(&self, first: &Event) -> Result<FlowId> {
        let flows = self.root.join("flows");
        private::create_dir(&flows)
            .with_context(|| format!("could not create flow in {}", flows.display()))?;
        let id = FlowId::generate();
        let mut log = private::options()
            .write(true)
            .create_new(true)
            .open(self.log(id))
            .with_context(|| format!("could not create flow in {}", flows.display()))?;
        writeln!(log, "{}", first.to_line())
            .with_context(|| format!("could not write flow {id}"))?;
        Ok(id)
    }

    /// Appends one event to an existing log.
    pub fn append(&self, id: FlowId, event: &Event) -> Result<()> {
        let mut log = match OpenOptions::new()
            .read(true)
            .append(true)
            .open(self.log(id))
        {
            Ok(log) => log,
            Err(error) if error.kind() == ErrorKind::NotFound => bail!("no flow {id}"),
            Err(error) => return Err(error).with_context(|| format!("could not open flow {id}")),
        };
        let fresh = if torn(&log).with_context(|| format!("could not read flow {id}"))? {
            "\n"
        } else {
            ""
        };
        log.write_all(format!("{fresh}{}\n", event.to_line()).as_bytes())
            .with_context(|| format!("could not write flow {id}"))
    }

    /// Every readable event of one flow, in order.
    pub fn events(&self, id: FlowId) -> Result<Vec<Event>> {
        let log = match fs::read(self.log(id)) {
            Ok(log) => log,
            Err(error) if error.kind() == ErrorKind::NotFound => bail!("no flow {id}"),
            Err(error) => return Err(error).with_context(|| format!("could not read flow {id}")),
        };
        Ok(Event::from_log(&log))
    }

    /// Ids of all flows, by log file name.
    pub fn ids(&self) -> Result<Vec<FlowId>> {
        let flows = self.root.join("flows");
        let entries = match fs::read_dir(&flows) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => {
                return Err(error).with_context(|| format!("could not list {}", flows.display()));
            }
        };
        let mut ids = Vec::new();
        for entry in entries {
            let name = entry
                .with_context(|| format!("could not list {}", flows.display()))?
                .file_name();
            if let Some(id) = name
                .to_string_lossy()
                .strip_suffix(".jsonl")
                .and_then(|stem| FlowId::parse(stem).ok())
            {
                ids.push(id);
            }
        }
        ids.sort();
        Ok(ids)
    }

    /// Every readable flow log, and a warning per log that could not be read.
    pub fn logs(&self) -> (Vec<FlowLog>, Vec<String>) {
        let ids = match self.ids() {
            Ok(ids) => ids,
            Err(error) => return (Vec::new(), vec![format!("{error:#}")]),
        };
        let mut logs = Vec::new();
        let mut warnings = Vec::new();
        for id in ids {
            match self
                .events(id)
                .and_then(|events| Ok((events, self.last_beat(id)?)))
            {
                Ok((events, beat)) => logs.push(FlowLog {
                    id,
                    events,
                    beat,
                    live: Live {
                        call: self.call(id),
                        context: self.context(id),
                    },
                }),
                Err(error) => warnings.push(format!("cannot read {id}: {error:#}")),
            }
        }
        (logs, warnings)
    }

    /// Size of each log and the newest change of it, its heartbeat, its call and its context
    /// use, by flow id.
    pub fn stamps(&self) -> Result<Vec<(FlowId, Stamp)>> {
        let mut stamps = Vec::new();
        for id in self.ids()? {
            let log = match fs::metadata(self.log(id)) {
                Ok(log) => log,
                Err(error) if error.kind() == ErrorKind::NotFound => continue,
                Err(error) => {
                    return Err(error).with_context(|| format!("could not read flow {id}"));
                }
            };
            let changed = |meta: &fs::Metadata| {
                meta.modified()
                    .with_context(|| format!("could not read when flow {id} changed"))
            };
            let mut modified = changed(&log)?;
            for file in [self.alive(id), self.call_file(id), self.context_file(id)] {
                if let Ok(beside) = fs::metadata(file) {
                    modified = modified.max(changed(&beside)?);
                }
            }
            stamps.push((
                id,
                Stamp {
                    modified,
                    len: log.len(),
                },
            ));
        }
        Ok(stamps)
    }

    /// Touches <id>.alive; its mtime is the last heartbeat.
    pub fn beat(&self, id: FlowId) -> Result<()> {
        if !self.log(id).exists() {
            bail!("no flow {id}");
        }
        let alive = private::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.alive(id))
            .with_context(|| format!("could not mark flow {id} alive"))?;
        alive
            .set_modified(SystemTime::now())
            .with_context(|| format!("could not mark flow {id} alive"))
    }

    /// Unix ms of the last heartbeat; None when the flow never sent one.
    pub fn last_beat(&self, id: FlowId) -> Result<Option<u64>> {
        let modified = match fs::metadata(self.alive(id)) {
            Ok(metadata) => metadata.modified()?,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(error).with_context(|| format!("could not read heartbeat of {id}"));
            }
        };
        Ok(Some(unix_ms(modified)))
    }

    /// The tool call the flow's session runs; None when none runs or the file does not parse.
    pub fn call(&self, id: FlowId) -> Option<Call> {
        serde_json::from_str(&fs::read_to_string(self.call_file(id)).ok()?).ok()
    }

    pub fn set_call(&self, id: FlowId, call: &Call) -> Result<()> {
        let text = serde_json::to_string(call).expect("a call serialises");
        self.write_beside(id, &self.call_file(id), &text)
    }

    /// Forgets it, as the call ended.
    pub fn forget_call(&self, id: FlowId) -> Result<()> {
        let file = self.call_file(id);
        match fs::remove_file(&file) {
            Err(error) if error.kind() != ErrorKind::NotFound => {
                Err(error).with_context(|| format!("could not remove {}", file.display()))
            }
            _ => Ok(()),
        }
    }

    /// How full the flow's session's context is; None before its harness said or when the file
    /// does not parse.
    pub fn context(&self, id: FlowId) -> Option<ContextUse> {
        serde_json::from_str(&fs::read_to_string(self.context_file(id)).ok()?).ok()
    }

    pub fn set_context(&self, id: FlowId, context: &ContextUse) -> Result<()> {
        let text = serde_json::to_string(context).expect("a context use serialises");
        self.write_beside(id, &self.context_file(id), &text)
    }

    /// Replaces a file beside the log of a flow that exists.
    fn write_beside(&self, id: FlowId, file: &Path, text: &str) -> Result<()> {
        if !self.log(id).exists() {
            bail!("no flow {id}");
        }
        write_atomic(file, text.as_bytes())
            .with_context(|| format!("could not write {}", file.display()))
    }

    /// Makes `pid` the session's one waiter; an older waiter sees it was replaced.
    pub fn claim_waiter(&self, waiter: &Waiter, pid: u32) -> Result<()> {
        self.write_wait(&format!("{}.pid", waiter.key()), &pid.to_string())
    }

    /// The pid of the session's current waiter.
    pub fn waiter(&self, waiter: &Waiter) -> Option<u32> {
        self.read_wait(&format!("{}.pid", waiter.key()))?
            .trim()
            .parse()
            .ok()
    }

    /// Keeps the digest of the key `waiter`'s pane was handed (waits/<name>.key, 0600).
    pub fn set_key(&self, waiter: &Waiter, digest: &str) -> Result<()> {
        self.write_wait(&format!("{}.key", waiter.key()), digest)
    }

    /// The digest kept for `waiter`, if any.
    pub fn key(&self, waiter: &Waiter) -> Option<String> {
        self.read_wait(&format!("{}.key", waiter.key()))
    }

    /// How many of the master's messages the flow's worker was given.
    pub fn delivered(&self, id: FlowId) -> usize {
        self.read_wait(&format!("{id}.delivered"))
            .and_then(|text| text.trim().parse().ok())
            .unwrap_or(0)
    }

    pub fn set_delivered(&self, id: FlowId, count: usize) -> Result<()> {
        self.write_wait(&format!("{id}.delivered"), &count.to_string())
    }

    /// How many of the flow's queued lines the server typed into its pane.
    pub fn typed(&self, id: FlowId) -> usize {
        self.read_wait(&format!("{id}.typed"))
            .and_then(|text| text.trim().parse().ok())
            .unwrap_or(0)
    }

    pub fn set_typed(&self, id: FlowId, count: usize) -> Result<()> {
        self.write_wait(&format!("{id}.typed"), &count.to_string())
    }

    /// Keeps the pid of the agent the server started in the flow's pane (waits/<id>.agent).
    pub fn set_agent(&self, id: FlowId, pid: u32) -> Result<()> {
        self.write_wait(&format!("{id}.agent"), &pid.to_string())
    }

    /// The pid of the agent in the flow's pane, as the server last started it.
    pub fn agent(&self, id: FlowId) -> Option<u32> {
        self.read_wait(&format!("{id}.agent"))
            .and_then(|text| text.trim().parse().ok())
    }

    /// Marks the session as running a turn, as typed into by the server, or as idle at its
    /// prompt: the server types news and queued lines only into an idle one.
    pub fn set_busy(&self, waiter: &Waiter, busy: Busy) -> Result<()> {
        let name = format!("{}.busy", waiter.key());
        match busy {
            Busy::Idle => self.remove_wait(&name),
            Busy::Turn => self.write_wait(&name, BUSY_TURN),
            Busy::Typed => self.write_wait(&name, BUSY_TYPED),
        }
    }

    pub fn busy(&self, waiter: &Waiter) -> Busy {
        match self.read_wait(&format!("{}.busy", waiter.key())) {
            None => Busy::Idle,
            Some(text) if text.trim() == BUSY_TYPED => Busy::Typed,
            Some(_) => Busy::Turn,
        }
    }

    /// The master's own session id, for a harness that picks it itself (Codex).
    pub fn set_master_session(&self, id: SessionId) -> Result<()> {
        self.write_wait(MASTER_SESSION_FILE, &id.to_string())
    }

    /// Forgets the master's session, as a fresh master starts a new one.
    pub fn forget_master_session(&self) -> Result<()> {
        self.remove_wait(MASTER_SESSION_FILE)
    }

    /// The master's session; None when it has none or its file holds no id.
    pub fn master_session(&self) -> Option<SessionId> {
        SessionId::parse(self.read_wait(MASTER_SESSION_FILE)?.trim()).ok()
    }

    /// The master's turn; None before its first hook or when the file does not parse.
    pub fn master_turn(&self) -> Option<MasterTurn> {
        serde_json::from_str(&self.read_wait(MASTER_TURN_FILE)?).ok()
    }

    pub fn set_master_turn(&self, turn: &MasterTurn) -> Result<()> {
        let text = serde_json::to_string(turn).expect("a master turn serialises");
        self.write_wait(MASTER_TURN_FILE, &text)
    }

    /// Forgets it, as a master process starts without a turn.
    pub fn forget_master_turn(&self) -> Result<()> {
        self.remove_wait(MASTER_TURN_FILE)
    }

    /// How full the master's context is; None before its harness said or when the file does not
    /// parse.
    pub fn master_context(&self) -> Option<ContextUse> {
        serde_json::from_str(&self.read_wait(MASTER_CONTEXT_FILE)?).ok()
    }

    pub fn set_master_context(&self, context: &ContextUse) -> Result<()> {
        let text = serde_json::to_string(context).expect("a context use serialises");
        self.write_wait(MASTER_CONTEXT_FILE, &text)
    }

    /// Forgets it, as a master process starts without a context reading.
    pub fn forget_master_context(&self) -> Result<()> {
        self.remove_wait(MASTER_CONTEXT_FILE)
    }

    /// What the master was last woken for; None before its first wake.
    pub fn seen(&self) -> Option<Seen> {
        serde_json::from_str(&self.read_wait(SEEN_FILE)?).ok()
    }

    pub fn set_seen(&self, seen: &Seen) -> Result<()> {
        let text = serde_json::to_string(seen).expect("seen marks serialise");
        self.write_wait(SEEN_FILE, &text)
    }

    /// Where the flow's last run of the hook named `hook` wrote: hooks/<id>/<hook>.log.
    pub fn hook_log(&self, id: FlowId, hook: &str) -> PathBuf {
        self.root
            .join(HOOKS_DIR)
            .join(id.to_string())
            .join(format!("{hook}.log"))
    }

    /// Deletes the log, the heartbeat, call and context files, what its waiter kept and
    /// hooks/<id>/.
    pub fn remove(&self, id: FlowId) -> Result<()> {
        match fs::remove_file(self.log(id)) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => bail!("no flow {id}"),
            Err(error) => return Err(error).with_context(|| format!("could not remove flow {id}")),
        }
        let waits = self.root.join(WAITS_DIR);
        for file in [
            self.alive(id),
            self.call_file(id),
            self.context_file(id),
            waits.join(format!("{id}.pid")),
            waits.join(format!("{id}.delivered")),
            waits.join(format!("{id}.typed")),
            waits.join(format!("{id}.busy")),
            waits.join(format!("{id}.key")),
            waits.join(format!("{id}.agent")),
        ] {
            if let Err(error) = fs::remove_file(&file)
                && error.kind() != ErrorKind::NotFound
            {
                return Err(error).with_context(|| format!("could not remove {}", file.display()));
            }
        }
        let hooks = self.root.join(HOOKS_DIR).join(id.to_string());
        match fs::remove_dir_all(&hooks) {
            Err(error) if error.kind() != ErrorKind::NotFound => {
                Err(error).with_context(|| format!("could not remove {}", hooks.display()))
            }
            _ => Ok(()),
        }
    }

    fn read_wait(&self, name: &str) -> Option<String> {
        fs::read_to_string(self.root.join(WAITS_DIR).join(name)).ok()
    }

    fn remove_wait(&self, name: &str) -> Result<()> {
        let file = self.root.join(WAITS_DIR).join(name);
        match fs::remove_file(&file) {
            Err(error) if error.kind() != ErrorKind::NotFound => {
                Err(error).with_context(|| format!("could not remove {}", file.display()))
            }
            _ => Ok(()),
        }
    }

    fn write_wait(&self, name: &str, text: &str) -> Result<()> {
        let waits = self.root.join(WAITS_DIR);
        private::create_dir(&waits)
            .with_context(|| format!("could not create {}", waits.display()))?;
        let file = waits.join(name);
        write_atomic(&file, text.as_bytes())
            .with_context(|| format!("could not write {}", file.display()))
    }

    fn log(&self, id: FlowId) -> PathBuf {
        self.root.join("flows").join(format!("{id}.jsonl"))
    }

    fn alive(&self, id: FlowId) -> PathBuf {
        self.root.join("flows").join(format!("{id}.alive"))
    }

    fn call_file(&self, id: FlowId) -> PathBuf {
        self.root.join("flows").join(format!("{id}.call"))
    }

    fn context_file(&self, id: FlowId) -> PathBuf {
        self.root.join("flows").join(format!("{id}.context"))
    }
}

/// The log ends inside a line, a write a crash cut short: its last byte is not a newline.
fn torn(log: &File) -> std::io::Result<bool> {
    let len = log.metadata()?.len();
    if len == 0 {
        return Ok(false);
    }
    let mut last = [0];
    log.read_exact_at(&mut last, len - 1)?;
    Ok(last != *b"\n")
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;
    use crate::event::EventKind;
    use crate::fixtures;
    use crate::view::{MasterTurn, State};
    use crate::wake::Mark;

    #[test]
    fn stamps_a_file_by_size_and_none_when_missing() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("config.toml");
        assert_eq!(Stamp::of(&path), None);
        fs::write(&path, "abc").unwrap();
        assert_eq!(Stamp::of(&path).map(|stamp| stamp.len), Some(3));
    }

    fn started() -> Event {
        fixtures::started("shop-221", "SHOP-221")
    }

    #[test]
    fn reads_every_log_with_its_heartbeat() {
        let dir = TempDir::new().unwrap();
        let store = Store::at(dir.path().to_path_buf());
        let first = store.create(&started()).unwrap();
        let second = store.create(&started()).unwrap();
        store.beat(second).unwrap();

        let (logs, warnings) = store.logs();

        assert_eq!(warnings, [] as [String; 0]);
        assert_eq!(logs.len(), 2);
        let log = |id: FlowId| logs.iter().find(|log| log.id == id).unwrap();
        assert_eq!(log(first).events, vec![started()]);
        assert_eq!(log(first).beat, None);
        assert!(log(second).beat.is_some());
    }

    #[test]
    fn a_stamp_changes_with_an_event_or_a_heartbeat() {
        let dir = TempDir::new().unwrap();
        let store = Store::at(dir.path().to_path_buf());
        let id = store.create(&started()).unwrap();
        let stamp = |store: &Store| store.stamps().unwrap()[0].1;

        let before = stamp(&store);
        store.append(id, &started()).unwrap();
        let appended = stamp(&store);
        std::thread::sleep(std::time::Duration::from_millis(20));
        store.beat(id).unwrap();
        let beaten = stamp(&store);

        assert!(appended.len > before.len);
        assert!(beaten.modified > appended.modified);
        assert_eq!(beaten.len, appended.len);
    }

    #[test]
    fn creates_a_flow_and_appends_to_it_in_order() {
        let dir = TempDir::new().unwrap();
        let store = Store::at(dir.path().to_path_buf());

        let id = store.create(&started()).unwrap();
        let working = Event::new(2, EventKind::Working);
        store.append(id, &working).unwrap();

        assert_eq!(store.events(id).unwrap(), vec![started(), working]);
        assert_eq!(store.ids().unwrap(), vec![id]);
    }

    #[test]
    fn refuses_to_append_to_a_flow_that_does_not_exist() {
        let dir = TempDir::new().unwrap();
        let store = Store::at(dir.path().to_path_buf());

        let error = store
            .append(
                fixtures::flow_id("nope"),
                &Event::new(1, EventKind::Working),
            )
            .unwrap_err();

        assert_eq!(
            error.to_string(),
            format!("no flow {}", fixtures::flow_id("nope"))
        );
        assert!(!dir.path().join("flows/nope.jsonl").exists());
    }

    #[test]
    fn skips_unreadable_lines_when_reading_events() {
        let dir = TempDir::new().unwrap();
        let store = Store::at(dir.path().to_path_buf());
        let id = store.create(&started()).unwrap();
        let log = dir.path().join("flows").join(format!("{id}.jsonl"));
        let mut text = fs::read_to_string(&log).unwrap();
        text.push_str("garbage\n{\"v\":9,\"at\":3,\"kind\":\"working\"}\n");
        fs::write(&log, text).unwrap();

        assert_eq!(store.events(id).unwrap(), vec![started()]);
    }

    #[test]
    fn appends_after_a_line_a_crash_cut_short_on_a_line_of_its_own() {
        let dir = TempDir::new().unwrap();
        let store = Store::at(dir.path().to_path_buf());
        let id = store.create(&started()).unwrap();
        let log = dir.path().join("flows").join(format!("{id}.jsonl"));
        let mut text = fs::read_to_string(&log).unwrap();
        text.push_str(r#"{"v":1,"at":7,"ki"#);
        fs::write(&log, text).unwrap();
        let working = Event::new(8, EventKind::Working);

        store.append(id, &working).unwrap();

        assert_eq!(store.events(id).unwrap(), vec![started(), working]);
    }

    #[test]
    fn reads_a_log_a_crash_cut_inside_a_character() {
        let dir = TempDir::new().unwrap();
        let store = Store::at(dir.path().to_path_buf());
        let id = store.create(&started()).unwrap();
        let log = dir.path().join("flows").join(format!("{id}.jsonl"));
        let mut bytes = fs::read(&log).unwrap();
        bytes.extend_from_slice(&r#"{"v":1,"at":7,"kind":"blocked","reason":"é"#.as_bytes()[..42]);
        fs::write(&log, bytes).unwrap();

        assert_eq!(store.events(id).unwrap(), vec![started()]);
    }

    #[test]
    fn remembers_the_last_heartbeat_of_a_flow() {
        let dir = TempDir::new().unwrap();
        let store = Store::at(dir.path().to_path_buf());
        let id = store.create(&started()).unwrap();
        assert_eq!(store.last_beat(id).unwrap(), None);

        let before = now_ms();
        store.beat(id).unwrap();
        let beat = store.last_beat(id).unwrap().unwrap();

        assert!(
            beat + 1_000 >= before && beat <= now_ms() + 1_000,
            "{beat} vs {before}"
        );
    }

    #[test]
    fn refuses_a_heartbeat_for_a_flow_that_does_not_exist() {
        let dir = TempDir::new().unwrap();
        let store = Store::at(dir.path().to_path_buf());

        let nope = fixtures::flow_id("nope");
        assert_eq!(
            store.beat(nope).unwrap_err().to_string(),
            format!("no flow {nope}")
        );
    }

    #[test]
    fn keeps_a_flows_call_and_context_use_beside_its_log() {
        let dir = TempDir::new().unwrap();
        let store = Store::at(dir.path().to_path_buf());
        let id = store.create(&started()).unwrap();
        let call = Call {
            id: "toolu_1".into(),
            text: "running cargo test".into(),
            at: 5,
        };
        let context = ContextUse::of(41, 100, 6).unwrap();
        assert_eq!((store.call(id), store.context(id)), (None, None));

        store.set_call(id, &call).unwrap();
        store.set_context(id, &context).unwrap();

        assert_eq!(store.call(id), Some(call.clone()));
        assert_eq!(store.context(id), Some(context));
        let (logs, _) = store.logs();
        assert_eq!(
            logs[0].live,
            Live {
                call: Some(call),
                context: Some(context)
            }
        );

        store.forget_call(id).unwrap();
        store.forget_call(id).unwrap();
        assert_eq!(store.call(id), None);

        fs::write(dir.path().join(format!("flows/{id}.context")), "{\"perc").unwrap();
        assert_eq!(store.context(id), None, "a file that does not parse");
    }

    #[test]
    fn keeps_no_call_or_context_use_for_a_flow_that_does_not_exist() {
        let dir = TempDir::new().unwrap();
        let store = Store::at(dir.path().to_path_buf());
        let id = fixtures::flow_id("gone");
        fs::create_dir_all(dir.path().join("flows")).unwrap();
        let call = Call {
            id: "1".into(),
            text: "x".into(),
            at: 0,
        };

        assert!(store.set_call(id, &call).is_err());
        assert!(
            store
                .set_context(id, &ContextUse::of(1, 2, 0).unwrap())
                .is_err()
        );
        assert_eq!(fs::read_dir(dir.path().join("flows")).unwrap().count(), 0);
    }

    #[test]
    fn a_stamp_changes_with_a_call_and_a_context_use() {
        let dir = TempDir::new().unwrap();
        let store = Store::at(dir.path().to_path_buf());
        let id = store.create(&started()).unwrap();
        let stamp = || store.stamps().unwrap()[0].1;
        let first = stamp();
        let later = |file: &str, by: u64| {
            let file = File::options()
                .write(true)
                .open(dir.path().join(format!("flows/{id}.{file}")))
                .unwrap();
            file.set_modified(first.modified + std::time::Duration::from_secs(by))
                .unwrap();
        };

        store
            .set_call(
                id,
                &Call {
                    id: "1".into(),
                    text: "x".into(),
                    at: 0,
                },
            )
            .unwrap();
        later("call", 10);
        let called = stamp();
        assert!(called.modified > first.modified, "a call");

        store
            .set_context(id, &ContextUse::of(1, 2, 0).unwrap())
            .unwrap();
        later("context", 20);
        assert!(stamp().modified > called.modified, "a context use");
    }

    #[test]
    fn keeps_the_masters_session() {
        let dir = TempDir::new().unwrap();
        let store = Store::at(dir.path().to_path_buf());

        assert_eq!(store.master_session(), None);
        let session = SessionId::generate();
        store.set_master_session(session).unwrap();
        assert_eq!(store.master_session(), Some(session));

        fs::write(dir.path().join("waits/master.session"), "01a1").unwrap();
        assert_eq!(store.master_session(), None, "a file that holds no id");
    }

    #[test]
    fn keeps_and_forgets_the_masters_turn() {
        let dir = TempDir::new().unwrap();
        let store = Store::at(dir.path().to_path_buf());
        let turn = MasterTurn {
            state: State::Waiting,
            at: 1_792_157_011_000,
        };

        assert_eq!(store.master_turn(), None);
        store.set_master_turn(&turn).unwrap();
        assert_eq!(store.master_turn(), Some(turn));
        assert_eq!(
            fs::read_to_string(dir.path().join("waits/master.turn")).unwrap(),
            r#"{"state":"waiting","at":1792157011000}"#
        );

        store.forget_master_turn().unwrap();
        store.forget_master_turn().unwrap();
        assert_eq!(store.master_turn(), None, "forgetting twice is no error");
    }

    #[test]
    fn a_master_turn_that_does_not_parse_is_none() {
        let dir = TempDir::new().unwrap();
        let store = Store::at(dir.path().to_path_buf());
        fs::create_dir_all(dir.path().join("waits")).unwrap();
        fs::write(dir.path().join("waits/master.turn"), "{\"state\":").unwrap();

        assert_eq!(store.master_turn(), None);
    }

    #[test]
    fn keeps_and_forgets_the_masters_context() {
        let dir = TempDir::new().unwrap();
        let store = Store::at(dir.path().to_path_buf());
        let context = ContextUse {
            percent: 42,
            tokens: 84_000,
            at: 9,
            exact: true,
        };

        assert_eq!(store.master_context(), None);
        store.set_master_context(&context).unwrap();
        assert_eq!(store.master_context(), Some(context));
        assert_eq!(
            fs::read_to_string(dir.path().join("waits/master.context")).unwrap(),
            r#"{"percent":42,"tokens":84000,"at":9,"exact":true}"#
        );

        store.forget_master_context().unwrap();
        store.forget_master_context().unwrap();
        assert_eq!(store.master_context(), None, "forgetting twice is no error");

        fs::write(dir.path().join("waits/master.context"), "{\"percent\":").unwrap();
        assert_eq!(store.master_context(), None, "a file that does not parse");
    }

    #[test]
    fn removes_the_log_the_heartbeat_and_the_hook_logs() {
        let dir = TempDir::new().unwrap();
        let store = Store::at(dir.path().to_path_buf());
        let id = store.create(&started()).unwrap();
        store.beat(id).unwrap();
        let log = store.hook_log(id, "setup");
        assert_eq!(log, dir.path().join(format!("hooks/{id}/setup.log")));
        private::create_fresh(&log).unwrap();
        let call = Call {
            id: "1".into(),
            text: "x".into(),
            at: 0,
        };
        store.set_call(id, &call).unwrap();
        store
            .set_context(id, &ContextUse::of(1, 2, 0).unwrap())
            .unwrap();

        store.remove(id).unwrap();

        assert_eq!(fs::read_dir(dir.path().join("flows")).unwrap().count(), 0);
        assert_eq!(store.ids().unwrap(), Vec::<FlowId>::new());
        assert_eq!(store.last_beat(id).unwrap(), None);
        assert!(!dir.path().join(format!("hooks/{id}")).exists());
        assert_eq!(
            store.remove(id).unwrap_err().to_string(),
            format!("no flow {id}")
        );
    }

    fn now_ms() -> u64 {
        unix_ms(SystemTime::now())
    }

    #[test]
    fn lists_no_ids_before_any_flow_exists() {
        let dir = TempDir::new().unwrap();
        let store = Store::at(dir.path().join("missing"));

        assert_eq!(store.ids().unwrap(), Vec::<FlowId>::new());
    }

    #[test]
    fn lists_only_logs_named_by_an_id() {
        let dir = TempDir::new().unwrap();
        let store = Store::at(dir.path().to_path_buf());
        let id = store.create(&started()).unwrap();
        fs::write(dir.path().join("flows/notes.jsonl"), "").unwrap();
        fs::write(
            dir.path().join(format!(
                "flows/{}.jsonl",
                FlowId::generate().to_string().to_uppercase()
            )),
            "",
        )
        .unwrap();

        assert_eq!(store.ids().unwrap(), vec![id]);
        assert_eq!(store.logs().1, [] as [String; 0]);
    }

    #[test]
    fn the_last_waiter_to_claim_a_session_is_its_waiter() {
        let dir = TempDir::new().unwrap();
        let store = Store::at(dir.path().to_path_buf());
        let worker = Waiter::Flow(fixtures::flow_id("7f3c"));

        assert_eq!(store.waiter(&worker), None);
        store.claim_waiter(&worker, 41).unwrap();
        store.claim_waiter(&Waiter::Master, 7).unwrap();
        store.claim_waiter(&worker, 42).unwrap();

        assert_eq!(store.waiter(&worker), Some(42));
        assert_eq!(store.waiter(&Waiter::Master), Some(7));
    }

    #[test]
    fn remembers_what_was_delivered_and_what_the_master_saw() {
        let dir = TempDir::new().unwrap();
        let store = Store::at(dir.path().to_path_buf());

        let id = fixtures::flow_id("7f3c");
        assert_eq!(store.delivered(id), 0);
        store.set_delivered(id, 3).unwrap();
        assert_eq!(store.delivered(id), 3);

        assert_eq!(store.typed(id), 0);
        store.set_typed(id, 2).unwrap();
        assert_eq!(store.typed(id), 2);

        assert_eq!(store.seen(), None);
        let seen = Seen::from([(
            id,
            Mark {
                state: State::Waiting,
                changed_at: 5,
                setup_failed: Some(4),
            },
        )]);
        store.set_seen(&seen).unwrap();
        assert_eq!(store.seen(), Some(seen));
    }

    #[test]
    fn marks_a_session_idle_running_a_turn_or_typed_into() {
        let dir = TempDir::new().unwrap();
        let store = Store::at(dir.path().to_path_buf());
        let id = fixtures::flow_id("7f3c");
        let worker = Waiter::Flow(id);
        let busy = dir.path().join(format!("waits/{id}.busy"));

        assert_eq!(store.busy(&worker), Busy::Idle);
        store.set_busy(&worker, Busy::Typed).unwrap();
        assert_eq!(store.busy(&worker), Busy::Typed);
        store.set_busy(&worker, Busy::Turn).unwrap();
        assert_eq!(store.busy(&worker), Busy::Turn);
        store.set_busy(&worker, Busy::Idle).unwrap();
        assert_eq!(store.busy(&worker), Busy::Idle);
        assert!(!busy.exists());
        store.set_busy(&worker, Busy::Idle).unwrap();

        fs::write(&busy, "").unwrap();
        assert_eq!(
            store.busy(&worker),
            Busy::Turn,
            "the empty file an earlier saaio wrote"
        );
    }

    #[test]
    fn removing_a_flow_forgets_its_waiter_deliveries_typed_lines_and_agent() {
        let dir = TempDir::new().unwrap();
        let store = Store::at(dir.path().to_path_buf());
        let id = store.create(&started()).unwrap();
        store.claim_waiter(&Waiter::Flow(id), 9).unwrap();
        store.set_delivered(id, 2).unwrap();
        fs::write(dir.path().join(format!("waits/{id}.typed")), "1").unwrap();
        store.set_key(&Waiter::Flow(id), "d1g35t").unwrap();
        store.set_agent(id, 4242).unwrap();
        assert_eq!(store.agent(id), Some(4242));

        store.remove(id).unwrap();

        assert_eq!(store.agent(id), None);

        assert_eq!(store.key(&Waiter::Flow(id)), None);
        assert_eq!(store.waiter(&Waiter::Flow(id)), None);
        assert_eq!(store.delivered(id), 0);
        assert_eq!(store.typed(id), 0);
    }

    mod properties {
        use proptest::prelude::*;

        use super::*;
        use crate::strategies;

        proptest! {
            #[test]
            fn a_log_cut_anywhere_keeps_every_whole_event_and_the_next(
                events in prop::collection::vec(strategies::event(), 1..=6),
                cut in any::<prop::sample::Index>(),
                next in strategies::event(),
            ) {
                let dir = TempDir::new().unwrap();
                let store = Store::at(dir.path().to_path_buf());
                let id = store.create(&events[0]).unwrap();
                for event in &events[1..] {
                    store.append(id, event).unwrap();
                }
                let log = dir.path().join("flows").join(format!("{id}.jsonl"));
                let len = fs::metadata(&log).unwrap().len() as usize;
                let cut = cut.index(len + 1);
                OpenOptions::new().write(true).open(&log).unwrap().set_len(cut as u64).unwrap();

                store.append(id, &next).unwrap();

                let mut end = 0;
                let mut whole = events
                    .into_iter()
                    .take_while(|event| {
                        end += event.to_line().len();
                        let kept = end <= cut;
                        end += 1;
                        kept
                    })
                    .collect::<Vec<_>>();
                whole.push(next);
                prop_assert_eq!(store.events(id).unwrap(), whole);
            }
        }
    }
}

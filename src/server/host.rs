//! `Host`: every pane's PTY, the process in it and the `Terminal` showing its screen

use std::collections::BTreeMap;
use std::fmt;
use std::io::{ErrorKind, Read};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use portable_pty::{CommandBuilder, MasterPty, PtyPair, PtySize, native_pty_system};
use rustix::process::{Pid, Signal, kill_process_group};

use super::backlog::Backlog;
use super::pane_input::PaneInput;
use crate::launch::pane::PaneSpec;
use crate::program_status::{Report, Startup};
use crate::proto::{Frame, PaneInfo, PaneKey, PaneStatus, Size};
use crate::server::terminal::Terminal;
use crate::text::short_duration;
use crate::threads;

/// Lines of scrollback each pane keeps.
const HISTORY: usize = 10_000;
/// How long a closed pane gets to exit after SIGHUP before SIGKILL.
const CLOSE_GRACE: Duration = Duration::from_secs(3);
/// How long an exit waits for the last output still in the PTY.
const DRAIN: Duration = Duration::from_millis(500);
/// How long a pseudo-terminal gets to open.
const OPEN_LIMIT: Duration = Duration::from_secs(10);

/// How often a pseudo-terminal that fails to open is tried.
const OPEN_TRIES: usize = 3;

/// How a pseudo-terminal opens: the system's, or a stand-in in tests.
type OpenPty = Arc<dyn Fn(PtySize) -> Result<PtyPair> + Send + Sync>;

/// What a pane's output carried besides its screen.
#[derive(Debug, Default)]
pub struct Fed {
    /// The text the program copied (OSC 52).
    pub copied: Option<String>,
    /// Its status reports (OSC 7501), in order; None for a `clear`.
    pub statuses: Vec<Option<Report>>,
    /// Its startup dialogs' records (OSC 7501 `id=startup/<dialog>`), in order.
    pub startups: Vec<Startup>,
}

/// What the pane threads report to the thread that owns the Host.
#[derive(Debug, PartialEq, Eq)]
pub enum HostEvent {
    Output(PaneKey, Vec<u8>),
    Exited(PaneKey, Option<u32>),
}

/// Every pane: a PTY, the process in it and the Terminal showing its screen.
pub struct Host {
    panes: BTreeMap<PaneKey, Pane>,
    size: Size,
    events: Sender<HostEvent>,
    /// Output the panes' readers sent and feed has not taken yet.
    backlog: Arc<Backlog>,
    open_pty: OpenPty,
    open_limit: Duration,
}

/// No reader waits on a Host that will feed nothing more.
impl Drop for Host {
    fn drop(&mut self) {
        self.backlog.close();
    }
}

#[derive(Debug)]
struct Pane {
    term: Terminal,
    process: Option<Process>,
    status: PaneStatus,
    closing: bool,
}

struct Process {
    master: Box<dyn MasterPty + Send>,
    input: PaneInput,
    pid: Pid,
    exited: Arc<Exit>,
}

/// Whether a pane's process has exited, for the close thread to wait on.
#[derive(Debug, Default)]
struct Exit {
    exited: Mutex<bool>,
    changed: Condvar,
}

impl Exit {
    fn set(&self) {
        *self.exited.lock().unwrap_or_else(PoisonError::into_inner) = true;
        self.changed.notify_all();
    }

    /// Waits at most `limit` for the exit; whether it came.
    fn within(&self, limit: Duration) -> bool {
        let exited = self.exited.lock().unwrap_or_else(PoisonError::into_inner);
        let (exited, _) = self
            .changed
            .wait_timeout_while(exited, limit, |exited| !*exited)
            .unwrap_or_else(PoisonError::into_inner);
        *exited
    }
}

impl Process {
    /// Lets go of a process that exited, and of the input it never read.
    fn end(self) {
        let Process { master, input, .. } = self;
        match master.as_raw_fd() {
            Some(fd) => input.abandon(fd),
            None => drop(input),
        }
    }
}

impl fmt::Debug for Process {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.debug_struct("Process")
            .field("pid", &self.pid)
            .field("exited", &self.exited)
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for Host {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.debug_struct("Host")
            .field("panes", &self.panes)
            .field("size", &self.size)
            .field("open_limit", &self.open_limit)
            .finish_non_exhaustive()
    }
}

impl Host {
    pub fn new(size: Size, events: Sender<HostEvent>) -> Host {
        Host {
            panes: BTreeMap::new(),
            size,
            events,
            backlog: Arc::default(),
            open_pty: Arc::new(system_pty),
            open_limit: OPEN_LIMIT,
        }
    }

    #[cfg(test)]
    fn with_pty(
        size: Size,
        events: Sender<HostEvent>,
        open_pty: OpenPty,
        open_limit: Duration,
    ) -> Host {
        let mut host = Host::new(size, events);
        host.open_pty = open_pty;
        host.open_limit = open_limit;
        host
    }

    /// Spawns the child in a new PTY with a reader and a waiter thread; its pid. On Err the pane is
    /// kept as Failed.
    pub fn open(&mut self, spec: &PaneSpec) -> Result<u32> {
        if self.is_running(&spec.key) {
            bail!("{} is already running", spec.key);
        }
        let key = spec.key;
        match self.spawn(spec) {
            Ok(process) => {
                let pid = process.pid.as_raw_nonzero().get().cast_unsigned();
                self.panes.insert(
                    key,
                    Pane {
                        term: Terminal::new(self.size, HISTORY),
                        process: Some(process),
                        status: PaneStatus::Running,
                        closing: false,
                    },
                );
                Ok(pid)
            }
            Err(error) => {
                self.fail(key, format!("{error:#}"));
                Err(error)
            }
        }
    }

    pub fn is_running(&self, key: &PaneKey) -> bool {
        self.panes
            .get(key)
            .is_some_and(|pane| pane.status == PaneStatus::Running)
    }

    /// Keeps a pane that could not be opened, with the reason shown in it.
    pub fn fail(&mut self, key: PaneKey, reason: String) {
        let mut term = Terminal::new(self.size, 0);
        term.feed(format!("\x1b[?25l{reason}").as_bytes());
        self.panes.insert(
            key,
            Pane {
                term,
                process: None,
                status: PaneStatus::Failed { reason },
                closing: false,
            },
        );
    }

    /// Feeds output into the pane's Terminal and writes the Terminal's replies (DA, DSR, the
    /// status query's answer) back to the PTY; what else the output carried.
    pub fn feed(&mut self, key: &PaneKey, bytes: &[u8]) -> Fed {
        self.backlog.fed(bytes.len());
        let Some(pane) = self.panes.get_mut(key) else {
            return Fed::default();
        };
        pane.term.feed(bytes);
        let replies = pane.term.replies();
        if let Some(process) = pane.process.as_mut()
            && !replies.is_empty()
        {
            let _ = process.input.send(&replies);
        }
        Fed {
            copied: pane.term.copied(),
            statuses: pane.term.statuses(),
            startups: pane.term.startups(),
        }
    }

    /// Writes input to a running pane; Ok without writing to an exited one.
    pub fn write(&mut self, key: &PaneKey, bytes: &[u8]) -> Result<()> {
        let Some(pane) = self.panes.get_mut(key) else {
            return Ok(());
        };
        if pane.status != PaneStatus::Running {
            return Ok(());
        }
        if let Some(process) = pane.process.as_mut() {
            process
                .input
                .send(bytes)
                .with_context(|| format!("could not write to {key}"))?;
        }
        Ok(())
    }

    /// Every pane to the same size, PTY and Terminal.
    pub fn resize(&mut self, size: Size) {
        if size == self.size {
            return;
        }
        self.size = size;
        for pane in self.panes.values_mut() {
            pane.term.resize(size);
            if let Some(process) = &pane.process {
                let _ = process.master.resize(pty_size(size));
            }
        }
    }

    pub fn exited(&mut self, key: &PaneKey, code: Option<u32>) {
        let Some(pane) = self.panes.get_mut(key) else {
            return;
        };
        if let Some(process) = pane.process.take() {
            process.end();
        }
        if pane.closing {
            self.panes.remove(key);
            return;
        }
        pane.status = PaneStatus::Exited { code };
    }

    /// SIGHUP to the child's process group, SIGKILL after 3 s; the pane is gone once it exits.
    pub fn close(&mut self, key: &PaneKey) {
        let Some(pane) = self.panes.get_mut(key) else {
            return;
        };
        let Some(process) = &pane.process else {
            self.panes.remove(key);
            return;
        };
        pane.closing = true;
        let pid = process.pid;
        let exited = process.exited.clone();
        signal_group(pid, Signal::HUP);
        let grace = threads::spawn(format!("pane {key} close"), move || {
            if !exited.within(CLOSE_GRACE) {
                signal_group(pid, Signal::KILL);
            }
        });
        // Without a thread to wait out the grace, the pane gets none.
        if grace.is_err() {
            signal_group(pid, Signal::KILL);
        }
    }

    /// The pane's rows: all when full, else the damaged ones; scrolled back by history lines,
    /// at most as far as the history goes (the frame says how far that was).
    pub fn frame(&mut self, key: &PaneKey, full: bool, history: Option<u32>) -> Option<Frame> {
        let pane = self.panes.get_mut(key)?;
        let damaged = pane.term.damaged();
        let rows: Vec<u16> = if full || history.is_some() {
            (0..self.size.rows).collect()
        } else {
            damaged
        };
        let history = history.map(|back| back.min(pane.term.history_len()));
        let back = history.unwrap_or(0);
        Some(Frame {
            key: *key,
            full: full || history.is_some(),
            rows: rows
                .into_iter()
                .map(|row| (row, pane.term.row(row, back)))
                .collect(),
            cursor: if history.is_some() {
                None
            } else {
                pane.term.cursor()
            },
            modes: pane.term.modes(),
            history,
        })
    }

    /// Where the pane stands; None when there is no such pane.
    pub fn status(&self, key: &PaneKey) -> Option<&PaneStatus> {
        self.panes.get(key).map(|pane| &pane.status)
    }

    /// A bounded plain-text tail of one pane's visible output.
    pub fn output_tail(&self, key: &PaneKey, max_lines: usize, max_chars: usize) -> Option<String> {
        self.panes
            .get(key)
            .map(|pane| pane.term.output_tail(max_lines, max_chars))
    }

    pub fn keys(&self) -> impl Iterator<Item = &PaneKey> {
        self.panes.keys()
    }

    pub fn any_running(&self) -> bool {
        self.panes
            .values()
            .any(|pane| pane.status == PaneStatus::Running)
    }

    pub fn panes(&self) -> Vec<PaneInfo> {
        self.panes
            .iter()
            .map(|(key, pane)| PaneInfo {
                key: *key,
                status: pane.status.clone(),
            })
            .collect()
    }

    /// When the pane's open synchronized update times out, if it has one open.
    pub fn sync_deadline(&self, key: &PaneKey) -> Option<Instant> {
        self.panes.get(key)?.term.sync_deadline()
    }

    /// Ends synchronized updates their programs left open too long.
    pub fn expire_sync(&mut self) {
        for pane in self.panes.values_mut() {
            pane.term.expire_sync();
        }
    }

    fn spawn(&self, spec: &PaneSpec) -> Result<Process> {
        let (program, args) = spec.argv.split_first().context("empty command")?;
        let pair = open_in_time(
            &self.open_pty,
            pty_size(self.size),
            self.open_limit,
            spec.key,
        )
        .context("could not open a pseudo-terminal")?;
        let mut command = CommandBuilder::new(program);
        command.args(args);
        command.cwd(&spec.cwd);
        for (name, value) in &spec.env {
            command.env(name, value);
        }
        let mut child = pair
            .slave
            .spawn_command(command)
            .with_context(|| format!("could not start {program}"))?;
        drop(pair.slave);
        let id = child
            .process_id()
            .context("the started process has no id")?;
        let pid = i32::try_from(id)
            .ok()
            .and_then(Pid::from_raw)
            .with_context(|| format!("pid {id} is out of range"))?;
        let mut reader = pair.master.try_clone_reader()?;
        let input = match PaneInput::start(&spec.key, pair.master.take_writer()?) {
            Ok(input) => input,
            Err(error) => {
                let _ = child.kill();
                return Err(error).context("could not start the thread that writes to the pane");
            }
        };
        let exited = Arc::new(Exit::default());

        let (drained_tx, drained_rx) = mpsc::channel::<()>();
        let events = self.events.clone();
        let backlog = Arc::clone(&self.backlog);
        let key = spec.key;
        let output = threads::spawn(format!("pane {key} output"), move || {
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                match reader.read(&mut buf) {
                    Err(error) if error.kind() == ErrorKind::Interrupted => {}
                    Ok(0) | Err(_) => break,
                    Ok(read) => {
                        backlog.add(read);
                        if events
                            .send(HostEvent::Output(key, buf[..read].to_vec()))
                            .is_err()
                        {
                            break;
                        }
                    }
                }
            }
            let _ = drained_tx.send(());
        });
        if let Err(error) = output {
            let _ = child.kill();
            return Err(error).context("could not start the thread that reads the pane");
        }

        let events = self.events.clone();
        let key = spec.key;
        let done = exited.clone();
        let waiting = threads::spawn(format!("pane {key} wait"), move || {
            let code = child.wait().ok().map(|status| status.exit_code());
            let _ = drained_rx.recv_timeout(DRAIN);
            done.set();
            let _ = events.send(HostEvent::Exited(key, code));
        });
        if let Err(error) = waiting {
            signal_group(pid, Signal::KILL);
            return Err(error).context("could not start the thread that waits for the pane");
        }

        Ok(Process {
            master: pair.master,
            input,
            pid,
            exited,
        })
    }
}

/// `open` on a thread of its own, so an openpty that never returns fails the pane after `limit`
/// instead of holding the thread that owns every pane: macOS can re-run the grant of a
/// pseudo-terminal whose device node it failed to make forever. Nothing can interrupt that, so
/// the thread is left to end with the process; one that answers late drops its pair, closing it.
fn open_in_time(open: &OpenPty, size: PtySize, limit: Duration, key: PaneKey) -> Result<PtyPair> {
    let (done, answer) = mpsc::channel();
    let open = Arc::clone(open);
    threads::spawn(format!("pane {key} pty"), move || {
        let _ = done.send(open(size));
    })
    .context("could not start the thread that opens it")?;
    match answer.recv_timeout(limit) {
        Ok(pair) => pair,
        Err(RecvTimeoutError::Timeout) => {
            let millis = u64::try_from(limit.as_millis()).unwrap_or(u64::MAX);
            bail!("the system gave none within {}", short_duration(millis))
        }
        Err(RecvTimeoutError::Disconnected) => bail!("the thread that opens it ended"),
    }
}

/// The system's openpty, tried again while it fails.
fn system_pty(size: PtySize) -> Result<PtyPair> {
    tried_again(&|size| native_pty_system().openpty(size), size)
}

/// `open` up to OPEN_TRIES times while it fails: under load macOS hands its internal "redrive
/// the open" (-6) to the caller, and the next try succeeds.
fn tried_again(open: &dyn Fn(PtySize) -> Result<PtyPair>, size: PtySize) -> Result<PtyPair> {
    let mut opened = open(size);
    for _ in 1..OPEN_TRIES {
        if opened.is_ok() {
            break;
        }
        opened = open(size);
    }
    opened
}

fn pty_size(size: Size) -> PtySize {
    PtySize {
        rows: size.rows.max(1),
        cols: size.cols.max(1),
        pixel_width: 0,
        pixel_height: 0,
    }
}

/// The child leads its own session (portable-pty calls setsid), so its group id is its pid.
fn signal_group(pid: Pid, signal: Signal) {
    // A stale group id fails with ESRCH and changes nothing.
    let _ = kill_process_group(pid, signal);
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::mpsc::Receiver;
    use std::thread;
    use std::time::Instant;

    use super::*;
    use crate::fixtures;
    use crate::program_status::Status;

    /// How long a test that opens a pane may take.
    const TEST_LIMIT: Duration = Duration::from_secs(30);

    /// Runs a test's `body` on a thread named after the test, failing the test past TEST_LIMIT, so
    /// a pane that never opens or never ends fails the test instead of hanging the run.
    fn in_time<T: Send + 'static>(body: impl FnOnce() -> T + Send + 'static) -> T {
        let name = thread::current().name().unwrap_or("host test").to_string();
        let (done, answer) = mpsc::channel();
        let handle = threads::spawn(name, move || {
            let _ = done.send(body());
        })
        .unwrap();
        match answer.recv_timeout(TEST_LIMIT) {
            Ok(value) => value,
            Err(RecvTimeoutError::Timeout) => panic!("the test did not finish within 30 s"),
            Err(RecvTimeoutError::Disconnected) => std::panic::resume_unwind(
                handle
                    .join()
                    .expect_err("a body that sent nothing panicked"),
            ),
        }
    }

    fn host() -> (Host, Receiver<HostEvent>) {
        let (events, rx) = mpsc::channel();
        (Host::new(Size { cols: 40, rows: 5 }, events), rx)
    }

    fn spec(key: PaneKey, script: &str) -> PaneSpec {
        PaneSpec {
            key,
            argv: vec!["sh".into(), "-c".into(), script.into()],
            cwd: std::env::temp_dir(),
            env: vec![("GREETING".into(), "hi there".into())],
            adapter: None,
            resumes: false,
            unresumed: false,
            prompted: false,
        }
    }

    /// Feeds output into the host until the pane exits or the time is up; the exit code.
    #[expect(
        clippy::option_option,
        reason = "exited, with or without a code, against timed out"
    )]
    fn pump(host: &mut Host, rx: &Receiver<HostEvent>, limit: Duration) -> Option<Option<u32>> {
        let deadline = Instant::now() + limit;
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            match rx.recv_timeout(left) {
                Ok(HostEvent::Output(key, bytes)) => {
                    host.feed(&key, &bytes);
                }
                Ok(HostEvent::Exited(key, code)) => {
                    host.exited(&key, code);
                    return Some(code);
                }
                Err(_) => break,
            }
        }
        None
    }

    fn screen(host: &mut Host, key: &PaneKey) -> String {
        host.frame(key, true, None)
            .unwrap()
            .rows
            .iter()
            .map(|(_, cells)| {
                cells
                    .iter()
                    .map(|cell| cell.text.as_str())
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn names_the_pid_of_the_process_it_started() {
        in_time(|| {
            let (mut host, rx) = host();
            let key = PaneKey::Flow(fixtures::flow_id("a"));

            let pid = host.open(&spec(key, "echo $$")).unwrap();

            assert_eq!(pump(&mut host, &rx, Duration::from_secs(5)), Some(Some(0)));
            assert_eq!(screen(&mut host, &key).trim(), pid.to_string());
        });
    }

    #[test]
    fn shows_the_output_and_exit_code_of_a_process_in_its_environment() {
        in_time(|| {
            let (mut host, rx) = host();
            let key = PaneKey::Flow(fixtures::flow_id("a"));

            host.open(&spec(key, "printf \"$GREETING\"; exit 3"))
                .unwrap();

            assert_eq!(pump(&mut host, &rx, Duration::from_secs(5)), Some(Some(3)));
            assert!(screen(&mut host, &key).starts_with("hi there"));
            assert_eq!(host.panes()[0].status, PaneStatus::Exited { code: Some(3) });
            host.write(&key, b"ignored").unwrap();
        });
    }

    #[test]
    fn output_tail_reads_an_exited_pane() {
        in_time(|| {
            let (mut host, rx) = host();
            let key = PaneKey::Flow(fixtures::flow_id("tail"));
            host.open(&spec(key, "printf 'one\\ntwo\\n'; exit 23"))
                .unwrap();

            assert_eq!(pump(&mut host, &rx, Duration::from_secs(5)), Some(Some(23)));
            assert_eq!(host.output_tail(&key, 2, 20).as_deref(), Some("one\ntwo"));
            assert_eq!(host.output_tail(&PaneKey::Master, 2, 20), None);
        });
    }

    #[test]
    fn a_pane_that_exits_with_input_unread_leaves_no_writer_behind() {
        in_time(|| {
            threads::watch_here();
            let (mut host, rx) = host();
            let key = PaneKey::Flow(fixtures::flow_id("deaf"));
            host.open(&spec(key, "stty raw -echo; sleep 1")).unwrap();

            host.write(&key, &vec![b'y'; 1 << 20]).unwrap();

            assert!(pump(&mut host, &rx, TEST_LIMIT / 2).is_some());
            assert_eq!(
                threads::still_running_after(TEST_LIMIT / 2),
                Vec::<String>::new()
            );
        });
    }

    #[test]
    fn passes_input_through_and_follows_a_resize() {
        in_time(|| {
            let (mut host, rx) = host();
            let key = PaneKey::Master;
            host.open(&spec(key, "read line; stty size; echo \"got $line\""))
                .unwrap();

            host.resize(Size { cols: 70, rows: 8 });
            host.write(&key, b"abc\r").unwrap();

            assert_eq!(pump(&mut host, &rx, Duration::from_secs(5)), Some(Some(0)));
            let screen = screen(&mut host, &key);
            assert!(screen.contains("8 70"), "{screen}");
            assert!(screen.contains("got abc"), "{screen}");
            assert_eq!(host.frame(&key, true, None).unwrap().rows.len(), 8);
        });
    }

    #[test]
    fn close_ends_a_process_that_ignores_hangup() {
        in_time(|| {
            let (mut host, rx) = host();
            let key = PaneKey::Flow(fixtures::flow_id("stubborn"));
            host.open(&spec(key, "trap '' HUP; echo ready; sleep 30"))
                .unwrap();
            let started = Instant::now();
            while !screen(&mut host, &key).contains("ready") {
                if let Ok(HostEvent::Output(key, bytes)) = rx.recv_timeout(Duration::from_secs(5)) {
                    host.feed(&key, &bytes);
                }
                assert!(started.elapsed() < Duration::from_secs(5));
            }

            host.close(&key);

            assert!(pump(&mut host, &rx, Duration::from_secs(6)).is_some());
            assert_eq!(host.panes(), [] as [PaneInfo; 0]);
        });
    }

    #[test]
    fn close_ends_its_grace_once_the_process_exits() {
        in_time(|| {
            threads::watch_here();
            let (mut host, rx) = host();
            let key = PaneKey::Flow(fixtures::flow_id("polite"));
            host.open(&spec(key, "sleep 30")).unwrap();
            let closed = Instant::now();

            host.close(&key);

            assert!(pump(&mut host, &rx, TEST_LIMIT).is_some());
            assert_eq!(
                threads::still_running_after(TEST_LIMIT / 2),
                Vec::<String>::new()
            );
            assert!(closed.elapsed() < CLOSE_GRACE, "{:?}", closed.elapsed());
        });
    }

    #[test]
    fn keeps_a_pane_that_could_not_start_with_its_reason() {
        in_time(|| {
            let (mut host, _rx) = host();
            let key = PaneKey::Flow(fixtures::flow_id("broken"));

            let error = host
                .open(&PaneSpec {
                    key,
                    argv: vec!["/no/such/program".into()],
                    cwd: std::env::temp_dir(),
                    env: vec![],
                    adapter: None,
                    resumes: false,
                    unresumed: false,
                    prompted: false,
                })
                .unwrap_err();

            assert!(
                format!("{error:#}").contains("/no/such/program"),
                "{error:#}"
            );
            assert!(matches!(host.panes()[0].status, PaneStatus::Failed { .. }));
            assert!(screen(&mut host, &key).contains("/no/such/program"));
            host.fail(PaneKey::Master, "no agent named x".into());
            assert!(screen(&mut host, &PaneKey::Master).contains("no agent named x"));
        });
    }

    #[test]
    fn a_pseudo_terminal_that_never_opens_fails_its_pane_in_time() {
        in_time(|| {
            threads::watch_here();
            let (events, _rx) = mpsc::channel();
            let released = Arc::new(AtomicBool::new(false));
            let opener = Arc::new(Mutex::new(None));
            let never: OpenPty = Arc::new({
                let (released, opener) = (released.clone(), opener.clone());
                move |_| -> Result<PtyPair> {
                    *opener.lock().unwrap() = Some(thread::current());
                    while !released.load(Ordering::SeqCst) {
                        thread::park();
                    }
                    bail!("released")
                }
            });
            let limit = Duration::from_secs(1);
            let mut host = Host::with_pty(Size { cols: 40, rows: 5 }, events, never, limit);

            let opened = host.open(&spec(PaneKey::Master, "true"));

            let reason = "could not open a pseudo-terminal: the system gave none within 1s";
            assert_eq!(
                opened.map_err(|error| format!("{error:#}")),
                Err(reason.to_string())
            );
            assert_eq!(
                host.status(&PaneKey::Master),
                Some(&PaneStatus::Failed {
                    reason: reason.to_string()
                })
            );
            released.store(true, Ordering::SeqCst);
            if let Some(opener) = opener.lock().unwrap().take() {
                opener.unpark();
            }
            assert_eq!(
                threads::still_running_after(TEST_LIMIT / 2),
                Vec::<String>::new()
            );
        });
    }

    #[test]
    fn an_open_that_fails_once_is_tried_again() {
        in_time(|| {
            let calls = AtomicUsize::new(0);
            let open = |size| {
                if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                    bail!("failed to openpty: Unknown error: -6");
                }
                system_pty(size)
            };

            let pair = tried_again(&open, pty_size(Size { cols: 40, rows: 5 }));

            assert!(pair.is_ok(), "{:?}", pair.err());
            assert_eq!(calls.into_inner(), 2);
        });
    }

    #[test]
    fn an_open_that_keeps_failing_fails_after_three_tries() {
        let calls = AtomicUsize::new(0);
        let open = |_| -> Result<PtyPair> {
            calls.fetch_add(1, Ordering::SeqCst);
            bail!("failed to openpty: out of pseudo-terminals");
        };

        let pair = tried_again(&open, pty_size(Size { cols: 40, rows: 5 }));

        assert_eq!(
            pair.err().map(|error| error.to_string()),
            Some("failed to openpty: out of pseudo-terminals".to_string())
        );
        assert_eq!(calls.into_inner(), 3);
    }

    #[test]
    fn sends_only_changed_rows_after_the_first_frame() {
        in_time(|| {
            let (mut host, rx) = host();
            let key = PaneKey::Master;
            host.open(&spec(
                key,
                "printf 'one\\ntwo'; read x; printf '\\033[1;1Hxx'; read y",
            ))
            .unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            while !screen(&mut host, &key).contains("two") && Instant::now() < deadline {
                if let Ok(HostEvent::Output(key, bytes)) =
                    rx.recv_timeout(Duration::from_millis(200))
                {
                    host.feed(&key, &bytes);
                }
            }
            host.frame(&key, true, None);

            host.write(&key, b"\r").unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut rows = Vec::new();
            while Instant::now() < deadline {
                if let Ok(HostEvent::Output(key, bytes)) =
                    rx.recv_timeout(Duration::from_millis(200))
                {
                    host.feed(&key, &bytes);
                    let frame = host.frame(&key, false, None).unwrap();
                    rows.extend(frame.rows.iter().map(|(row, _)| *row));
                    if screen_row(&frame, 0).starts_with("xx") {
                        break;
                    }
                }
            }

            assert!(rows.contains(&0), "{rows:?}");
            assert!(!rows.contains(&4), "{rows:?}");
            host.close(&key);
        });
    }

    fn screen_row(frame: &Frame, row: u16) -> String {
        frame
            .rows
            .iter()
            .find(|(index, _)| *index == row)
            .map(|(_, cells)| cells.iter().map(|cell| cell.text.as_str()).collect())
            .unwrap_or_default()
    }

    #[test]
    fn hands_over_what_the_output_carried_besides_its_screen() {
        in_time(|| {
            let (mut host, rx) = host();
            let key = PaneKey::Master;
            host.open(&spec(
                key,
                r"printf '\033]52;c;aGk=\007\033]7501;state=working\033\\\033]7501;state=idle\007'; read x",
            ))
            .unwrap();
            let mut copied = None;
            let mut statuses = Vec::new();
            let deadline = Instant::now() + Duration::from_secs(30);
            while statuses.len() < 2 && Instant::now() < deadline {
                if let Ok(HostEvent::Output(key, bytes)) =
                    rx.recv_timeout(Duration::from_millis(200))
                {
                    let fed = host.feed(&key, &bytes);
                    copied = copied.or(fed.copied);
                    statuses.extend(fed.statuses);
                }
            }

            assert_eq!(copied.as_deref(), Some("hi"));
            let states: Vec<_> = statuses
                .iter()
                .map(|status| status.as_ref().map(|report| report.status))
                .collect();
            assert_eq!(states, vec![Some(Status::Working), Some(Status::Idle)]);
            host.close(&key);
        });
    }

    #[test]
    fn scrolls_back_no_further_than_the_history_goes() {
        in_time(|| {
            let (mut host, rx) = host();
            let key = PaneKey::Master;
            host.open(&spec(key, "seq 1 40; read x")).unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            while !screen(&mut host, &key).contains("40") && Instant::now() < deadline {
                if let Ok(HostEvent::Output(key, bytes)) =
                    rx.recv_timeout(Duration::from_millis(200))
                {
                    host.feed(&key, &bytes);
                }
            }

            let top = host.frame(&key, false, Some(u32::MAX)).unwrap();

            let back = top.history.unwrap();
            assert!(back > 0 && back < 40, "{back}");
            assert_eq!(screen_row(&top, 0).trim(), "1");
            assert!(top.full && top.cursor.is_none());
            host.close(&key);
        });
    }
}

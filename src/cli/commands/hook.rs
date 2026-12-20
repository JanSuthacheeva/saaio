//! `saaio hook`: one harness event into its flow or the master's turn, news handed over at Stop

use std::fmt;
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow, bail};
use serde_json::Value;

use super::{of_own_repo, repo_dir, views};
use crate::adapter::{Adapter, CallEdge, LineMatch, LineReader, Output, Reply, Turn};
use crate::cli::Env;
use crate::cli::context::Context;
use crate::cli::output::Document;
use crate::config::Config;
use crate::config::kind::DEFAULT_KIND;
use crate::deliver::{self, WorkerNews};
use crate::event::{Event, EventKind, ServiceStatus};
use crate::fold;
use crate::id::FlowId;
use crate::identity;
use crate::live::Call;
use crate::pause;
use crate::processes;
use crate::repo_config::RepoConfig;
use crate::server::master;
use crate::server_log;
use crate::store::{Busy, Store, Waiter};
use crate::tail;
use crate::turns::{self, Holder, Take, Turns};
use crate::view::{FlowView, MasterTurn, State};
use crate::wake;
use crate::workflow::Workflow;

#[derive(Debug, clap::Args)]
pub struct Args {
    /// The harness: claude-code, codex or agy
    adapter: String,
}

/// Whose hook ran: the master's ($SAAIO_MASTER), a flow's session ($SAAIO_FLOW_ID), or neither.
#[derive(Debug)]
enum Hooked {
    Flow(FlowId),
    Master,
    Nobody,
}

impl Hooked {
    /// The session it claims to be, None for Nobody.
    fn waiter(&self) -> Option<Waiter> {
        match self {
            Hooked::Flow(id) => Some(Waiter::Flow(*id)),
            Hooked::Master => Some(Waiter::Master),
            Hooked::Nobody => None,
        }
    }
}

/// the master, flow 7f3c, nobody
impl fmt::Display for Hooked {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Hooked::Flow(id) => write!(f, "flow {id}"),
            Hooked::Master => f.write_str("the master"),
            Hooked::Nobody => f.write_str("nobody"),
        }
    }
}

/// `saaio hook`: never fails (a failing hook shows the user a notice); what goes wrong goes to the
/// store's server.log. For Claude Code and Codex it never prints to stdout (a hook's stdout can
/// reach the model), and a Stop that hands news over wakes the session with it (exit 2, the news
/// on stderr). agy alone gets stdout: it reads one JSON object from every hook and treats
/// anything else as a broken hook, so it gets `{}` whatever went wrong, a Stop's news as its
/// reason to continue and a SessionStart's instructions, always with exit 0.
pub fn run(args: &Args, ctx: &Context) -> Document {
    let reply = handle(args, ctx);
    match Adapter::named(&args.adapter) {
        Some(adapter) => document(adapter.output(&reply)),
        None => Document::Silent,
    }
}

/// An adapter's output as the document `main` prints.
fn document(output: Output) -> Document {
    match output {
        Output::Silent => Document::Silent,
        Output::Wake(news) => Document::Wake(news),
        Output::Json(line) => Document::Json(line),
    }
}

/// One hook event: reported, its tool call held while it must wait; what the harness gets back.
fn handle(args: &Args, ctx: &Context) -> Reply {
    let cwd = std::env::current_dir().ok();
    // Without a store there is no server.log to say it in.
    let Ok(Some(store)) = ctx.env.store(cwd.as_deref()) else {
        return Reply::Nothing;
    };
    let hooked = match ctx.env.flow_id() {
        _ if ctx.env.is_master() => Hooked::Master,
        Some(text) => {
            let Ok(id) = FlowId::parse(text) else {
                Log::new(
                    ctx.env.server_log(&store),
                    &args.adapter,
                    &Hooked::Nobody,
                    ctx.clock,
                )
                .error(&format!("SAAIO_FLOW_ID {text:?} is no flow id"));
                return Reply::Nothing;
            };
            Hooked::Flow(id)
        }
        None => Hooked::Nobody,
    };
    let log = Log::new(
        ctx.env.server_log(&store),
        &args.adapter,
        &hooked,
        ctx.clock,
    );
    if hooked.waiter().is_some() && ctx.env.key().is_none() {
        log.error("no SAAIO_PROOF: an earlier saaio server opened this pane; saaio --stop");
        return Reply::Nothing;
    }
    if let Some(claimed) = hooked.waiter()
        && !identity::proves(&store, &claimed, ctx.env.key())
    {
        log.error(&format!("SAAIO_PROOF does not prove {hooked}"));
        return Reply::Nothing;
    }
    // A broken config must not stop running workers from reporting; the server logs it, start and
    // ui say it loudly.
    let config = ctx.env.config().unwrap_or_else(|_| Config::builtin());
    let Some(adapter) = Adapter::named(&args.adapter) else {
        log.error(&format!("no adapter named {}", args.adapter));
        return Reply::Nothing;
    };
    let text = match read_event(std::io::stdin().lock()) {
        Ok(text) => text,
        Err(error) => {
            log.error(&format!("{error:#}"));
            return Reply::Nothing;
        }
    };
    let payload: Value = match serde_json::from_str(&text) {
        Ok(payload) => payload,
        Err(error) => {
            log.error(&format!("the event is not JSON: {error}"));
            return Reply::Nothing;
        }
    };
    let reply = hook(
        &store,
        &config,
        adapter,
        &hooked,
        &payload,
        &log,
        ctx.env,
        ctx.now(),
    );
    if let Hooked::Flow(id) = hooked
        && adapter.before_tool(&payload)
    {
        wait_for_services(&store, id, !adapter.asks(&payload), &log, ctx.clock);
        if config.exclusive.enabled
            && let Some(line) = adapter.command(&payload)
        {
            wait_for_turn(&store, id, line, &log, ctx.clock);
        }
    }
    reply
}

/// The most of an event saaio hook reads.
pub(super) const MAX_EVENT: u64 = 16 << 20;

/// The event `input` carries; Err when it is past MAX_EVENT, not UTF-8, or cannot be read.
fn read_event(input: impl Read) -> Result<String> {
    let mut bytes = Vec::new();
    input
        .take(MAX_EVENT + 1)
        .read_to_end(&mut bytes)
        .context("could not read the event")?;
    if bytes.len() as u64 > MAX_EVENT {
        bail!("the event is over {} MiB", MAX_EVENT >> 20);
    }
    String::from_utf8(bytes).map_err(|_| anyhow!("the event is not UTF-8"))
}

/// How long a tool call waits for services to come back.
const RESUME_WAIT: Duration = Duration::from_mins(2);
/// How long a tool call waits for the server to start a resume of paused services.
const PICKUP_WAIT: Duration = Duration::from_secs(2);
/// How often the wait reads the flow's log.
const WAIT_STEP: Duration = Duration::from_millis(200);

/// Before a tool call of a flow whose services pause::holds_tools: waits until they run again,
/// fail, or the wait is over; logs a wait that ran out. A call that `works` (does not ask the user)
/// marks a resting flow working first (a worker the master woke reports no prompt), so the server
/// begins the resume. Paused with no resume begun, it waits only PICKUP_WAIT, so a store without a
/// server never stalls tools.
fn wait_for_services(store: &Store, id: FlowId, works: bool, log: &Log, clock: fn() -> u64) {
    let deadline = Instant::now() + RESUME_WAIT;
    let mut paused_since = None;
    loop {
        let Ok(events) = store.events(id) else {
            return;
        };
        let Some(flow) = fold::fold(id, &events, None, clock()) else {
            return;
        };
        if !pause::holds_tools(&flow) {
            return;
        }
        if works
            && pause::wakes_at_tool_call(&flow)
            && let Err(error) = store.append(id, &Event::new(clock(), EventKind::Working))
        {
            log.error(&format!("{error:#}"));
            return;
        }
        let paused = flow
            .services
            .is_some_and(|services| services.status == ServiceStatus::Paused);
        if paused {
            let since = *paused_since.get_or_insert_with(Instant::now);
            if since.elapsed() >= PICKUP_WAIT {
                log.error("services paused and no resume began; the tool runs");
                return;
            }
        } else {
            paused_since = None;
        }
        if Instant::now() >= deadline {
            log.error("services not back within 2m; the tool runs");
            return;
        }
        thread::sleep(WAIT_STEP);
    }
}

/// How long a tool call waits for the project's turn before it runs anyway.
const TURN_WAIT: Duration = Duration::from_mins(30);
/// How often a waiting call tries the turn again.
const TURN_STEP: Duration = Duration::from_millis(500);

/// Before a shell call that runs a command its repository lists under [exclusive]: takes the
/// project's turn, waiting while another run has it, and hands it to `saaio turn`, which keeps it
/// while the run lasts. Fails open: whatever goes wrong is logged and the call runs.
fn wait_for_turn(store: &Store, id: FlowId, line: &str, log: &Log, clock: fn() -> u64) {
    let Some((flow, command)) = heavy(store, id, line, log) else {
        return;
    };
    let Some((agent, harness)) = agent_of(store, id, log) else {
        return;
    };
    let holder = Holder {
        flow: id,
        name: flow.name,
        command: command.clone(),
    };
    let turns = Turns::of_project(store);
    let deadline = Instant::now() + TURN_WAIT;
    let mut waited = false;
    let taken = |log: &Log| {
        if let Err(error) = store.append(id, &Event::new(clock(), EventKind::TurnTaken)) {
            log.error(&format!("{error:#}"));
        }
    };
    loop {
        match turns.try_take(&holder) {
            Ok(Take::Taken(turn)) => {
                if waited {
                    taken(log);
                }
                if let Err(error) = keep_turn(turn, id, agent, &harness) {
                    log.error(&format!("{error:#}; the tool runs without the turn"));
                }
                return;
            }
            Ok(Take::Held(by)) => {
                let name = by.as_ref().map_or("another flow", |by| by.name.as_str());
                if !waited {
                    waited = true;
                    let waiting = EventKind::TurnWaiting {
                        command: command.clone(),
                        holder: name.to_string(),
                    };
                    if let Err(error) = store.append(id, &Event::new(clock(), waiting)) {
                        log.error(&format!("{error:#}"));
                    }
                }
                if Instant::now() >= deadline {
                    taken(log);
                    let runs = by
                        .as_ref()
                        .map_or_else(String::new, |by| format!(" ({name} runs {})", by.command));
                    log.error(&format!("waited 30m for the turn{runs}; the tool runs"));
                    return;
                }
            }
            Err(error) => {
                if waited {
                    taken(log);
                }
                log.error(&format!("{error:#}; the tool runs without the turn"));
                return;
            }
        }
        thread::sleep(TURN_STEP);
    }
}

/// The flow and the listed command `line` runs; None, quietly, when its repository lists none
/// that it runs, and logged when the repository's config cannot be read.
fn heavy(store: &Store, id: FlowId, line: &str, log: &Log) -> Option<(FlowView, String)> {
    let events = store.events(id).ok()?;
    let flow = fold::fold(id, &events, None, 0)?;
    let repo = repo_dir(&flow)?;
    let exclusive = match RepoConfig::load(&repo) {
        Ok(config) => config.exclusive?,
        Err(error) => {
            log.error(&format!("{error:#}; the tool runs without the turn"));
            return None;
        }
    };
    let command = exclusive.runs(line)?.to_string();
    Some((flow, command))
}

/// The flow's agent and the processes between this hook and it (the harness); None, logged,
/// when the server kept no agent or this hook does not run below it.
fn agent_of(store: &Store, id: FlowId, log: &Log) -> Option<(u32, Vec<u32>)> {
    let Some(agent) = store.agent(id) else {
        log.error("no agent pid kept for the flow; the tool runs without the turn");
        return None;
    };
    let all = match processes::list() {
        Ok(all) => all,
        Err(error) => {
            log.error(&format!("{error:#}; the tool runs without the turn"));
            return None;
        }
    };
    let own = std::process::id();
    if !processes::descends(&all, own, agent) {
        log.error(&format!(
            "the hook does not run below the flow's agent {agent}; the tool runs without the turn"
        ));
        return None;
    }
    let mut harness = Vec::new();
    let mut at = own;
    while let Some(parent) = all
        .iter()
        .find(|process| process.pid == at)
        .map(|process| process.ppid)
        && parent != agent
    {
        harness.push(parent);
        at = parent;
    }
    Some((agent, harness))
}

/// Starts `saaio turn` with the turn's file as its stdin, in a process group of its own so the
/// harness that ends this hook leaves it running; it holds the turn until it exits.
fn keep_turn(turn: turns::Turn, id: FlowId, agent: u32, harness: &[u32]) -> Result<()> {
    let exe = std::env::current_exe().context("could not find the saaio binary")?;
    let harness = harness
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(",");
    Command::new(exe)
        .args([
            "turn",
            "--flow",
            &id.to_string(),
            "--agent",
            &agent.to_string(),
        ])
        .args((!harness.is_empty()).then(|| format!("--harness={harness}")))
        .stdin(Stdio::from(turn.into_file()))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .context("could not start saaio turn")?;
    Ok(())
}

/// Where `saaio hook` says what went wrong: the store's server.log, never stdout or stderr (a
/// hook's output reaches the harness, and the model).
#[derive(Debug)]
struct Log {
    path: PathBuf,
    /// `hook claude-code flow 3f2a9c` or `hook codex master`.
    source: String,
    clock: fn() -> u64,
}

impl Log {
    fn new(path: PathBuf, adapter: &str, hooked: &Hooked, clock: fn() -> u64) -> Log {
        let source = match hooked {
            Hooked::Flow(flow) => format!("hook {adapter} flow {flow}"),
            Hooked::Master => format!("hook {adapter} master"),
            Hooked::Nobody => format!("hook {adapter}"),
        };
        Log {
            path,
            source,
            clock,
        }
    }

    /// Appends `<source>: <text>`; a log that cannot be written is let go.
    fn error(&self, text: &str) {
        let line = format!("{}: {text}", self.source);
        let _ = server_log::append(&self.path, (self.clock)(), &line);
    }
}

/// Translates one hook event and appends what changes the flow; marks the session busy or idle
/// and, at the Stop of one that does not wake itself, takes the news it is handed; at the start
/// of a session whose harness takes its instructions from a hook, hands them over.
#[expect(
    clippy::too_many_arguments,
    reason = "one hook event with everything it reads; a struct would only rename the arguments"
)]
fn hook(
    store: &Store,
    config: &Config,
    adapter: Adapter,
    hooked: &Hooked,
    payload: &Value,
    log: &Log,
    env: &Env,
    now: u64,
) -> Reply {
    let last_line = |file: &Path, matches: &LineMatch| transcript_line(file, matches, log);
    let kinds = adapter.translate(
        payload,
        &workflow_for(store, hooked, config, now),
        &last_line,
    );
    let waiter = match hooked {
        Hooked::Nobody => return Reply::Nothing,
        Hooked::Master => {
            record_master_session(store, &kinds, log);
            record_master_turn(store, &kinds, log, now);
            record_master_context(store, adapter, payload, &last_line, log, now);
            Waiter::Master
        }
        Hooked::Flow(id) => {
            if !report(store, *id, kinds, log, now) {
                return Reply::Nothing;
            }
            record_live(store, adapter, *id, payload, &last_line, log, now);
            Waiter::Flow(*id)
        }
    };
    if adapter.takes_instructions(payload) {
        return instructions(store, adapter, hooked, env, now)
            .map_or(Reply::Nothing, Reply::Instructions);
    }
    let turn = adapter.turn(payload, &last_line);
    // A call an Esc cut short has no end of its own.
    if let (Waiter::Flow(id), Some(Turn::Ended | Turn::Idle)) = (&waiter, turn)
        && let Err(error) = store.forget_call(*id)
    {
        log.error(&format!("{error:#}"));
    }
    match turn {
        None => {}
        Some(Turn::Began) => mark_busy(store, &waiter, log, Busy::Turn),
        Some(Turn::Idle) => mark_busy(store, &waiter, log, Busy::Idle),
        Some(Turn::Ended) if adapter.wakes_itself() => {
            mark_busy(store, &waiter, log, Busy::Idle);
        }
        Some(Turn::Ended) => {
            let wakes = !matches!(waiter, Waiter::Master) || config.master.wake;
            let news = if wakes {
                hand_over(store, &waiter, log, now)
            } else {
                None
            };
            if news.is_none() {
                mark_busy(store, &waiter, log, Busy::Idle);
            }
            return news.map_or(Reply::Nothing, Reply::News);
        }
    }
    Reply::Nothing
}

/// Keeps a flow's running call and context use as this payload tells them: a call that begins,
/// and forgets it when the call that ends is the one kept (of two at once the later one stays);
/// the context use its harness's transcript records, unless an exact status-line reading is kept.
/// A write that fails goes to server.log.
fn record_live(
    store: &Store,
    adapter: Adapter,
    id: FlowId,
    payload: &Value,
    last_line: &LineReader,
    log: &Log,
    now: u64,
) {
    let kept = match adapter.call(payload) {
        Some(CallEdge::Began { id: call, text }) => {
            let call = Call {
                id: call,
                text,
                at: now,
            };
            store.set_call(id, &call)
        }
        Some(CallEdge::Ended { id: ended }) => match store.call(id) {
            Some(running) if running.id == ended => store.forget_call(id),
            _ => Ok(()),
        },
        None => Ok(()),
    };
    let measured = if store.context(id).is_some_and(|context| context.exact) {
        Ok(())
    } else {
        match adapter.context(payload, last_line, now) {
            Some(context) => store.set_context(id, &context),
            None => Ok(()),
        }
    };
    for error in [kept, measured].into_iter().filter_map(Result::err) {
        log.error(&format!("{error:#}"));
    }
}

/// Keeps the master's context use from its transcript, unless an exact status-line reading is
/// already kept. A write that fails goes to server.log.
fn record_master_context(
    store: &Store,
    adapter: Adapter,
    payload: &Value,
    last_line: &LineReader,
    log: &Log,
    now: u64,
) {
    if store.master_context().is_some_and(|context| context.exact) {
        return;
    }
    if let Some(context) = adapter.context(payload, last_line, now)
        && let Err(error) = store.set_master_context(&context)
    {
        log.error(&format!("{error:#}"));
    }
}

/// What a session is told at its start, for a harness that takes it from a hook: a worker's
/// `Adapter::worker_instructions` with its flow's base, the master's master.md beside config.toml
/// (saaio's own text while the file is missing); nothing for a plain session, which is the
/// user's own, and for nobody.
fn instructions(
    store: &Store,
    adapter: Adapter,
    hooked: &Hooked,
    env: &Env,
    now: u64,
) -> Option<String> {
    match hooked {
        Hooked::Flow(id) => {
            let events = store.events(*id).ok()?;
            let flow = fold::fold(*id, &events, None, now)?;
            let base = flow.workspace.as_ref().and_then(|w| w.base.as_deref());
            (!flow.is_plain()).then(|| adapter.worker_instructions(base))
        }
        Hooked::Master => {
            let written = env
                .config_dir()
                .and_then(|dir| std::fs::read_to_string(dir.join("master.md")).ok());
            Some(written.unwrap_or_else(|| master::INSTRUCTIONS.text.to_string()))
        }
        Hooked::Nobody => None,
    }
}

/// The last line of a session's transcript that `matches`; a read that fails goes to server.log
/// and counts as none.
fn transcript_line(file: &Path, matches: &LineMatch, log: &Log) -> Option<String> {
    match tail::last_line(file, matches, tail::CHUNK) {
        Ok(line) => line,
        Err(error) => {
            log.error(&format!(
                "could not read the transcript {}: {error}",
                file.display()
            ));
            None
        }
    }
}

/// The workflow the hooked flow recorded; for one from before kinds, which was a feature flow, the
/// feature kind's; for the master and nobody the config's default kind's.
fn workflow_for(store: &Store, hooked: &Hooked, config: &Config, now: u64) -> Workflow {
    let Hooked::Flow(id) = *hooked else {
        return config.workflow();
    };
    let recorded = store
        .events(id)
        .ok()
        .and_then(|events| fold::fold(id, &events, None, now))
        .and_then(|view| view.workflow);
    recorded.unwrap_or_else(|| {
        config
            .kind(Some(DEFAULT_KIND))
            .map_or_else(Workflow::builtin, |(_, kind)| kind.phases.clone())
    })
}

/// Appends the kinds that change flow `id`; false when there is no such flow or its log cannot
/// be read.
fn report(store: &Store, id: FlowId, kinds: Vec<EventKind>, log: &Log, now: u64) -> bool {
    if store.events(id).is_err() {
        log.error(&format!("no flow {id}"));
        return false;
    }
    for kind in kinds {
        if let EventKind::MergeRequest { url } = &kind
            && !of_flow_repo(store, id, url, now)
        {
            log.error(&format!(
                "{url} is not a merge request of this flow's repository"
            ));
            continue;
        }
        let events = match store.events(id) {
            Ok(events) => events,
            Err(error) => {
                log.error(&format!("{error:#}"));
                return false;
            }
        };
        if fold::changes(id, &events, &kind, now)
            && let Err(error) = store.append(id, &Event::new(now, kind))
        {
            log.error(&format!("{error:#}"));
        }
    }
    true
}

/// True when `url` is a merge request of the flow's own repository.
fn of_flow_repo(store: &Store, id: FlowId, url: &str, now: u64) -> bool {
    let events = store.events(id).unwrap_or_default();
    fold::fold(id, &events, None, now)
        .as_ref()
        .and_then(repo_dir)
        .is_some_and(|dir| of_own_repo(&dir, url))
}

/// The news a session's Stop hands over: a worker's messages from the master and saaio's notes (its flow working
/// again, since the session goes on with them), the flows that stopped for the master.
fn hand_over(store: &Store, waiter: &Waiter, log: &Log, now: u64) -> Option<String> {
    match waiter {
        Waiter::Flow(id) => {
            let WorkerNews::News(notes) = deliver::worker_news(store, *id, now) else {
                return None;
            };
            if let Err(error) = store.append(*id, &Event::new(now, EventKind::Working)) {
                log.error(&format!("{error:#}"));
            }
            Some(wake::for_worker(&notes))
        }
        Waiter::Master => {
            let changed = deliver::master_news_now(store, &views(store, now).0);
            let changed: Vec<&FlowView> = changed.iter().collect();
            (!changed.is_empty()).then(|| wake::for_master(&changed))
        }
    }
}

/// Keeps the master's session id, which its harness picked, so the server can resume it.
fn record_master_session(store: &Store, kinds: &[EventKind], log: &Log) {
    let session = kinds.iter().find_map(|kind| match kind {
        EventKind::Session { id, .. } => Some(*id),
        _ => None,
    });
    if let Some(id) = session
        && store.master_session() != Some(id)
        && let Err(error) = store.set_master_session(id)
    {
        log.error(&format!("{error:#}"));
    }
}

/// Keeps the state the master's kinds put it in, with `now`: always when it comes to rest (a
/// turn woken by `saaio wait` runs no prompt hook, so Idle can follow Idle), else when it differs
/// from the one kept: tool calls repeat Working, and an unchanged file keeps the server from
/// resending.
fn record_master_turn(store: &Store, kinds: &[EventKind], log: &Log, now: u64) {
    let Some(state) = fold::master_state(kinds) else {
        return;
    };
    let busy = matches!(state, State::Working | State::Delegated);
    if busy && store.master_turn().map(|turn| turn.state) == Some(state) {
        return;
    }
    if let Err(error) = store.set_master_turn(&MasterTurn { state, at: now }) {
        log.error(&format!("{error:#}"));
    }
}

fn mark_busy(store: &Store, waiter: &Waiter, log: &Log, busy: Busy) {
    if let Err(error) = store.set_busy(waiter, busy) {
        log.error(&format!("{error:#}"));
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use super::*;
    use crate::fixtures;

    #[test]
    fn logs_an_error_with_its_source() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("server.log");
        let id = fixtures::flow_id("3f2a9c");
        let log = Log::new(path.clone(), "codex", &Hooked::Flow(id), || 0);

        log.error("no flow 3f2a9c");
        Log::new(path, "codex", &Hooked::Master, || 0).error("broken");

        let lines = fs::read_to_string(dir.path().join("server.log")).unwrap();
        let ends: Vec<_> = lines
            .lines()
            .map(|line| line.split_once("] ").unwrap().1)
            .collect();
        assert_eq!(
            ends,
            [
                &format!("hook codex flow {id}: no flow 3f2a9c"),
                "hook codex master: broken"
            ]
        );
    }
}

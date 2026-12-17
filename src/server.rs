//! `saaio server`'s event loop: `run`, `serve`, `handle`, `stop`, and the signals that stop it

pub mod host;
pub mod master;
pub mod reconcile;
pub mod terminal;
pub mod watch;

mod backlog;
mod conn;
mod dialogs;
mod dismiss;
mod forge_watch;
mod news;
mod outbox;
mod pane_input;
mod pane_state;
mod panes;
mod pause_watch;
mod program_status;
mod startup;
mod timing;
mod typing;
mod versions;

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs;
use std::io::ErrorKind;
use std::ops::ControlFlow;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
use signal_hook::flag;
use signal_hook::iterator::exfiltrator::WithOrigin;
use signal_hook::iterator::{Handle, SignalsInfo};
use signal_hook::low_level::signal_name;

use crate::adapter::Homes;
use crate::binaries::BUILD;
use crate::config::watch::ConfigWatch;
use crate::config::{self, Config};
use crate::default_file;
use crate::fold;
use crate::id::FlowId;
use crate::launch::pane::LaunchEnv;
use crate::private;
use crate::proto::{ClientMsg, PROTOCOL_VERSION, PaneKey, Peer, ServerMsg, Size};
use crate::server_log;
use crate::store::Store;
use crate::system::System;
use crate::threads;
use crate::trust::Trust;
use crate::view::Board;
use conn::Conn;
use conn::{accept_in_background, bind};
use forge_watch::{Answer, ForgeWatch};
use host::{Host, HostEvent};
use master::MasterRecord;
use pane_state::PaneState;
use panes::forward_host_events;
use pause_watch::PauseWatch;
use versions::Versions;
use watch::StoreWatch;

pub use timing::Timing;

/// The shortest time between two frames of the focused pane (60 a second).
const FRAME_EVERY: Duration = Duration::from_millis(16);
/// How long a stop waits for the panes to exit.
const STOP_WAIT: Duration = Duration::from_millis(3500);
/// How often the server looks at the store for new, changed and removed flows.
const WATCH_EVERY: Duration = Duration::from_millis(500);
/// The size panes start with before a UI says how big it is.
const START_SIZE: Size = Size {
    cols: 120,
    rows: 40,
};

#[derive(Debug, Clone)]
pub struct ServerPaths {
    pub socket: PathBuf,
    pub master: PathBuf,
    /// The master's orchestrator instructions, master.md beside config.toml.
    pub instructions: PathBuf,
    /// Where saaio writes the example config.toml; None without a config location.
    pub config: Option<PathBuf>,
    /// Where saaio writes the example theme.toml, beside config.toml.
    pub theme: Option<PathBuf>,
    /// The folder a new master opens in.
    pub cwd: PathBuf,
    /// The repositories whose hooks run and whose worktrees Codex and agy trust; None trusts none.
    pub trust: Option<Trust>,
    /// The harnesses' homes: where they keep the conversations a resume needs, and agy its plugin.
    pub homes: Homes,
}

pub(super) type ConnId = u64;

#[derive(Debug)]
enum Event {
    Accepted(UnixStream),
    Message(ConnId, ClientMsg),
    /// The client hung up: its reader read the end.
    Gone(ConnId),
    /// A write to the client failed: it hung up or stopped reading.
    Unwritable(ConnId),
    Host(HostEvent),
    /// SIGTERM, SIGINT or SIGHUP: stop as StopServer does.
    Signal {
        name: &'static str,
        from: Option<u32>,
    },
    /// A connection whose first message could not be read: a flow of an older protocol.
    Unreadable(ConnId),
    /// What gh or glab said about a flow's merge request.
    Forge(Answer),
    /// A flow's .saaio/pause or .saaio/resume ended.
    Paused(pause_watch::Finished),
}

/// Why the server stops.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Stop {
    /// A UI's StopServer (the prefix and Q, then y, k or e); None when its hello never came.
    Asked(Option<Peer>),
    /// SIGTERM, SIGINT or SIGHUP; `from` is the sender's pid when the system says.
    Signal {
        name: &'static str,
        from: Option<u32>,
    },
}

impl fmt::Display for Stop {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Stop::Asked(Some(peer)) => write!(f, "StopServer from {peer}"),
            Stop::Asked(None) => write!(f, "StopServer"),
            Stop::Signal {
                name,
                from: Some(pid),
            } => write!(f, "{name} from pid {pid}"),
            Stop::Signal { name, from: None } => write!(f, "{name}"),
        }
    }
}

#[derive(Debug)]
struct Server {
    store: Store,
    clock: fn() -> u64,
    timing: Timing,
    watch: StoreWatch,
    board: Board,
    sent_board: Option<Board>,
    sent_master: Option<ServerMsg>,
    known: HashSet<FlowId>,
    /// Each agent program's version the start probe or a Claude Code pane's resume read.
    versions: Versions,
    refreshed_at: Instant,
    config: Config,
    /// config.toml, looked at before every refresh.
    configs: ConfigWatch,
    env: LaunchEnv,
    record: MasterRecord,
    master_file: PathBuf,
    instructions: PathBuf,
    host: Host,
    /// What the server keeps about each pane it opened or typed into.
    panes: HashMap<PaneKey, PaneState>,
    conns: HashMap<ConnId, Conn>,
    next_conn: ConnId,
    attached: Option<ConnId>,
    focus: PaneKey,
    history: Option<u32>,
    dirty: bool,
    flushed_at: Instant,
    events: Sender<Event>,
    /// When to ask gh and glab about the flows' merge requests.
    forges: ForgeWatch,
    /// The flows whose services a pause or resume runs for.
    pauses: PauseWatch,
    trust: Option<Trust>,
    homes: Homes,
    /// server.log beside the socket while stderr writes to it, as in a server ensure_server
    /// started; None for one run in a terminal.
    log: Option<PathBuf>,
}

/// Writes master.md and, when missing, the example config.toml and theme.toml; logs what fails.
fn write_defaults(paths: &ServerPaths, clock: fn() -> u64) {
    let files = [
        (master::INSTRUCTIONS, Some(&paths.instructions)),
        (config::EXAMPLE, paths.config.as_ref()),
        (default_file::THEME_EXAMPLE, paths.theme.as_ref()),
    ];
    for (file, path) in files {
        if let Some(path) = path
            && let Err(error) = file.ensure(path)
        {
            server_log::write(clock(), &format!("{error:#}"));
        }
    }
}

/// `started: saaio 0.1.0 (e035b96), protocol 6, Darwin 25.6.0 arm64, claude 2.1.302, ...`.
fn started(system: &System) -> String {
    format!(
        "started: saaio {BUILD}, protocol {PROTOCOL_VERSION}, {}",
        system.summary()
    )
}

/// Binds the socket (removing a stale one), opens the master, then loops until StopServer or a
/// stopping signal; logs the start, the reason and the end.
pub fn run(
    paths: &ServerPaths,
    store: Store,
    config: Config,
    env: LaunchEnv,
    system: &System,
    timing: Timing,
    clock: fn() -> u64,
) -> Result<()> {
    private::create_dir(store.root())
        .with_context(|| format!("could not close {} to others", store.root().display()))?;
    // Before the bind: a client may signal the server as soon as it can connect.
    let (events, inbox) = mpsc::channel();
    let signals = stop_on_signals(events.clone())?;
    // Before the bind too: once a client can connect, server.log may already be gone.
    let log = Some(server_log::path(&paths.socket)).filter(|log| server_log::writes_to(log));
    let listener = bind(&paths.socket)?;
    server_log::write(clock(), &started(system));
    write_defaults(paths, clock);
    let mut configs = ConfigWatch::new(paths.config.clone());
    // The server was handed this config; the watch only needs to know the file as it is.
    let _ = configs.changed();
    let (record, start) = MasterRecord::load_or_create(&paths.master, &paths.cwd)?;
    let host = Host::new(START_SIZE, forward_host_events(events.clone())?);
    let mut server = Server {
        store,
        clock,
        timing,
        watch: StoreWatch::default(),
        board: fold::board(Vec::new(), clock()),
        sent_board: None,
        sent_master: None,
        known: HashSet::new(),
        versions: Versions::seeded(&system.tools),
        refreshed_at: Instant::now(),
        config,
        configs,
        env,
        record,
        master_file: paths.master.clone(),
        instructions: paths.instructions.clone(),
        host,
        panes: HashMap::new(),
        conns: HashMap::new(),
        next_conn: 0,
        attached: None,
        focus: PaneKey::Master,
        history: None,
        dirty: false,
        flushed_at: Instant::now(),
        events: events.clone(),
        forges: ForgeWatch::default(),
        pauses: PauseWatch::default(),
        trust: paths.trust.clone(),
        homes: paths.homes.clone(),
        log,
    };
    server.open_master(start);
    server.refresh();
    let acceptor = accept_in_background(listener, events, clock)?;

    let result = server.serve(&inbox);
    drop(acceptor);
    drop(signals);
    let _ = fs::remove_file(&paths.socket);
    result?;
    server_log::write(clock(), "stopped");
    Ok(())
}

impl Server {
    /// Runs until something stops the server; why, once its panes are closed.
    fn serve(&mut self, inbox: &Receiver<Event>) -> Result<Stop> {
        loop {
            let watch = WATCH_EVERY.saturating_sub(self.refreshed_at.elapsed());
            let wait = if self.dirty {
                watch.min(FRAME_EVERY.saturating_sub(self.flushed_at.elapsed()))
            } else if let Some(deadline) = self.host.sync_deadline(&self.focus) {
                watch.min(deadline.saturating_duration_since(Instant::now()))
            } else {
                watch
            };
            match inbox.recv_timeout(wait) {
                Ok(event) => {
                    if let ControlFlow::Break(stop) = self.handle(event) {
                        server_log::write((self.clock)(), &format!("stopping: {stop}"));
                        self.stop(inbox);
                        return Ok(stop);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => bail!("the server lost its event channel"),
            }
            if self.refreshed_at.elapsed() >= WATCH_EVERY {
                if let Some(log) = &self.log {
                    // An error cannot be logged; the next tick tries again.
                    let _ = server_log::follow(log, server_log::CAP);
                }
                self.drop_lingering();
                self.deliver_news();
                self.refresh();
                self.notice_stalled_starts();
                self.show_dialogs();
                self.ask_forges();
                self.pause_idle();
                self.type_lines();
                self.dismiss_dialogs();
            }
            if self
                .host
                .sync_deadline(&self.focus)
                .is_some_and(|deadline| deadline <= Instant::now())
            {
                // A held update shows once it times out, though the program writes nothing more.
                self.dirty = true;
            }
            self.flush();
        }
    }

    /// One event; Break once the server should stop.
    fn handle(&mut self, event: Event) -> ControlFlow<Stop> {
        match event {
            Event::Accepted(stream) => self.accept(stream),
            Event::Message(conn, message) => return self.message(conn, message),
            Event::Gone(conn) => self.drop_conn(conn),
            Event::Unwritable(conn) => self.mute(conn, "a write to it failed"),
            Event::Unreadable(conn) => self.refuse_unreadable(conn),
            Event::Signal { name, from } => return ControlFlow::Break(Stop::Signal { name, from }),
            Event::Forge(answer) => self.forge_answer(answer),
            Event::Paused(finished) => self.pause_finished(finished),
            Event::Host(HostEvent::Output(key, bytes)) => {
                let fed = self.host.feed(&key, &bytes);
                for status in fed.statuses {
                    self.program_status(&key, status);
                }
                for startup in fed.startups {
                    self.startup_dialog(&key, startup);
                }
                if key == self.focus {
                    self.dirty = true;
                    if let Some(text) = fed.copied {
                        self.send_clipboard(text);
                    }
                }
            }
            Event::Host(HostEvent::Exited(key, code)) => {
                self.host.exited(&key, code);
                let closed = self.host.status(&key).is_none();
                let (resumed_at, unresumed_at) =
                    self.panes.get_mut(&key).map_or((None, None), |pane| {
                        (pane.resumed.take(), pane.unresumed.take())
                    });
                let at_once = |at: Option<Instant>| {
                    !closed
                        && code != Some(0)
                        && at.is_some_and(|at| at.elapsed() < self.timing.resume_grace)
                };
                if at_once(resumed_at) {
                    self.open_fresh(&key);
                } else if at_once(unresumed_at) {
                    self.open_resumed(&key);
                } else {
                    if !closed {
                        self.end_dialog(&key);
                    }
                    self.notice_exited_worker(&key, code);
                }
                self.tell_closed(&key);
                self.send_panes();
                if key == self.focus {
                    self.dirty = true;
                }
            }
        }
        ControlFlow::Continue(())
    }

    /// Closes every pane and waits for them to exit; forgets the master, so the next start is a new one.
    fn stop(&mut self, inbox: &Receiver<Event>) {
        if let Err(error) = fs::remove_file(&self.master_file)
            && error.kind() != ErrorKind::NotFound
        {
            server_log::write(
                (self.clock)(),
                &format!("could not forget the master: {error}"),
            );
        }
        let keys: Vec<PaneKey> = self.host.keys().copied().collect();
        for key in &keys {
            self.host.close(key);
        }
        let deadline = Instant::now() + STOP_WAIT;
        while self.host.any_running() {
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            match inbox.recv_timeout(left) {
                Ok(Event::Host(HostEvent::Exited(key, code))) => self.host.exited(&key, code),
                Ok(Event::Host(HostEvent::Output(key, bytes))) => {
                    self.host.feed(&key, &bytes);
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
        let conns: Vec<ConnId> = self.conns.keys().copied().collect();
        for conn in conns {
            self.drop_conn(conn);
        }
    }
}

/// The servers of this process that watch for signals, and the flag that lets SIGTERM, SIGINT and
/// SIGHUP act as by default while none does, so a process that outlives its servers still dies
/// on them.
struct Watchers {
    count: usize,
    none: Option<Arc<AtomicBool>>,
}

static WATCHERS: Mutex<Watchers> = Mutex::new(Watchers {
    count: 0,
    none: None,
});

fn watchers() -> MutexGuard<'static, Watchers> {
    WATCHERS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Counts one more server that watches; the first registers the default actions, once.
fn watcher_started() -> Result<()> {
    let mut watchers = watchers();
    let none = if let Some(none) = &watchers.none {
        none.clone()
    } else {
        let none = Arc::new(AtomicBool::new(false));
        for signal in STOPPING {
            flag::register_conditional_default(signal, none.clone())
                .context("could not keep the default action of SIGTERM, SIGINT and SIGHUP")?;
        }
        watchers.none = Some(none.clone());
        none
    };
    watchers.count += 1;
    none.store(false, Ordering::SeqCst);
    Ok(())
}

fn watcher_ended() {
    let mut watchers = watchers();
    watchers.count = watchers.count.saturating_sub(1);
    if watchers.count == 0
        && let Some(none) = &watchers.none
    {
        none.store(true, Ordering::SeqCst);
    }
}

/// The signals that stop the server.
const STOPPING: [i32; 3] = [SIGTERM, SIGINT, SIGHUP];

/// The "signals" thread; dropped, it stops watching and waits for the thread to end.
struct SignalWatch {
    handle: Handle,
    thread: Option<JoinHandle<()>>,
}

impl Drop for SignalWatch {
    fn drop(&mut self) {
        self.handle.close();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        watcher_ended();
    }
}

/// SIGTERM, SIGINT and SIGHUP stop the server as StopServer does, with who sent them, until the
/// SignalWatch is dropped.
fn stop_on_signals(events: Sender<Event>) -> Result<SignalWatch> {
    let mut signals = SignalsInfo::<WithOrigin>::new(STOPPING)
        .context("could not watch for SIGTERM, SIGINT and SIGHUP")?;
    watcher_started()?;
    // Dropped on an error below, it counts the watcher ended again.
    let mut watch = SignalWatch {
        handle: signals.handle(),
        thread: None,
    };
    let thread = threads::spawn("signals", move || {
        for origin in signals.forever() {
            let event = Event::Signal {
                name: signal_name(origin.signal).unwrap_or("a signal"),
                from: origin
                    .process
                    .and_then(|process| u32::try_from(process.pid).ok()),
            };
            if events.send(event).is_err() {
                return;
            }
        }
    })
    .context("could not start the thread that watches for signals")?;
    watch.thread = Some(thread);
    Ok(watch)
}

#[cfg(test)]
mod tests;

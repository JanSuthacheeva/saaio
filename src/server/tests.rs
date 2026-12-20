//! Tests of `server` over a real socket: panes, the master, UIs, typing, news, pauses, stop

mod agy;
mod agy_turns;
mod program_status;

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;

use rustix::process::{Pid, Signal, kill_process};
use tempfile::TempDir;

use super::*;
use crate::adapter::Adapter;
use crate::binaries::Binary;
use crate::config::Agent;
use crate::event::{Event as LogEvent, EventKind};
use crate::fixtures::{self, executable, warm_executable};
use crate::id::FlowId;
use crate::identity;
use crate::launch::pane::HOSTED;
use crate::launch::worktree::workspace_for;
use crate::proto::{self, Frame, PROTOCOL_VERSION, PaneStatus, Peer, Role};
use crate::registry::Registry;
use crate::store::{Busy, Waiter};
use crate::trust::Trust;
use crate::view::{MasterTurn, State, Workspace};

/// A server whose master is `cat`, run on its own thread.
fn start(dir: &Path) -> (ServerPaths, thread::JoinHandle<Result<()>>) {
    start_with(
        dir,
        Agent {
            command: vec!["cat".into()],
            prompt: None,
            adapter: None,
            resume: Some(vec!["cat".into()]),
        },
    )
}

fn start_with(dir: &Path, agent: Agent) -> (ServerPaths, thread::JoinHandle<Result<()>>) {
    start_with_agents(dir, BTreeMap::from([("claude".to_string(), agent)]))
}

/// How long a test waits for what should happen soon; only a failing test waits this long.
const PATIENCE: Duration = Duration::from_secs(30);

/// Quick to type and to call a start stalled, never quick to give up on a typed line.
fn quick() -> Timing {
    Timing {
        quiet: Duration::from_millis(200),
        first_turn_grace: Duration::from_millis(300),
        unstarted: Duration::from_secs(30),
        hello: Duration::from_millis(500),
        write: Duration::from_secs(2),
        linger: PATIENCE,
        // As long as the tests' patience, so a slow machine never mistakes a failed start for the
        // agent's own exit.
        resume_grace: PATIENCE,
    }
}

/// Polls `done` until it holds; fails with `what` after PATIENCE.
fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + PATIENCE;
    while !done() {
        assert!(Instant::now() < deadline, "{what}");
        thread::sleep(Duration::from_millis(20));
    }
}

/// Reads messages until `done` holds for one; fails with `what` after PATIENCE.
fn recv_until(stream: &mut UnixStream, what: &str, mut done: impl FnMut(ServerMsg) -> bool) {
    let deadline = Instant::now() + PATIENCE;
    while !done(recv(stream)) {
        assert!(Instant::now() < deadline, "{what}");
    }
}

fn start_with_agents(
    dir: &Path,
    agents: BTreeMap<String, Agent>,
) -> (ServerPaths, thread::JoinHandle<Result<()>>) {
    start_at(dir, agents, || 0)
}

/// A server whose master is `cat`, on the clock given.
fn start_at(
    dir: &Path,
    agents: BTreeMap<String, Agent>,
    clock: fn() -> u64,
) -> (ServerPaths, thread::JoinHandle<Result<()>>) {
    start_timed(dir, agents, quick(), clock)
}

/// The binary a test server says it started from.
const FLOW_EXE: &str = "/opt/saaio/bin/saaio";

fn start_timed(
    dir: &Path,
    agents: BTreeMap<String, Agent>,
    timing: Timing,
    clock: fn() -> u64,
) -> (ServerPaths, thread::JoinHandle<Result<()>>) {
    let paths = ServerPaths {
        socket: dir.join("server.sock"),
        master: dir.join("master.json"),
        instructions: dir.join("master.md"),
        config: Some(dir.join("config/config.toml")),
        theme: Some(dir.join("config/theme.toml")),
        cwd: std::env::current_dir().unwrap(),
        trust: Some(trust_in(dir)),
        homes: Homes {
            claude: dir.join("claude"),
            gemini: dir.join("gemini"),
        },
    };
    let thread_paths = paths.clone();
    let store = Store::at(dir.to_path_buf());
    let mut config = Config::default();
    config.agents = agents;
    threads::watch_here();
    let handle = threads::spawn("server", move || {
        run(
            &thread_paths,
            store,
            config,
            LaunchEnv {
                flow_exe: PathBuf::from(FLOW_EXE),
                ..LaunchEnv::default()
            },
            &System::default(),
            timing,
            clock,
        )
    })
    .unwrap();
    wait_until("the server did not start", || {
        UnixStream::connect(&paths.socket).is_ok()
    });
    // It listens before it has written its files and read config.toml; it answers after.
    let mut ready = connect(&paths.socket, Role::Control);
    assert!(matches!(recv(&mut ready), ServerMsg::Welcome { .. }));
    (paths, handle)
}

fn peer(pid: u32) -> Peer {
    Peer {
        pid,
        cwd: "/work".into(),
        build: "test".into(),
    }
}

fn connect(socket: &Path, role: Role) -> UnixStream {
    connect_as(socket, role, peer(1))
}

fn connect_as(socket: &Path, role: Role, peer: Peer) -> UnixStream {
    let mut stream = UnixStream::connect(socket).unwrap();
    stream.set_read_timeout(Some(PATIENCE)).unwrap();
    proto::write_msg(
        &mut stream,
        &ClientMsg::Hello {
            version: PROTOCOL_VERSION,
            role,
            peer,
        },
    )
    .unwrap();
    stream
}

fn recv(stream: &mut UnixStream) -> ServerMsg {
    proto::read_msg(stream).unwrap().expect("a message")
}

fn text(frame: &Frame, row: u16) -> String {
    frame
        .rows
        .iter()
        .find(|(index, _)| *index == row)
        .map(|(_, cells)| {
            cells
                .iter()
                .map(|cell| cell.text.as_str())
                .collect::<String>()
        })
        .unwrap_or_default()
        .trim_end()
        .to_string()
}

#[test]
fn a_ui_attaches_types_into_the_master_and_sees_it() {
    let dir = TempDir::new().unwrap();
    let (paths, handle) = start(dir.path());
    let size = Size { cols: 30, rows: 6 };

    let mut ui = connect(&paths.socket, Role::Attach { size });

    assert_eq!(
        recv(&mut ui),
        ServerMsg::Welcome {
            version: PROTOCOL_VERSION,
            server: Binary {
                exe: PathBuf::from(FLOW_EXE),
                build: BUILD.to_string(),
            },
        }
    );
    let ServerMsg::Master { cwd, .. } = recv(&mut ui) else {
        panic!("expected where the master runs");
    };
    assert_eq!(cwd, std::env::current_dir().unwrap().display().to_string());
    let ServerMsg::Board(board) = recv(&mut ui) else {
        panic!("expected the board");
    };
    assert_eq!(board.count, 0);
    let ServerMsg::Panes(panes) = recv(&mut ui) else {
        panic!("expected the panes");
    };
    assert_eq!(panes[0].key, PaneKey::Master);
    assert_eq!(panes[0].status, PaneStatus::Running);
    let ServerMsg::Frame(first) = recv(&mut ui) else {
        panic!("expected a full frame");
    };
    assert!(first.full);
    assert_eq!(first.rows.len(), 6);
    assert_eq!(first.rows[0].1.len(), 30);

    proto::write_msg(&mut ui, &ClientMsg::Input(b"hello\r".to_vec())).unwrap();
    recv_until(
        &mut ui,
        "never saw the echo",
        |message| matches!(message, ServerMsg::Frame(frame) if text(&frame, 0).contains("hello")),
    );

    stop(&paths, handle);
    assert!(!paths.socket.exists());
    assert!(!paths.master.exists(), "a stop ends the master for good");
}

#[test]
fn shows_a_synchronized_update_its_program_never_ends_past_its_timeout() {
    let dir = TempDir::new().unwrap();
    let held = vec![
        "sh".into(),
        "-c".into(),
        r"read go; printf '\033[?2026hheld'; exec sleep 60".into(),
    ];
    let (paths, handle) = start_with(
        dir.path(),
        Agent {
            command: held.clone(),
            prompt: None,
            adapter: None,
            resume: Some(held),
        },
    );
    let mut ui = connect(
        &paths.socket,
        Role::Attach {
            size: Size { cols: 30, rows: 6 },
        },
    );

    proto::write_msg(&mut ui, &ClientMsg::Input(b"\r".to_vec())).unwrap();

    recv_until(
        &mut ui,
        "the held update never showed",
        |message| matches!(message, ServerMsg::Frame(frame) if (0..6).any(|row| text(&frame, row).contains("held"))),
    );
    stop(&paths, handle);
}

#[test]
fn tells_the_ui_where_the_masters_turn_and_context_stand_from_its_start() {
    let dir = TempDir::new().unwrap();
    let store = Store::at(dir.path().to_path_buf());
    let old = MasterTurn {
        state: State::Waiting,
        at: 1,
    };
    let old_context = crate::live::Context {
        percent: 88,
        tokens: 176_000,
        at: 1,
        exact: true,
    };
    store.set_master_turn(&old).unwrap();
    store.set_master_context(&old_context).unwrap();
    let (paths, handle) = start(dir.path());
    let mut ui = connect(
        &paths.socket,
        Role::Attach {
            size: Size { cols: 30, rows: 4 },
        },
    );

    let first = loop {
        if let ServerMsg::Master { turn, context, .. } = recv(&mut ui) {
            break (turn, context);
        }
    };
    assert_eq!(first, (None, None), "a master that opens starts fresh");
    let working = MasterTurn {
        state: State::Working,
        at: 2,
    };
    store.set_master_turn(&working).unwrap();
    recv_until(&mut ui, "the turn never reached the ui", |message| {
        let ServerMsg::Master { turn, .. } = message else {
            return false;
        };
        assert_eq!(turn, Some(working));
        true
    });
    let next_context = crate::live::Context {
        percent: 15,
        tokens: 30_000,
        at: 3,
        exact: true,
    };
    store.set_master_context(&next_context).unwrap();
    recv_until(&mut ui, "the context never reached the ui", |message| {
        let ServerMsg::Master { context, .. } = message else {
            return false;
        };
        assert_eq!(
            context,
            Some(crate::view::ContextUse {
                percent: 15,
                tokens: 30_000,
            })
        );
        true
    });

    proto::write_msg(&mut ui, &ClientMsg::StopServer).unwrap();
    joined(handle);
}

/// A flow with a worktree at dir/<name>, as `saaio start` leaves it.
fn started_flow(store: &Store, dir: &Path, name: &str, agent: &str) -> FlowId {
    let id = store.create(&fixtures::started(name, "x")).unwrap();
    let path = dir.join(name);
    fs::create_dir_all(&path).unwrap();
    let workspace = Workspace {
        path: path.display().to_string(),
        ..fixtures::workspace(name, agent)
    };
    store
        .append(id, &LogEvent::new(1, workspace.into()))
        .unwrap();
    id
}

fn status_of(panes: &[crate::proto::PaneInfo], id: FlowId) -> Option<PaneStatus> {
    let key = PaneKey::Flow(id);
    panes
        .iter()
        .find(|pane| pane.key == key)
        .map(|pane| pane.status.clone())
}

#[test]
fn a_codex_worker_that_never_starts_a_turn_waits_once() {
    let dir = TempDir::new().unwrap();
    let store = Store::at(dir.path().to_path_buf());
    let id = started_flow(&store, dir.path(), "stalled", "codex");
    let fake_codex = dir.path().join("fake-codex");
    executable(&fake_codex, "#!/bin/sh\nsleep 30\n");
    let codex = Agent {
        command: vec![fake_codex.display().to_string()],
        prompt: None,
        adapter: Some(Adapter::Codex),
        resume: None,
    };
    let (paths, handle) =
        start_with_agents(dir.path(), BTreeMap::from([("codex".to_string(), codex)]));

    let stalls = || {
        store
            .events(id)
            .unwrap()
            .iter()
            .filter(|event| {
                matches!(
                    &event.kind,
                    EventKind::Waiting { question, .. }
                        if question.starts_with(super::startup::STALLED_START)
                )
            })
            .count()
    };
    wait_until("the start never stalled", || stalls() > 0);
    thread::sleep(WATCH_EVERY * 2);
    assert_eq!(stalls(), 1, "once");

    stop(&paths, handle);
}

/// The questions of the stalled-start Waitings in a flow's log.
fn stall_questions(store: &Store, id: FlowId) -> Vec<String> {
    store
        .events(id)
        .unwrap()
        .into_iter()
        .filter_map(|event| match event.kind {
            EventKind::Waiting { question, .. }
                if question.starts_with(super::startup::STALLED_START) =>
            {
                Some(question)
            }
            _ => None,
        })
        .collect()
}

/// A Claude Code worker that shows `lines` and then reads its input, never running a hook.
fn stuck_claude(dir: &Path, lines: &[&str]) -> Agent {
    let path = dir.join("fake-claude");
    let quoted: Vec<String> = lines.iter().map(|line| format!("'{line}'")).collect();
    let script = format!(
        "#!/bin/sh\nprintf '%s\\r\\n' {}\nexec cat\n",
        quoted.join(" ")
    );
    warm_executable(&path, &script);
    Agent {
        command: vec![path.display().to_string()],
        prompt: None,
        adapter: Some(Adapter::ClaudeCode),
        resume: None,
    }
}

/// What Claude Code shows after a first prompt naming a command it does not know.
const UNKNOWN_COMMAND: &[&str] = &[
    "\u{23fa} Unknown command: /nosuchcommand",
    "",
    "\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}",
    "\u{276f}",
    "\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}",
    "  status one",
    "  status two",
];

#[test]
fn a_claude_code_worker_that_never_starts_a_turn_waits_once_with_its_screen() {
    let dir = TempDir::new().unwrap();
    let store = Store::at(dir.path().to_path_buf());
    let id = started_flow(&store, dir.path(), "stalled", "claude-code");
    let claude = stuck_claude(dir.path(), UNKNOWN_COMMAND);
    let agents = BTreeMap::from([("claude-code".to_string(), claude)]);
    // The screen is read off the pane's own thread, which a loaded machine may run late.
    let timing = Timing {
        first_turn_grace: Duration::from_secs(2),
        ..quick()
    };
    let (paths, handle) = start_timed(dir.path(), agents, timing, || 0);

    wait_until("the start never stalled", || {
        !stall_questions(&store, id).is_empty()
    });
    thread::sleep(WATCH_EVERY * 2);
    let questions = stall_questions(&store, id);
    assert_eq!(questions.len(), 1, "once: {questions:?}");
    assert!(
        questions[0].contains("Unknown command: /nosuchcommand"),
        "{}",
        questions[0]
    );

    stop(&paths, handle);
}

#[test]
fn a_turn_that_began_never_stalls() {
    let dir = TempDir::new().unwrap();
    let store = Store::at(dir.path().to_path_buf());
    let id = started_flow(&store, dir.path(), "began", "claude-code");
    let claude = stuck_claude(dir.path(), &["working"]);
    let agents = BTreeMap::from([("claude-code".to_string(), claude)]);
    let grace = Duration::from_secs(2);
    let timing = Timing {
        first_turn_grace: grace,
        ..quick()
    };
    let (paths, handle) = start_timed(dir.path(), agents, timing, || 0);
    let waiter = Waiter::Flow(id);

    wait_until("the worker never opened", || store.agent(id).is_some());
    store.set_busy(&waiter, Busy::Turn).unwrap();
    thread::sleep(grace + WATCH_EVERY * 2);
    assert_eq!(stall_questions(&store, id), Vec::<String>::new());
    store.set_busy(&waiter, Busy::Idle).unwrap();
    thread::sleep(grace + WATCH_EVERY * 2);

    assert_eq!(stall_questions(&store, id), Vec::<String>::new());
    stop(&paths, handle);
}

#[test]
fn an_exited_worker_blocks_once_with_its_code_and_final_output() {
    let dir = TempDir::new().unwrap();
    let store = Store::at(dir.path().to_path_buf());
    let id = started_flow(&store, dir.path(), "dead", "shell");
    let shell = Agent {
        command: vec![
            "sh".into(),
            "-c".into(),
            "printf 'one\\ntwo\\n'; exit 23".into(),
        ],
        prompt: Some(String::new()),
        adapter: None,
        resume: None,
    };
    let (paths, handle) =
        start_with_agents(dir.path(), BTreeMap::from([("shell".to_string(), shell)]));

    let blocked = || {
        store
            .events(id)
            .unwrap()
            .into_iter()
            .find_map(|event| match event.kind {
                EventKind::Blocked { reason } => Some(reason),
                _ => None,
            })
    };
    wait_until("the worker did not block", || blocked().is_some());
    let reason = blocked().unwrap();
    assert!(reason.contains("code 23"), "{reason}");
    assert!(reason.contains("one\ntwo"), "{reason}");
    thread::sleep(WATCH_EVERY * 2);
    assert_eq!(
        store
            .events(id)
            .unwrap()
            .iter()
            .filter(|event| matches!(event.kind, EventKind::Blocked { .. }))
            .count(),
        1
    );

    stop(&paths, handle);
}

#[test]
fn a_failed_resume_retries_fresh_before_blocking() {
    let dir = TempDir::new().unwrap();
    let store = Store::at(dir.path().to_path_buf());
    let id = started_flow(&store, dir.path(), "retry", "shell");
    store
        .append(
            id,
            &LogEvent::new(
                2,
                EventKind::Workspace {
                    path: dir.path().join("retry").display().to_string(),
                    branch: Some("flow/retry".into()),
                    slot: Some(1),
                    window: Some(HOSTED.into()),
                    agent: "shell".into(),
                    base: None,
                },
            ),
        )
        .unwrap();
    let shell = Agent {
        command: vec!["sh".into(), "-c".into(), "touch fresh; exec cat".into()],
        prompt: Some(String::new()),
        adapter: None,
        resume: Some(vec!["sh".into(), "-c".into(), "exit 23".into()]),
    };
    let (paths, handle) =
        start_with_agents(dir.path(), BTreeMap::from([("shell".to_string(), shell)]));

    wait_until("the worker never started fresh", || {
        dir.path().join("retry/fresh").exists()
    });
    assert_eq!(
        store
            .events(id)
            .unwrap()
            .iter()
            .filter(|event| matches!(event.kind, EventKind::Blocked { .. }))
            .count(),
        0
    );
    stop(&paths, handle);
}

/// A fake Claude Code that touches `resumed` in its folder when it resumes, else `fresh`.
fn fake_claude_code(dir: &Path) -> Agent {
    let script = dir.join("fake-claude");
    executable(
        &script,
        "#!/bin/sh\ncase \" $* \" in *\" --resume \"*) touch resumed ;; *) touch fresh ;; esac\nexec cat\n",
    );
    let script = script.display().to_string();
    Agent {
        command: vec![script.clone(), "--session-id".into(), "{id}".into()],
        prompt: Some(String::new()),
        adapter: Some(Adapter::ClaudeCode),
        resume: Some(vec![script, "--resume".into(), "{id}".into()]),
    }
}

/// A flow whose worker ran once in saaio ui: its window is HOSTED.
fn hosted_flow(store: &Store, dir: &Path, name: &str, agent: &str) -> FlowId {
    let id = started_flow(store, dir, name, agent);
    store
        .append(
            id,
            &LogEvent::new(
                2,
                EventKind::Workspace {
                    path: dir.join(name).display().to_string(),
                    branch: Some(format!("flow/{name}")),
                    slot: Some(1),
                    window: Some(HOSTED.into()),
                    agent: agent.into(),
                    base: None,
                },
            ),
        )
        .unwrap();
    id
}

#[test]
fn a_claude_code_worker_with_no_conversation_starts_fresh() {
    let dir = TempDir::new().unwrap();
    let store = Store::at(dir.path().to_path_buf());
    hosted_flow(&store, dir.path(), "untrusted", "fake-claude");
    fs::create_dir_all(dir.path().join("claude/projects/-x")).unwrap();
    let claude = fake_claude_code(dir.path());
    let (paths, handle) = start_with_agents(
        dir.path(),
        BTreeMap::from([("fake-claude".to_string(), claude)]),
    );

    let folder = dir.path().join("untrusted");
    wait_until("the worker never started fresh", || {
        folder.join("fresh").exists()
    });
    assert!(!folder.join("resumed").exists());
    stop(&paths, handle);
}

#[test]
fn a_claude_code_worker_with_a_transcript_resumes() {
    let dir = TempDir::new().unwrap();
    let store = Store::at(dir.path().to_path_buf());
    let id = hosted_flow(&store, dir.path(), "talked", "fake-claude");
    let project = dir.path().join("claude/projects/-x");
    fs::create_dir_all(&project).unwrap();
    fs::write(project.join(format!("{id}.jsonl")), "").unwrap();
    let claude = fake_claude_code(dir.path());
    let (paths, handle) = start_with_agents(
        dir.path(),
        BTreeMap::from([("fake-claude".to_string(), claude)]),
    );

    let folder = dir.path().join("talked");
    wait_until("the worker never resumed", || {
        folder.join("resumed").exists()
    });
    assert!(!folder.join("fresh").exists());
    stop(&paths, handle);
}

/// A fake Claude Code whose program is `bin/<program>`: it answers `--version` with `version`,
/// touching `probed` beside `bin`, and writes the arguments of any other start to `args` in its
/// folder.
fn fake_claude_code_versioned(dir: &Path, program: &str, version: &str) -> Agent {
    let bin = dir.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let script = bin.join(program);
    let probed = dir.join("probed");
    warm_executable(
        &script,
        &format!(
            "#!/bin/sh\n[ $# -eq 0 ] && exit 0\n[ \"$1\" = --version ] && touch '{}' && echo '{version} (Claude Code)' && exit 0\necho \"$*\" > args\nexec cat\n",
            probed.display()
        ),
    );
    let script = script.display().to_string();
    Agent {
        command: vec![script.clone(), "--session-id".into(), "{id}".into()],
        prompt: Some(String::new()),
        adapter: Some(Adapter::ClaudeCode),
        resume: Some(vec![script, "--resume".into(), "{id}".into()]),
    }
}

/// The arguments a hosted flow's worker resumed with, run by a fake Claude Code at `program` that
/// answers `version`, and whether the server asked its version.
fn resumed_args(program: &str, version: &str) -> (String, bool) {
    let dir = TempDir::new().unwrap();
    let store = Store::at(dir.path().to_path_buf());
    let id = hosted_flow(&store, dir.path(), "talked", "versioned");
    let project = dir.path().join("claude/projects/-x");
    fs::create_dir_all(&project).unwrap();
    fs::write(project.join(format!("{id}.jsonl")), "").unwrap();
    let claude = fake_claude_code_versioned(dir.path(), program, version);
    let (paths, handle) = start_with_agents(
        dir.path(),
        BTreeMap::from([("versioned".to_string(), claude)]),
    );

    let args = dir.path().join("talked/args");
    wait_until("the worker never resumed", || {
        fs::read_to_string(&args).is_ok_and(|text| text.contains("--resume"))
    });
    let text = fs::read_to_string(&args).unwrap();
    let probed = dir.path().join("probed").exists();
    stop(&paths, handle);
    (text, probed)
}

#[test]
fn a_resumed_claude_code_worker_reads_this_launchs_instructions_where_its_version_can() {
    for (version, flagged) in [("2.1.340", true), ("2.1.256", false)] {
        let (text, probed) = resumed_args("claude", version);
        assert!(probed, "{version}: never asked");
        assert_eq!(
            text.contains("--system-prompt-snapshot off"),
            flagged,
            "{version}: {text}"
        );
    }
}

#[test]
fn a_claude_code_wrapper_of_another_name_resumes_unasked() {
    let (text, probed) = resumed_args("claude-wrapper", "2.1.340");
    assert!(
        !probed,
        "a program not named claude is never run for its version"
    );
    assert!(!text.contains("--system-prompt-snapshot"), "{text}");
}

/// A fake Claude Code that keeps its transcripts elsewhere: its first command fails at once, as
/// Claude Code refuses a session id it already used; its resume touches `resumed` in its folder.
fn fake_claude_code_kept_elsewhere(dir: &Path) -> Agent {
    let script = dir.join("fake-claude-elsewhere");
    executable(
        &script,
        "#!/bin/sh\ncase \" $* \" in *\" --resume \"*) touch resumed; exec cat ;; esac\necho 'Error: Session ID is already in use.'\nexit 1\n",
    );
    let script = script.display().to_string();
    Agent {
        command: vec![script.clone(), "--session-id".into(), "{id}".into()],
        prompt: Some(String::new()),
        adapter: Some(Adapter::ClaudeCode),
        resume: Some(vec![script, "--resume".into(), "{id}".into()]),
    }
}

#[test]
fn a_claude_code_worker_fresh_for_want_of_a_transcript_resumes_when_refused() {
    let dir = TempDir::new().unwrap();
    let store = Store::at(dir.path().to_path_buf());
    let id = hosted_flow(&store, dir.path(), "elsewhere", "fake-claude");
    fs::create_dir_all(dir.path().join("claude/projects/-x")).unwrap();
    let claude = fake_claude_code_kept_elsewhere(dir.path());
    let (paths, handle) = start_with_agents(
        dir.path(),
        BTreeMap::from([("fake-claude".to_string(), claude)]),
    );

    let folder = dir.path().join("elsewhere");
    wait_until("the worker never resumed", || {
        folder.join("resumed").exists()
    });
    thread::sleep(WATCH_EVERY * 2);
    assert!(
        !store
            .events(id)
            .unwrap()
            .iter()
            .any(|event| matches!(event.kind, EventKind::Blocked { .. }))
    );
    stop(&paths, handle);
}

#[test]
fn an_exited_idle_worker_keeps_its_state() {
    let dir = TempDir::new().unwrap();
    let store = Store::at(dir.path().to_path_buf());
    let id = started_flow(&store, dir.path(), "idle", "shell");
    store
        .append(
            id,
            &LogEvent::new(
                2,
                EventKind::Idle {
                    note: String::new(),
                },
            ),
        )
        .unwrap();
    let shell = Agent {
        command: vec!["sh".into(), "-c".into(), "exit 23".into()],
        prompt: Some(String::new()),
        adapter: None,
        resume: None,
    };
    let (paths, handle) =
        start_with_agents(dir.path(), BTreeMap::from([("shell".to_string(), shell)]));
    let mut ui = connect(
        &paths.socket,
        Role::Attach {
            size: Size { cols: 30, rows: 4 },
        },
    );
    let mut panes = Vec::new();

    let exited = PaneStatus::Exited { code: Some(23) };
    wait_for(&mut ui, &mut panes, id, Some(&exited));
    let flow = fold::fold(id, &store.events(id).unwrap(), None, 3).unwrap();
    assert_eq!(flow.state, State::Idle);
    proto::write_msg(&mut ui, &ClientMsg::StopServer).unwrap();
    joined(handle);
}

#[test]
fn opens_a_pane_for_every_started_flow_and_marks_it_hosted() {
    let dir = TempDir::new().unwrap();
    let store = Store::at(dir.path().to_path_buf());
    let cat = Agent {
        command: vec!["cat".into()],
        prompt: None,
        adapter: None,
        resume: Some(vec!["cat".into()]),
    };
    let broken = Agent {
        command: vec!["/nonexistent/flow-agent".into()],
        prompt: None,
        adapter: None,
        resume: None,
    };
    let csv = started_flow(&store, dir.path(), "csv", "claude");
    let odd = started_flow(&store, dir.path(), "odd", "codex");
    let (paths, handle) = start_with_agents(
        dir.path(),
        BTreeMap::from([("claude".to_string(), cat), ("broken".to_string(), broken)]),
    );
    let mut ui = connect(
        &paths.socket,
        Role::Attach {
            size: Size { cols: 30, rows: 4 },
        },
    );
    let later = started_flow(&store, dir.path(), "later", "broken");

    let mut flows = 0;
    let mut panes = Vec::new();
    recv_until(&mut ui, "not every flow got a pane", |message| {
        match message {
            ServerMsg::Board(board) => flows = board.count,
            ServerMsg::Panes(update) => panes = update,
            _ => {}
        }
        flows == 3 && status_of(&panes, later).is_some()
    });

    assert_eq!(status_of(&panes, csv), Some(PaneStatus::Running));
    assert_eq!(
        status_of(&panes, odd),
        Some(PaneStatus::Failed {
            reason: "no agent named codex".into()
        })
    );
    assert!(matches!(
        status_of(&panes, later),
        Some(PaneStatus::Failed { .. })
    ));
    let hosted = store.events(csv).unwrap().into_iter().any(|event| {
        matches!(event.kind, EventKind::Workspace { window: Some(ref w), .. } if w == HOSTED)
    });
    assert!(hosted, "an opened worker is marked hosted");
    let agent = store
        .agent(csv)
        .expect("an opened worker's agent pid is kept");
    let processes = crate::processes::list().unwrap();
    let running = processes.iter().find(|process| process.pid == agent);
    assert_eq!(running.map(|process| process.command.as_str()), Some("cat"));
    assert_eq!(
        store.agent(odd),
        None,
        "a worker that never started has none"
    );
    let blocked = store
        .events(later)
        .unwrap()
        .into_iter()
        .any(|event| matches!(event.kind, EventKind::Blocked { .. }));
    assert!(blocked, "a worker that cannot start blocks its flow");

    proto::write_msg(&mut ui, &ClientMsg::Focus(PaneKey::Flow(csv))).unwrap();
    proto::write_msg(&mut ui, &ClientMsg::Input(b"csv here\r".to_vec())).unwrap();
    recv_until(&mut ui, "the worker never echoed", |message| {
        matches!(message, ServerMsg::Frame(frame)
            if (0..4).any(|row| text(&frame, row).contains("csv here")))
    });

    proto::write_msg(&mut ui, &ClientMsg::StopServer).unwrap();
    joined(handle);
}

#[test]
fn a_worker_whose_start_cannot_be_recorded_never_starts() {
    let dir = TempDir::new().unwrap();
    let store = Store::at(dir.path().to_path_buf());
    let ran = dir.path().join("ran");
    let marking = Agent {
        command: vec![
            "sh".into(),
            "-c".into(),
            format!("touch {}; exec cat", ran.display()),
        ],
        prompt: Some(String::new()),
        adapter: None,
        resume: Some(vec!["cat".into()]),
    };
    let cat = Agent {
        command: vec!["cat".into()],
        prompt: None,
        adapter: None,
        resume: Some(vec!["cat".into()]),
    };
    let id = started_flow(&store, dir.path(), "unrecorded", "marking");
    let log = dir.path().join(format!("flows/{id}.jsonl"));
    fs::set_permissions(&log, fs::Permissions::from_mode(0o444)).unwrap();
    let (paths, handle) = start_with_agents(
        dir.path(),
        BTreeMap::from([
            ("claude".to_string(), cat),
            ("marking".to_string(), marking),
        ]),
    );
    let mut ui = connect(
        &paths.socket,
        Role::Attach {
            size: Size { cols: 30, rows: 4 },
        },
    );

    let mut panes = Vec::new();
    recv_until(&mut ui, "the worker never got a pane", |message| {
        if let ServerMsg::Panes(update) = message {
            panes = update;
        }
        status_of(&panes, id).is_some()
    });

    let status = status_of(&panes, id);
    assert!(
        matches!(&status, Some(PaneStatus::Failed { reason }) if reason.starts_with("could not record")),
        "{status:?}"
    );
    assert!(
        !ran.exists(),
        "an agent the next server could not resume ran"
    );
    proto::write_msg(&mut ui, &ClientMsg::StopServer).unwrap();
    joined(handle);
}

#[test]
fn a_worker_whose_agent_could_not_start_starts_fresh_when_reopened() {
    let dir = TempDir::new().unwrap();
    let store = Store::at(dir.path().to_path_buf());
    let late = dir.path().join("late-agent");
    let unresumable = Agent {
        command: vec![late.display().to_string()],
        prompt: None,
        adapter: None,
        resume: None,
    };
    let cat = Agent {
        command: vec!["cat".into()],
        prompt: None,
        adapter: None,
        resume: Some(vec!["cat".into()]),
    };
    let id = started_flow(&store, dir.path(), "late", "late");
    let (paths, handle) = start_with_agents(
        dir.path(),
        BTreeMap::from([
            ("claude".to_string(), cat),
            ("late".to_string(), unresumable),
        ]),
    );
    let mut ui = connect(
        &paths.socket,
        Role::Attach {
            size: Size { cols: 30, rows: 4 },
        },
    );
    let mut panes = Vec::new();
    recv_until(&mut ui, "the worker never failed to start", |message| {
        if let ServerMsg::Panes(update) = message {
            panes = update;
        }
        matches!(status_of(&panes, id), Some(PaneStatus::Failed { .. }))
    });

    executable(&late, "#!/bin/sh\nexec cat\n");
    proto::write_msg(&mut ui, &ClientMsg::Reopen(PaneKey::Flow(id))).unwrap();
    recv_until(
        &mut ui,
        "the worker never left its failed start",
        |message| {
            if let ServerMsg::Panes(update) = message {
                panes = update;
            }
            !matches!(status_of(&panes, id), Some(PaneStatus::Failed { reason }) if reason.starts_with("could not start"))
        },
    );
    assert_eq!(status_of(&panes, id), Some(PaneStatus::Running));

    proto::write_msg(&mut ui, &ClientMsg::StopServer).unwrap();
    joined(handle);
}

#[test]
fn a_worker_whose_fresh_start_cannot_open_after_a_failed_resume_blocks() {
    let dir = TempDir::new().unwrap();
    let store = Store::at(dir.path().to_path_buf());
    let id = hosted_flow(&store, dir.path(), "missing", "shell");
    let shell = Agent {
        command: vec![dir.path().join("missing-agent").display().to_string()],
        prompt: Some(String::new()),
        adapter: None,
        resume: Some(vec!["sh".into(), "-c".into(), "exit 23".into()]),
    };
    let (paths, handle) =
        start_with_agents(dir.path(), BTreeMap::from([("shell".to_string(), shell)]));

    wait_until("the worker's fresh start never blocked", || {
        store.events(id).unwrap().iter().any(|event| {
            matches!(&event.kind, EventKind::Blocked { reason }
                if reason.starts_with("could not start the agent: could not start "))
        })
    });
    stop(&paths, handle);
}

#[test]
fn closes_a_flow_pane_on_request_and_says_when_there_is_none() {
    let dir = TempDir::new().unwrap();
    let store = Store::at(dir.path().to_path_buf());
    let csv = started_flow(&store, dir.path(), "csv", "claude");
    let (paths, handle) = start(dir.path());
    let mut ui = connect(
        &paths.socket,
        Role::Attach {
            size: Size { cols: 30, rows: 4 },
        },
    );
    let mut panes = Vec::new();
    wait_for(&mut ui, &mut panes, csv, Some(&PaneStatus::Running));

    let closed = crate::client::close_flow(&paths.socket, csv, PATIENCE);
    let none = crate::client::close_flow(&paths.socket, fixtures::flow_id("nope"), PATIENCE);

    assert_eq!(closed.unwrap(), crate::client::Closing::Closed);
    assert_eq!(none.unwrap(), crate::client::Closing::NoPane);
    wait_for(&mut ui, &mut panes, csv, None);
    assert!(
        store
            .events(csv)
            .unwrap()
            .iter()
            .all(|event| !matches!(event.kind, EventKind::Blocked { .. })),
        "deliberately closing a working pane must not block its flow"
    );
    proto::write_msg(&mut ui, &ClientMsg::StopServer).unwrap();
    joined(handle);
    assert_eq!(
        crate::client::close_flow(&paths.socket, csv, Duration::from_secs(1)).unwrap(),
        crate::client::Closing::NoServer
    );
}

#[test]
fn closing_a_flow_that_does_not_exist_yet_never_keeps_it_from_opening() {
    let dir = TempDir::new().unwrap();
    let store = Store::at(dir.path().to_path_buf());
    let (paths, handle) = start(dir.path());
    let mut ui = connect(
        &paths.socket,
        Role::Attach {
            size: Size { cols: 30, rows: 4 },
        },
    );
    let id = fixtures::flow_id("csv");

    assert_eq!(
        crate::client::close_flow(&paths.socket, id, PATIENCE).unwrap(),
        crate::client::Closing::NoPane
    );
    fs::create_dir_all(dir.path().join("flows")).unwrap();
    let started = fixtures::started("csv", "x").to_line();
    fs::write(dir.path().join(format!("flows/{id}.jsonl")), started + "\n").unwrap();
    let path = dir.path().join("csv");
    fs::create_dir_all(&path).unwrap();
    let workspace = Workspace {
        path: path.display().to_string(),
        ..fixtures::workspace("csv", "claude")
    };
    store
        .append(id, &LogEvent::new(1, workspace.into()))
        .unwrap();

    let mut panes = Vec::new();
    wait_for(&mut ui, &mut panes, id, Some(&PaneStatus::Running));
    proto::write_msg(&mut ui, &ClientMsg::StopServer).unwrap();
    joined(handle);
}

/// Reads messages until the UI's pane list shows `want` for the flow.
fn wait_for(
    ui: &mut UnixStream,
    panes: &mut Vec<crate::proto::PaneInfo>,
    id: FlowId,
    want: Option<&PaneStatus>,
) {
    if status_of(panes, id).as_ref() == want {
        return;
    }
    recv_until(ui, &format!("{id} never became {want:?}"), |message| {
        if let ServerMsg::Panes(update) = message {
            *panes = update;
        }
        status_of(panes, id).as_ref() == want
    });
}

#[test]
fn reopens_an_exited_worker_but_refuses_finished_flows() {
    let dir = TempDir::new().unwrap();
    let store = Store::at(dir.path().to_path_buf());
    let csv = started_flow(&store, dir.path(), "csv", "claude");
    let old = started_flow(&store, dir.path(), "old", "claude");
    store
        .append(old, &LogEvent::new(2, EventKind::Ended))
        .unwrap();
    let done = started_flow(&store, dir.path(), "done", "claude");
    store
        .append(
            done,
            &LogEvent::new(
                2,
                EventKind::MergeRequest {
                    url: "https://github.com/a/b/pull/45".into(),
                },
            ),
        )
        .unwrap();
    store
        .append(done, &LogEvent::new(3, EventKind::Ended))
        .unwrap();
    let (paths, handle) = start(dir.path());
    let mut ui = connect(
        &paths.socket,
        Role::Attach {
            size: Size { cols: 30, rows: 4 },
        },
    );
    let mut panes = Vec::new();
    wait_for(&mut ui, &mut panes, csv, Some(&PaneStatus::Running));
    assert_eq!(
        status_of(&panes, old),
        None,
        "an ended flow does not open by itself"
    );

    proto::write_msg(&mut ui, &ClientMsg::Focus(PaneKey::Flow(csv))).unwrap();
    proto::write_msg(&mut ui, &ClientMsg::Input(b"\x04".to_vec())).unwrap();
    wait_for(
        &mut ui,
        &mut panes,
        csv,
        Some(&PaneStatus::Exited { code: Some(0) }),
    );
    proto::write_msg(&mut ui, &ClientMsg::Reopen(PaneKey::Flow(csv))).unwrap();
    wait_for(&mut ui, &mut panes, csv, Some(&PaneStatus::Running));
    proto::write_msg(&mut ui, &ClientMsg::Reopen(PaneKey::Flow(old))).unwrap();
    let refused = PaneStatus::Failed {
        reason: "finished flow cannot reopen; start a new flow".into(),
    };
    wait_for(&mut ui, &mut panes, old, Some(&refused));
    proto::write_msg(&mut ui, &ClientMsg::Reopen(PaneKey::Flow(done))).unwrap();
    wait_for(&mut ui, &mut panes, done, Some(&refused));

    proto::write_msg(&mut ui, &ClientMsg::StopServer).unwrap();
    joined(handle);
}

#[test]
fn reopen_reads_an_end_event_before_the_board_refreshes() {
    let dir = TempDir::new().unwrap();
    let store = Store::at(dir.path().to_path_buf());
    let id = started_flow(&store, dir.path(), "old", "claude");
    let (paths, handle) = start(dir.path());
    let mut ui = connect(
        &paths.socket,
        Role::Attach {
            size: Size { cols: 30, rows: 4 },
        },
    );
    let mut panes = Vec::new();
    wait_for(&mut ui, &mut panes, id, Some(&PaneStatus::Running));
    proto::write_msg(&mut ui, &ClientMsg::Focus(PaneKey::Flow(id))).unwrap();
    proto::write_msg(&mut ui, &ClientMsg::Input(b"\x04".to_vec())).unwrap();
    wait_for(
        &mut ui,
        &mut panes,
        id,
        Some(&PaneStatus::Exited { code: Some(0) }),
    );

    store
        .append(id, &LogEvent::new(2, EventKind::Ended))
        .unwrap();
    proto::write_msg(&mut ui, &ClientMsg::Reopen(PaneKey::Flow(id))).unwrap();
    let refused = PaneStatus::Failed {
        reason: "finished flow cannot reopen; start a new flow".into(),
    };
    wait_for(&mut ui, &mut panes, id, Some(&refused));

    proto::write_msg(&mut ui, &ClientMsg::StopServer).unwrap();
    joined(handle);
}

#[test]
fn reopen_refuses_to_launch_when_the_flow_log_is_unreadable() {
    let dir = TempDir::new().unwrap();
    let store = Store::at(dir.path().to_path_buf());
    let id = started_flow(&store, dir.path(), "gone", "claude");
    let (paths, handle) = start(dir.path());
    let mut ui = connect(
        &paths.socket,
        Role::Attach {
            size: Size { cols: 30, rows: 4 },
        },
    );
    let mut panes = Vec::new();
    wait_for(&mut ui, &mut panes, id, Some(&PaneStatus::Running));
    proto::write_msg(&mut ui, &ClientMsg::Focus(PaneKey::Flow(id))).unwrap();
    proto::write_msg(&mut ui, &ClientMsg::Input(b"\x04".to_vec())).unwrap();
    wait_for(
        &mut ui,
        &mut panes,
        id,
        Some(&PaneStatus::Exited { code: Some(0) }),
    );

    fs::remove_file(dir.path().join("flows").join(format!("{id}.jsonl"))).unwrap();
    proto::write_msg(&mut ui, &ClientMsg::Reopen(PaneKey::Flow(id))).unwrap();
    let refused = PaneStatus::Failed {
        reason: format!("could not check flow: no flow {id}"),
    };
    wait_for(&mut ui, &mut panes, id, Some(&refused));

    proto::write_msg(&mut ui, &ClientMsg::StopServer).unwrap();
    joined(handle);
}

#[test]
fn ends_every_unfinished_flow_before_a_stop_when_asked() {
    let dir = TempDir::new().unwrap();
    let store = Store::at(dir.path().to_path_buf());
    let csv = started_flow(&store, dir.path(), "csv", "claude");
    let done = started_flow(&store, dir.path(), "done", "claude");
    store
        .append(done, &LogEvent::new(2, EventKind::Ended))
        .unwrap();
    let (paths, handle) = start(dir.path());
    let mut ui = connect(
        &paths.socket,
        Role::Attach {
            size: Size { cols: 30, rows: 4 },
        },
    );
    let mut panes = Vec::new();
    wait_for(&mut ui, &mut panes, csv, Some(&PaneStatus::Running));

    proto::write_msg(&mut ui, &ClientMsg::EndFlows).unwrap();
    proto::write_msg(&mut ui, &ClientMsg::StopServer).unwrap();
    joined(handle);

    let ends = |id: FlowId| {
        store
            .events(id)
            .unwrap()
            .iter()
            .filter(|event| event.kind == EventKind::Ended)
            .count()
    };
    assert_eq!(ends(csv), 1);
    assert_eq!(ends(done), 1, "a finished flow is left alone");
}

#[test]
fn a_ui_that_attaches_again_starts_on_the_master() {
    let dir = TempDir::new().unwrap();
    let store = Store::at(dir.path().to_path_buf());
    let csv = started_flow(&store, dir.path(), "csv", "claude");
    let (paths, handle) = start(dir.path());
    let size = Size { cols: 30, rows: 4 };
    let mut first = connect(&paths.socket, Role::Attach { size });
    let mut panes = Vec::new();
    wait_for(&mut first, &mut panes, csv, Some(&PaneStatus::Running));
    proto::write_msg(&mut first, &ClientMsg::Focus(PaneKey::Flow(csv))).unwrap();
    proto::write_msg(&mut first, &ClientMsg::History(Some(3))).unwrap();
    drop(first);

    let mut again = connect(&paths.socket, Role::Attach { size });
    let frame = loop {
        if let ServerMsg::Frame(frame) = recv(&mut again) {
            break frame;
        }
    };

    assert_eq!(frame.key, PaneKey::Master);
    assert_eq!(frame.history, None);
    proto::write_msg(&mut again, &ClientMsg::StopServer).unwrap();
    joined(handle);
}

/// Whether the server closed `stream` without a word.
fn closed(stream: &mut UnixStream) -> bool {
    matches!(proto::read_msg::<_, ServerMsg>(stream), Ok(None) | Err(_))
}

#[test]
fn takes_nothing_before_a_hello_and_only_closeflow_from_a_control_connection() {
    let dir = TempDir::new().unwrap();
    let (paths, handle) = start(dir.path());

    let mut early = UnixStream::connect(&paths.socket).unwrap();
    early.set_read_timeout(Some(PATIENCE)).unwrap();
    proto::write_msg(&mut early, &ClientMsg::StopServer).unwrap();
    assert!(closed(&mut early), "a message before the hello");

    for message in [
        ClientMsg::StopServer,
        ClientMsg::EndFlows,
        ClientMsg::Input(b"x".to_vec()),
        ClientMsg::Hello {
            version: PROTOCOL_VERSION,
            role: Role::Control,
            peer: peer(4),
        },
    ] {
        let mut control = connect(&paths.socket, Role::Control);
        assert!(matches!(recv(&mut control), ServerMsg::Welcome { .. }));
        proto::write_msg(&mut control, &message).unwrap();
        assert!(
            closed(&mut control),
            "{message:?} from a control connection"
        );
    }

    let mut control = connect(&paths.socket, Role::Control);
    assert!(matches!(recv(&mut control), ServerMsg::Welcome { .. }));
    proto::write_msg(
        &mut control,
        &ClientMsg::CloseFlow(fixtures::flow_id("7f3c")),
    )
    .unwrap();
    assert_eq!(
        recv(&mut control),
        ServerMsg::NotOpen(fixtures::flow_id("7f3c"))
    );
    stop(&paths, handle);
}

#[test]
fn closes_a_connection_that_says_no_hello_in_time() {
    let dir = TempDir::new().unwrap();
    let (paths, handle) = start(dir.path());

    let mut silent = UnixStream::connect(&paths.socket).unwrap();
    silent.set_read_timeout(Some(PATIENCE)).unwrap();

    assert!(matches!(
        proto::read_msg::<_, ServerMsg>(&mut silent),
        Ok(Some(ServerMsg::Refused { .. }) | None)
    ));
    stop(&paths, handle);
}

#[test]
fn makes_no_pane_larger_than_the_largest_size() {
    let dir = TempDir::new().unwrap();
    let (paths, handle) = start(dir.path());
    let huge = Size {
        cols: 3000,
        rows: 2000,
    };

    let mut ui = connect(&paths.socket, Role::Attach { size: huge });
    proto::write_msg(&mut ui, &ClientMsg::Resize(huge)).unwrap();

    let mut frames = 0;
    recv_until(&mut ui, "no second full frame", |message| {
        if let ServerMsg::Frame(frame) = message
            && frame.full
        {
            assert!(frame.rows.len() <= 500, "{} rows", frame.rows.len());
            for (_, cells) in &frame.rows {
                assert!(cells.len() <= 1000, "{} columns", cells.len());
            }
            frames += 1;
        }
        frames == 2
    });
    stop(&paths, handle);
}

#[test]
fn cuts_the_folder_and_build_a_ui_claims() {
    let dir = TempDir::new().unwrap();
    let (paths, handle) = start(dir.path());
    let size = Size { cols: 20, rows: 4 };
    let mut first = connect(&paths.socket, Role::Attach { size });
    assert!(matches!(recv(&mut first), ServerMsg::Welcome { .. }));
    let told = thread::spawn(move || {
        let mut by = None;
        while let Ok(Some(message)) = proto::read_msg::<_, ServerMsg>(&mut first) {
            if let ServerMsg::Detached { by: peer } = message {
                by = Some(peer);
            }
        }
        by
    });

    let boasting = Peer {
        pid: 2,
        cwd: "/".repeat(1 << 20).into(),
        build: "b".repeat(1 << 20),
    };
    let mut second = connect_as(&paths.socket, Role::Attach { size }, boasting);
    assert!(matches!(recv(&mut second), ServerMsg::Welcome { .. }));

    let by = told.join().unwrap().expect("told who took over");
    assert_eq!(by.cwd.as_os_str().len(), 4096);
    assert_eq!(by.build.len(), 4096);
    drop(second);
    stop(&paths, handle);
}

#[test]
fn closes_a_connection_whose_hello_is_not_whole_by_the_deadline() {
    let dir = TempDir::new().unwrap();
    let (paths, handle) = start(dir.path());
    let slow = Peer {
        cwd: "/w".repeat(100).into(),
        ..peer(1)
    };
    let hello = proto::encode(&ClientMsg::Hello {
        version: PROTOCOL_VERSION,
        role: Role::Control,
        peer: slow,
    })
    .unwrap();

    let mut slow_hello = UnixStream::connect(&paths.socket).unwrap();
    slow_hello
        .set_read_timeout(Some(Duration::from_millis(50)))
        .unwrap();
    let started = Instant::now();
    let shut = hello[..hello.len() - 1].iter().any(|byte| {
        if slow_hello.write_all(&[*byte]).is_err() {
            return true;
        }
        let mut answer = [0u8; 1];
        !matches!(slow_hello.read(&mut answer), Err(error) if error.kind() == ErrorKind::WouldBlock)
    });

    assert!(shut, "the hello took {:?}", started.elapsed());
    stop(&paths, handle);
}

#[test]
fn a_ui_that_stops_reading_slows_nobody_and_is_dropped() {
    let dir = TempDir::new().unwrap();
    // A new screen four times a second fills the stuck UI's socket within seconds, yet leaves the
    // server idle enough to answer at once on a loaded machine.
    let scroll = "while :; do seq 1 50; sleep 0.25; done";
    let flood = vec!["sh".into(), "-c".into(), scroll.into()];
    // A server that waited on the stuck UI would answer only after its write gave up: this late.
    let stall = Duration::from_secs(10);
    let (paths, handle) = start_timed(
        dir.path(),
        BTreeMap::from([(
            "claude".to_string(),
            Agent {
                command: flood.clone(),
                prompt: None,
                adapter: None,
                resume: Some(flood),
            },
        )]),
        Timing {
            write: stall,
            linger: Duration::ZERO,
            ..quick()
        },
        || 0,
    );
    let size = Size {
        cols: 100,
        rows: 50,
    };
    let mut stuck = connect(&paths.socket, Role::Attach { size });

    // Muted once its writer waited `stall` on it (twice when a write got partway first), then
    // dropped at the server's next look, since it lingers no time.
    let deadline = Instant::now() + 2 * stall + PATIENCE;
    while proto::write_msg(&mut stuck, &ClientMsg::Input(Vec::new())).is_ok() {
        assert!(Instant::now() < deadline, "the stuck ui was never dropped");
        let mut control = connect(&paths.socket, Role::Control);
        let asked = Instant::now();
        assert!(matches!(recv(&mut control), ServerMsg::Welcome { .. }));
        proto::write_msg(
            &mut control,
            &ClientMsg::CloseFlow(fixtures::flow_id("7f3c")),
        )
        .unwrap();
        assert_eq!(
            recv(&mut control),
            ServerMsg::NotOpen(fixtures::flow_id("7f3c"))
        );
        assert!(
            asked.elapsed() < stall / 2,
            "answered after {:?}",
            asked.elapsed()
        );
        thread::sleep(Duration::from_millis(300));
    }
    stop(&paths, handle);
}

#[test]
fn a_pane_that_prints_without_pause_slows_nobody() {
    let dir = TempDir::new().unwrap();
    let flood = vec!["sh".into(), "-c".into(), "exec yes 0123456789abcdef".into()];
    let (paths, handle) = start_with(
        dir.path(),
        Agent {
            command: flood.clone(),
            prompt: None,
            adapter: None,
            resume: Some(flood),
        },
    );

    for _ in 0..5 {
        thread::sleep(Duration::from_millis(300));
        let mut control = connect(&paths.socket, Role::Control);
        assert!(matches!(recv(&mut control), ServerMsg::Welcome { .. }));
        proto::write_msg(
            &mut control,
            &ClientMsg::CloseFlow(fixtures::flow_id("7f3c")),
        )
        .unwrap();
        assert_eq!(
            recv(&mut control),
            ServerMsg::NotOpen(fixtures::flow_id("7f3c"))
        );
    }
    stop(&paths, handle);
}

#[test]
fn a_ui_that_hangs_up_right_after_stopserver_stops_the_server() {
    let dir = TempDir::new().unwrap();
    let flood = vec!["sh".into(), "-c".into(), "exec yes 0123456789abcdef".into()];
    let (paths, handle) = start_with(
        dir.path(),
        Agent {
            command: flood.clone(),
            prompt: None,
            adapter: None,
            resume: Some(flood),
        },
    );
    let size = Size { cols: 20, rows: 4 };
    let mut ui = connect(&paths.socket, Role::Attach { size });
    assert!(matches!(recv(&mut ui), ServerMsg::Welcome { .. }));

    // Frames it leaves unread fill its socket, the server's writer waits on it, and the hangup
    // fails that write at once: as a UI quits with the prefix, Q, y on a busy machine. The pane
    // changes every frame, so five looks without a byte more mean the socket is full.
    let (mut unread, mut steady) = (0, 0);
    wait_until("the server never filled the ui's socket", || {
        let now = rustix::io::ioctl_fionread(&ui).unwrap();
        steady = if now > 0 && now == unread {
            steady + 1
        } else {
            0
        };
        unread = now;
        steady == 5
    });
    proto::write_msg(&mut ui, &ClientMsg::StopServer).unwrap();
    drop(ui);
    joined(handle);
}

#[test]
fn refuses_a_length_of_4_gib_and_still_takes_a_ui() {
    let dir = TempDir::new().unwrap();
    let (paths, handle) = start(dir.path());

    let mut huge = UnixStream::connect(&paths.socket).unwrap();
    huge.set_read_timeout(Some(PATIENCE)).unwrap();
    huge.write_all(&u32::MAX.to_le_bytes()).unwrap();
    let _ = huge.write_all(&[0; 1024]);

    assert!(matches!(recv(&mut huge), ServerMsg::Refused { .. }));
    assert!(closed(&mut huge));
    let size = Size { cols: 20, rows: 4 };
    let mut ui = connect(&paths.socket, Role::Attach { size });
    assert!(matches!(recv(&mut ui), ServerMsg::Welcome { .. }));
    stop(&paths, handle);
}

#[test]
fn types_nothing_a_connection_sends_before_its_hello() {
    let dir = TempDir::new().unwrap();
    let (paths, handle) = start(dir.path());

    let mut early = UnixStream::connect(&paths.socket).unwrap();
    early.set_read_timeout(Some(PATIENCE)).unwrap();
    proto::write_msg(&mut early, &ClientMsg::Input(b"early\r".to_vec())).unwrap();
    assert!(closed(&mut early));

    let size = Size { cols: 30, rows: 6 };
    let mut ui = connect(&paths.socket, Role::Attach { size });
    proto::write_msg(&mut ui, &ClientMsg::Input(b"later\r".to_vec())).unwrap();
    let mut screen = BTreeMap::new();
    recv_until(&mut ui, "the ui never saw what it typed", |message| {
        if let ServerMsg::Frame(frame) = message {
            for row in 0..6 {
                if frame.full || frame.rows.iter().any(|(index, _)| *index == row) {
                    screen.insert(row, text(&frame, row));
                }
            }
        }
        screen.values().any(|line| line.contains("later"))
    });
    assert!(
        !screen.values().any(|line| line.contains("early")),
        "{screen:?}"
    );
    stop(&paths, handle);
}

#[test]
fn reopens_only_a_flow_on_the_board() {
    let dir = TempDir::new().unwrap();
    let (paths, handle) = start(dir.path());
    let size = Size { cols: 20, rows: 4 };
    let mut ui = connect(&paths.socket, Role::Attach { size });
    assert!(matches!(recv(&mut ui), ServerMsg::Welcome { .. }));

    let id = fixtures::flow_id("7f3c");
    proto::write_msg(&mut ui, &ClientMsg::Reopen(PaneKey::Flow(id))).unwrap();
    proto::write_msg(&mut ui, &ClientMsg::Reopen(PaneKey::Master)).unwrap();
    recv_until(&mut ui, "no panes after the reopen", |message| {
        let ServerMsg::Panes(panes) = message else {
            return false;
        };
        assert_eq!(panes.len(), 1, "{panes:?}");
        true
    });
    let mut control = connect(&paths.socket, Role::Control);
    assert!(matches!(recv(&mut control), ServerMsg::Welcome { .. }));
    proto::write_msg(&mut control, &ClientMsg::CloseFlow(id)).unwrap();
    assert_eq!(recv(&mut control), ServerMsg::NotOpen(id));
    stop(&paths, handle);
}

/// Whether `bytes` are a message that would end the test server's flows or the server itself.
fn ends_something(bytes: &[u8]) -> bool {
    matches!(
        postcard::from_bytes::<ClientMsg>(bytes),
        Ok(ClientMsg::StopServer | ClientMsg::EndFlows)
    )
}

/// Sends `bytes`, framed with their length when `framed`, then ends the stream; waits until the
/// server closed it.
fn send_noise(stream: &mut UnixStream, bytes: &[u8], framed: bool) {
    if framed {
        let len = u32::try_from(bytes.len()).unwrap();
        let _ = stream.write_all(&len.to_le_bytes());
    }
    let _ = stream.write_all(bytes);
    let _ = stream.shutdown(std::net::Shutdown::Write);
    while let Ok(Some(_)) = proto::read_msg::<_, ServerMsg>(stream) {}
}

#[test]
fn random_frames_before_and_after_a_hello_never_hurt_the_server() {
    let dir = TempDir::new().unwrap();
    let (paths, handle) = start(dir.path());
    let mut noise = fixtures::Noise::new(0x5aa10);
    let size = Size { cols: 20, rows: 4 };
    let seeds: Vec<Vec<u8>> = [
        ClientMsg::Hello {
            version: PROTOCOL_VERSION,
            role: Role::Attach { size },
            peer: peer(9),
        },
        ClientMsg::Focus(PaneKey::Flow(fixtures::flow_id("7f3c"))),
        ClientMsg::Input(b"noise".to_vec()),
        ClientMsg::Resize(size),
        ClientMsg::History(Some(3)),
        ClientMsg::Reopen(PaneKey::Flow(fixtures::flow_id("7f3c"))),
        ClientMsg::CloseFlow(fixtures::flow_id("7f3c")),
    ]
    .iter()
    .map(|message| postcard::to_stdvec(message).unwrap())
    .collect();

    for case in 0..300 {
        let bytes = match case % 3 {
            0 => noise.bytes(48),
            _ => noise.mutate(&seeds[case % seeds.len()]),
        };
        if ends_something(&bytes) {
            continue;
        }
        let framed = case % 5 != 0;
        if case % 2 == 0 {
            let mut stream = UnixStream::connect(&paths.socket).unwrap();
            stream.set_read_timeout(Some(PATIENCE)).unwrap();
            send_noise(&mut stream, &bytes, framed);
        } else {
            let mut ui = connect(&paths.socket, Role::Attach { size });
            assert!(
                matches!(recv(&mut ui), ServerMsg::Welcome { .. }),
                "case {case}"
            );
            send_noise(&mut ui, &bytes, framed);
        }
    }

    let mut control = connect(&paths.socket, Role::Control);
    assert!(matches!(recv(&mut control), ServerMsg::Welcome { .. }));
    proto::write_msg(
        &mut control,
        &ClientMsg::CloseFlow(fixtures::flow_id("7f3c")),
    )
    .unwrap();
    assert_eq!(
        recv(&mut control),
        ServerMsg::NotOpen(fixtures::flow_id("7f3c"))
    );
    stop(&paths, handle);
}

/// Set on the test binary a_signal_ends_the_process_once_no_server_listens runs its helper in.
const SIGNAL_HELPER: &str = "SAAIO_TEST_SIGNAL_HELPER";

/// What the helper prints once its server stopped.
const HELPER_STOPPED: &str = "the helper's server stopped";

#[test]
#[ignore = "a_signal_ends_the_process_once_no_server_listens runs it"]
#[expect(
    clippy::print_stdout,
    reason = "the test that runs it reads its stdout"
)]
fn starts_and_stops_a_server_then_waits() {
    if std::env::var_os(SIGNAL_HELPER).is_none() {
        return;
    }
    let dir = TempDir::new().unwrap();
    let (paths, handle) = start(dir.path());
    stop(&paths, handle);
    println!("{HELPER_STOPPED}");
    thread::sleep(PATIENCE);
}

#[test]
fn a_signal_ends_the_process_once_no_server_listens() {
    let mut helper = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "server::tests::starts_and_stops_a_server_then_waits",
            "--ignored",
            "--nocapture",
        ])
        .env(SIGNAL_HELPER, "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(helper.stdout.take().unwrap()).lines();

    let stopped = lines
        .by_ref()
        .map_while(Result::ok)
        .any(|line| line.contains(HELPER_STOPPED));
    assert!(stopped, "the helper never stopped its server");
    kill_process(Pid::from_child(&helper), Signal::TERM).unwrap();

    let status = helper.wait().unwrap();
    assert_eq!(status.signal(), Some(Signal::TERM.as_raw()), "{status}");
}

#[test]
fn takes_at_most_16_connections_at_once() {
    let dir = TempDir::new().unwrap();
    let patient = Timing {
        hello: PATIENCE,
        ..quick()
    };
    let (paths, handle) = start_timed(dir.path(), BTreeMap::new(), patient, || 0);
    // One that never says hello counts too. It comes first, so it is taken: what start_timed
    // dropped cannot fill 16.
    let silent = UnixStream::connect(&paths.socket).unwrap();
    // Those dropped connections count until the server reads their end, so a refused one is tried
    // again; with 15 welcomed beside the silent one, none of them is left.
    let mut open: Vec<UnixStream> = Vec::new();
    wait_until(
        "the server never took 15 connections beside the silent one",
        || {
            let mut stream = connect(&paths.socket, Role::Control);
            if !closed(&mut stream) {
                open.push(stream);
            }
            open.len() == 15
        },
    );

    let mut one_more = connect(&paths.socket, Role::Control);
    assert!(closed(&mut one_more), "the 17th connection");

    drop(open);
    drop(silent);
    wait_until("the server never took a connection again", || {
        let mut control = connect(&paths.socket, Role::Control);
        !closed(&mut control)
    });
    stop(&paths, handle);
}

#[test]
fn a_second_ui_takes_over_and_an_old_protocol_is_refused() {
    let dir = TempDir::new().unwrap();
    let (paths, handle) = start(dir.path());
    let size = Size { cols: 20, rows: 4 };

    let mut first = connect_as(&paths.socket, Role::Attach { size }, peer(1));
    assert!(matches!(recv(&mut first), ServerMsg::Welcome { .. }));
    let mut second = connect_as(&paths.socket, Role::Attach { size }, peer(2));
    assert!(matches!(recv(&mut second), ServerMsg::Welcome { .. }));

    let mut told = false;
    while let Ok(Some(message)) = proto::read_msg::<_, ServerMsg>(&mut first) {
        told |= message == ServerMsg::Detached { by: peer(2) };
    }
    assert!(told);

    let mut old = UnixStream::connect(&paths.socket).unwrap();
    old.set_read_timeout(Some(PATIENCE)).unwrap();
    proto::write_msg(
        &mut old,
        &ClientMsg::Hello {
            version: PROTOCOL_VERSION + 1,
            role: Role::Control,
            peer: peer(3),
        },
    )
    .unwrap();
    let ServerMsg::Refused { reason } = recv(&mut old) else {
        panic!("expected a refusal");
    };
    assert!(
        reason.contains(&format!(
            "saaio server {BUILD} from {FLOW_EXE} speaks protocol {PROTOCOL_VERSION}, this saaio speaks {}",
            PROTOCOL_VERSION + 1
        )),
        "{reason}"
    );

    let mut unreadable = UnixStream::connect(&paths.socket).unwrap();
    unreadable.set_read_timeout(Some(PATIENCE)).unwrap();
    let mut garbage = 3u32.to_le_bytes().to_vec();
    garbage.extend([0xff, 0xff, 0xff]);
    std::io::Write::write_all(&mut unreadable, &garbage).unwrap();
    let ServerMsg::Refused { reason } = recv(&mut unreadable) else {
        panic!("expected a refusal");
    };
    assert_eq!(
        reason,
        format!(
            "saaio server {BUILD} from {FLOW_EXE} speaks protocol {PROTOCOL_VERSION} and could not read this saaio's hello"
        )
    );

    proto::write_msg(&mut second, &ClientMsg::StopServer).unwrap();
    joined(handle);
}

#[test]
fn starts_a_claude_code_master_fresh_when_it_kept_no_conversation() {
    let dir = TempDir::new().unwrap();
    let home = dir.path().join("master");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(dir.path().join("claude/projects/-x")).unwrap();
    fs::write(
        dir.path().join("master.json"),
        format!(
            r#"{{"session": "5e55a000-0000-4000-8000-000000000000", "cwd": "{}"}}"#,
            home.display()
        ),
    )
    .unwrap();
    let (paths, handle) = start_with(dir.path(), fake_claude_code(dir.path()));

    wait_until("the master never started fresh", || {
        home.join("fresh").exists()
    });
    assert!(!home.join("resumed").exists());
    stop(&paths, handle);
}

#[test]
fn a_claude_code_master_fresh_for_want_of_a_transcript_resumes_when_refused() {
    let dir = TempDir::new().unwrap();
    let home = dir.path().join("master");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(dir.path().join("claude/projects/-x")).unwrap();
    fs::write(
        dir.path().join("master.json"),
        format!(
            r#"{{"session": "5e55a000-0000-4000-8000-000000000000", "cwd": "{}"}}"#,
            home.display()
        ),
    )
    .unwrap();
    let (paths, handle) = start_with(dir.path(), fake_claude_code_kept_elsewhere(dir.path()));

    wait_until("the master never resumed", || home.join("resumed").exists());
    stop(&paths, handle);
}

#[test]
fn starts_the_master_fresh_when_its_session_cannot_be_resumed() {
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("master.json"),
        r#"{"session": "5e55a000-0000-4000-8000-000000000000", "cwd": "/tmp"}"#,
    )
    .unwrap();
    let fresh = dir.path().join("fresh");
    let (paths, handle) = start_with(
        dir.path(),
        Agent {
            command: vec![
                "sh".into(),
                "-c".into(),
                format!("touch '{}'; exec cat", fresh.display()),
            ],
            prompt: None,
            adapter: None,
            resume: Some(vec![
                "sh".into(),
                "-c".into(),
                "echo No conversation found; exit 1".into(),
            ]),
        },
    );
    let mut ui = connect(
        &paths.socket,
        Role::Attach {
            size: Size { cols: 30, rows: 4 },
        },
    );
    wait_until("the master never started fresh", || fresh.exists());

    proto::write_msg(&mut ui, &ClientMsg::Input(b"again\r".to_vec())).unwrap();

    let deadline = Instant::now() + PATIENCE;
    let mut running = false;
    let mut echoed = false;
    while !(running && echoed) {
        assert!(
            Instant::now() < deadline,
            "running {running}, echoed {echoed}"
        );
        match recv(&mut ui) {
            ServerMsg::Panes(panes) => running = panes[0].status == PaneStatus::Running,
            ServerMsg::Frame(frame) => {
                echoed |= (0..4).any(|row| text(&frame, row).contains("again"));
                if !echoed {
                    proto::write_msg(&mut ui, &ClientMsg::Input(b"again\r".to_vec())).unwrap();
                }
            }
            _ => {}
        }
    }
    proto::write_msg(&mut ui, &ClientMsg::StopServer).unwrap();
    joined(handle);
}

#[test]
fn replaces_a_stale_socket_but_not_a_live_one() {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("server.sock");
    drop(UnixListener::bind(&socket).unwrap());
    // A process another test forks right now holds the listener until it execs.
    wait_until("a forked process kept the stale socket", || {
        UnixStream::connect(&socket).is_err()
    });

    let listener = bind(&socket).unwrap();

    let mode = fs::metadata(&socket).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    let error = bind(&socket).unwrap_err();
    assert!(error.to_string().contains("already runs"), "{error}");
    drop(listener);
}

fn stop(paths: &ServerPaths, handle: thread::JoinHandle<Result<()>>) {
    let size = Size { cols: 20, rows: 4 };
    let mut ui = connect(&paths.socket, Role::Attach { size });
    assert!(matches!(recv(&mut ui), ServerMsg::Welcome { .. }));
    proto::write_msg(&mut ui, &ClientMsg::StopServer).unwrap();
    joined(handle);
}

/// Waits for the server thread to end, at most PATIENCE, and fails if it failed or left a thread
/// of its own running.
fn joined(handle: thread::JoinHandle<Result<()>>) {
    wait_until("the server never stopped", || handle.is_finished());
    handle.join().unwrap().unwrap();
    assert_eq!(
        threads::still_running_after(PATIENCE),
        Vec::<String>::new(),
        "threads still running after the server stopped"
    );
}

#[test]
fn hands_each_pane_a_key_only_the_store_digest_proves() {
    let dir = TempDir::new().unwrap();
    let script = dir.path().join("master");
    let seen = dir.path().join("key");
    executable(
        &script,
        &format!(
            "#!/bin/sh\nprintf %s \"$SAAIO_PROOF\" > '{}'\nexec cat\n",
            seen.display()
        ),
    );
    let master = Agent {
        command: vec![script.display().to_string()],
        prompt: None,
        adapter: None,
        resume: Some(vec![script.display().to_string()]),
    };
    let (paths, handle) = start_with(dir.path(), master);

    wait_until("the master did not write its key", || {
        fs::read_to_string(&seen).is_ok_and(|key| !key.is_empty())
    });
    let key = fs::read_to_string(&seen).unwrap();
    let store = Store::at(dir.path().to_path_buf());
    assert!(identity::proves(&store, &Waiter::Master, Some(&key)));
    assert_ne!(store.key(&Waiter::Master).unwrap(), key, "only its digest");
    let mode = fs::metadata(dir.path().join("waits/master.key"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
    stop(&paths, handle);
}

#[test]
fn writes_the_default_files_on_its_first_start_and_keeps_a_config_of_your_own() {
    let fresh = TempDir::new().unwrap();
    let (paths, handle) = start(fresh.path());
    stop(&paths, handle);

    let read = |path: &Option<PathBuf>| fs::read_to_string(path.as_ref().unwrap()).unwrap();
    assert_eq!(
        fs::read_to_string(&paths.instructions).unwrap(),
        master::INSTRUCTIONS.text
    );
    assert_eq!(read(&paths.config), crate::config::EXAMPLE.text);
    assert_eq!(read(&paths.theme), crate::default_file::THEME_EXAMPLE.text);

    let edited = TempDir::new().unwrap();
    let mine = edited.path().join("config/config.toml");
    fs::create_dir_all(mine.parent().unwrap()).unwrap();
    fs::write(&mine, "[worker]\nagent = \"codex\"\n").unwrap();
    let (paths, handle) = start(edited.path());
    stop(&paths, handle);

    assert_eq!(read(&paths.config), "[worker]\nagent = \"codex\"\n");
    assert_eq!(read(&paths.theme), crate::default_file::THEME_EXAMPLE.text);
}

#[test]
fn says_why_it_stops() {
    let signal = |from| Stop::Signal {
        name: "SIGTERM",
        from,
    };
    assert_eq!(signal(Some(2810)).to_string(), "SIGTERM from pid 2810");
    assert_eq!(signal(None).to_string(), "SIGTERM");
    assert_eq!(Stop::Asked(None).to_string(), "StopServer");
    assert_eq!(
        Stop::Asked(Some(peer(4321))).to_string(),
        "StopServer from pid 4321 in /work (saaio test)"
    );
}

/// A Codex stand-in: ignores flow's wiring and keeps what is typed into it in `typed`.
fn fake_codex(dir: &Path) -> Agent {
    let script = dir.join("fake-codex");
    executable(&script, "#!/bin/sh\nexec cat > typed\n");
    Agent {
        command: vec![script.display().to_string()],
        prompt: None,
        adapter: Some(crate::adapter::Adapter::Codex),
        resume: Some(vec![script.display().to_string()]),
    }
}

/// What a session that had its first turn reported, so saaio server may type into it.
fn had_a_turn(store: &Store, id: FlowId) {
    let session = EventKind::Session {
        id: fixtures::session_id("01a1"),
        transcript: None,
    };
    store.append(id, &LogEvent::new(2, session)).unwrap();
}

fn tell(store: &Store, id: FlowId, text: &str) {
    let message = EventKind::Message { text: text.into() };
    store.append(id, &LogEvent::new(3, message)).unwrap();
}

fn typed(dir: &Path, name: &str) -> String {
    fs::read_to_string(dir.join(name).join("typed")).unwrap_or_default()
}

#[test]
fn types_the_masters_message_into_an_idle_codex_worker_once() {
    let dir = TempDir::new().unwrap();
    let store = Store::at(dir.path().to_path_buf());
    let csv = started_flow(&store, dir.path(), "csv", "codex");
    let busy = started_flow(&store, dir.path(), "busy", "codex");
    had_a_turn(&store, csv);
    had_a_turn(&store, busy);
    store.set_busy(&Waiter::Flow(csv), Busy::Turn).unwrap();
    let (paths, handle) = start_with_agents(
        dir.path(),
        BTreeMap::from([("codex".to_string(), fake_codex(dir.path()))]),
    );
    wait_until("the busy worker never started", || {
        dir.path().join("busy/typed").exists()
    });
    store.set_busy(&Waiter::Flow(busy), Busy::Turn).unwrap();

    tell(&store, csv, "Tabs.");
    tell(&store, busy, "Spaces.");
    wait_until_typed(dir.path(), "csv", "Tabs.");
    thread::sleep(WATCH_EVERY * 3);

    let text = typed(dir.path(), "csv");
    assert!(text.contains("message from the saaio master:"), "{text:?}");
    assert_eq!(text.matches("Tabs.").count(), 1, "once: {text:?}");
    assert_eq!(
        store.delivered(csv),
        1,
        "a busy mark from before its pane opened is stale"
    );
    assert_eq!(
        typed(dir.path(), "busy"),
        "",
        "a busy worker gets it at its Stop"
    );
    assert_eq!(store.delivered(busy), 0);

    let mut ui = connect(
        &paths.socket,
        Role::Attach {
            size: Size { cols: 30, rows: 4 },
        },
    );
    proto::write_msg(&mut ui, &ClientMsg::StopServer).unwrap();
    joined(handle);
}

#[test]
fn never_types_into_a_session_that_had_no_turn_or_a_claude_worker() {
    let dir = TempDir::new().unwrap();
    let store = Store::at(dir.path().to_path_buf());
    let fresh = started_flow(&store, dir.path(), "fresh", "codex");
    let claude = started_flow(&store, dir.path(), "claude", "claude-cat");
    had_a_turn(&store, claude);
    let cat = Agent {
        adapter: Some(crate::adapter::Adapter::ClaudeCode),
        ..fake_codex(dir.path())
    };
    let (paths, handle) = start_with_agents(
        dir.path(),
        BTreeMap::from([
            ("codex".to_string(), fake_codex(dir.path())),
            ("claude-cat".to_string(), cat),
        ]),
    );

    tell(&store, fresh, "Tabs.");
    tell(&store, claude, "Tabs.");
    thread::sleep(WATCH_EVERY * 4);

    assert_eq!(
        typed(dir.path(), "fresh"),
        "",
        "still starting, maybe at its hooks review"
    );
    assert_eq!(typed(dir.path(), "claude"), "", "saaio wait wakes it");
    let mut ui = connect(
        &paths.socket,
        Role::Attach {
            size: Size { cols: 30, rows: 4 },
        },
    );
    proto::write_msg(&mut ui, &ClientMsg::StopServer).unwrap();
    joined(handle);
}

/// A Claude Code stand-in that keeps each line typed into it in `typed` and, as its prompt hook
/// would, marks flow `id`'s turn as begun.
fn fake_claude(dir: &Path, id: FlowId) -> Agent {
    let script = dir.join("fake-claude");
    let busy = dir.join(format!("waits/{id}.busy"));
    let body = format!(
        "#!/bin/sh\nwhile IFS= read -r line; do printf '%s\\n' \"$line\" >> typed; printf turn > '{}'; done\n",
        busy.display()
    );
    executable(&script, &body);
    Agent {
        command: vec![script.display().to_string()],
        prompt: None,
        adapter: Some(crate::adapter::Adapter::ClaudeCode),
        resume: Some(vec![script.display().to_string()]),
    }
}

fn queue(store: &Store, id: FlowId, line: &str) {
    let typed = EventKind::Typed { text: line.into() };
    store.append(id, &LogEvent::new(3, typed)).unwrap();
}

fn wait_until_typed(dir: &Path, name: &str, want: &str) {
    wait_until(&format!("{want} never typed into {name}"), || {
        typed(dir, name).contains(want)
    });
}

#[test]
fn types_queued_lines_after_pr_once_the_turn_before_it_ended() {
    let dir = TempDir::new().unwrap();
    let store = Store::at(dir.path().to_path_buf());
    let id = started_flow(&store, dir.path(), "csv", "claude-cat");
    let answer = EventKind::Answer {
        text: "Plan done.".into(),
    };
    store.append(id, &LogEvent::new(2, answer)).unwrap();
    store
        .append(
            id,
            &LogEvent::new(
                2,
                EventKind::MergeRequest {
                    url: "https://github.com/a/b/pull/7".into(),
                },
            ),
        )
        .unwrap();
    queue(&store, id, "/compact");
    queue(&store, id, "continue shipping");
    let (paths, handle) = start_with_agents(
        dir.path(),
        BTreeMap::from([("claude-cat".to_string(), fake_claude(dir.path(), id))]),
    );
    let waiter = Waiter::Flow(id);

    wait_until_typed(dir.path(), "csv", "/compact");
    wait_until("its turn never began", || store.busy(&waiter) == Busy::Turn);
    thread::sleep(WATCH_EVERY * 3);
    assert_eq!(
        typed(dir.path(), "csv"),
        "\x1b[200~/compact\x1b[201~\n",
        "never mid-turn"
    );
    assert_eq!(store.typed(id), 1);

    store.set_busy(&waiter, Busy::Idle).unwrap();
    wait_until_typed(dir.path(), "csv", "continue shipping");
    assert_eq!(
        typed(dir.path(), "csv"),
        "\x1b[200~/compact\x1b[201~\n\x1b[200~continue shipping\x1b[201~\n"
    );
    assert_eq!(store.typed(id), 2);
    stop(&paths, handle);
}

#[test]
fn a_typed_line_that_begins_no_turn_lets_the_next_one_follow() {
    let dir = TempDir::new().unwrap();
    let store = Store::at(dir.path().to_path_buf());
    let id = started_flow(&store, dir.path(), "csv", "codex");
    let fresh = started_flow(&store, dir.path(), "fresh", "codex");
    had_a_turn(&store, id);
    let answer = EventKind::Answer {
        text: "Plan done.".into(),
    };
    store.append(id, &LogEvent::new(2, answer)).unwrap();
    queue(&store, id, "/cost");
    queue(&store, id, "go on");
    queue(&store, fresh, "/compact");
    let (paths, handle) = start_timed(
        dir.path(),
        BTreeMap::from([("codex".to_string(), fake_codex(dir.path()))]),
        Timing {
            unstarted: Duration::from_millis(300),
            ..quick()
        },
        || 0,
    );

    wait_until_typed(dir.path(), "csv", "go on");
    // Not its busy mark: "go on" begins no turn either, and is let go itself after `unstarted`.
    assert_eq!(store.typed(id), 2);
    assert_eq!(
        typed(dir.path(), "fresh"),
        "",
        "a session that never ended a turn may still be starting up"
    );
    stop(&paths, handle);
}

/// A Claude Code stand-in that keeps every byte sent to it in `typed`, a key such as Esc included.
fn fake_claude_keys(dir: &Path) -> Agent {
    let script = dir.join("fake-claude-keys");
    executable(&script, "#!/bin/sh\nstty raw -echo\nexec cat > typed\n");
    Agent {
        command: vec![script.display().to_string()],
        prompt: None,
        adapter: Some(crate::adapter::Adapter::ClaudeCode),
        resume: Some(vec![script.display().to_string()]),
    }
}

fn ask(store: &Store, id: FlowId, questions: Vec<crate::event::Question>) {
    let waiting = EventKind::Waiting {
        question: "Which color?".into(),
        questions,
        permission: false,
    };
    store.append(id, &LogEvent::new(2, waiting)).unwrap();
}

#[test]
fn presses_esc_once_into_each_dialog_the_master_answered() {
    let dir = TempDir::new().unwrap();
    let store = Store::at(dir.path().to_path_buf());
    let color = || {
        vec![crate::event::Question::of(
            "Which color?",
            &["Red", "Blue"],
            false,
        )]
    };
    let asks = started_flow(&store, dir.path(), "asks", "claude-keys");
    let unanswered = started_flow(&store, dir.path(), "unanswered", "claude-keys");
    let worded = started_flow(&store, dir.path(), "worded", "claude-keys");
    let pr = "https://github.com/a/b/pull/42";
    let opened = EventKind::MergeRequest { url: pr.into() };
    store.append(asks, &LogEvent::new(1, opened)).unwrap();
    ask(&store, asks, color());
    ask(&store, unanswered, color());
    ask(&store, worded, Vec::new());
    tell(&store, asks, "The user says: Red");
    tell(&store, worded, "The user says: Red");
    let (paths, handle) = start_with_agents(
        dir.path(),
        BTreeMap::from([("claude-keys".to_string(), fake_claude_keys(dir.path()))]),
    );
    let mut ui = connect(
        &paths.socket,
        Role::Attach {
            size: Size { cols: 30, rows: 4 },
        },
    );

    wait_until("no Esc into the answered dialog", || {
        typed(dir.path(), "asks").contains('\x1b')
    });
    let closed = EventKind::MergeRequestClosed { url: pr.into() };
    store.append(asks, &LogEvent::new(4, closed)).unwrap();
    thread::sleep(WATCH_EVERY * 3);
    assert_eq!(
        typed(dir.path(), "asks"),
        "\x1b",
        "once, though the dialog still shows open and the flow changed"
    );
    let log = dir.path().join(format!("flows/{asks}.jsonl"));
    fs::set_permissions(&log, fs::Permissions::from_mode(0o000)).unwrap();
    thread::sleep(WATCH_EVERY * 3);
    fs::set_permissions(&log, fs::Permissions::from_mode(0o644)).unwrap();
    thread::sleep(WATCH_EVERY * 3);
    assert_eq!(
        typed(dir.path(), "asks"),
        "\x1b",
        "once, though its log could not be read for a while"
    );

    let idle = EventKind::Idle {
        note: "declined".into(),
    };
    store.append(asks, &LogEvent::new(5, idle)).unwrap();
    recv_until(&mut ui, "the flow never showed idle", |message| {
        matches!(message, ServerMsg::Board(board)
            if board.flows.iter().any(|flow| flow.id == asks && flow.state == State::Idle))
    });
    let again = EventKind::Waiting {
        question: "Which color?".into(),
        questions: color(),
        permission: false,
    };
    store.append(asks, &LogEvent::new(6, again)).unwrap();
    tell(&store, asks, "The user says: Blue");
    wait_until("no Esc into the next dialog", || {
        typed(dir.path(), "asks") == "\x1b\x1b"
    });
    assert_eq!(typed(dir.path(), "unanswered"), "", "no message yet");
    assert_eq!(typed(dir.path(), "worded"), "", "no dialog");
    stop(&paths, handle);
}

#[test]
fn opens_the_next_worker_with_the_config_saved_while_it_runs() {
    let dir = TempDir::new().unwrap();
    let store = Store::at(dir.path().to_path_buf());
    let (paths, handle) = start(dir.path());
    let config = paths.config.clone().unwrap();
    let saves_its_prompt = "[agents.claude]\ncommand = [\"sh\", \"-c\", \"echo \\\"$0\\\" > typed; exec cat\", \"{prompt}\"]\nprompt = \"/mine {request}\"\n";
    fs::write(&config, saves_its_prompt).unwrap();
    started_flow(&store, dir.path(), "csv", "claude");
    wait_until("the worker never saved its prompt", || {
        !typed(dir.path(), "csv").is_empty()
    });
    assert_eq!(typed(dir.path(), "csv"), "/mine x\n");

    fs::write(&config, "[agents.claude]\ncommand = [\n").unwrap();
    started_flow(&store, dir.path(), "odd", "claude");
    wait_until("a broken file dropped the last config", || {
        !typed(dir.path(), "odd").is_empty()
    });
    assert_eq!(typed(dir.path(), "odd"), "/mine x\n");

    stop(&paths, handle);
}

#[test]
fn a_running_worker_keeps_the_adapter_it_started_with() {
    let dir = TempDir::new().unwrap();
    let store = Store::at(dir.path().to_path_buf());
    let csv = started_flow(&store, dir.path(), "csv", "codex");
    had_a_turn(&store, csv);
    let codex = fake_codex(dir.path());
    let (paths, handle) = start_with_agents(
        dir.path(),
        BTreeMap::from([("codex".to_string(), codex.clone())]),
    );
    wait_until("the worker never started", || {
        dir.path().join("csv/typed").exists()
    });
    let without_adapter = format!("[agents.codex]\ncommand = [\"{}\"]\n", codex.command[0]);
    fs::write(paths.config.as_ref().unwrap(), without_adapter).unwrap();
    // The server takes config.toml again right before it opens panes, so this one proves it did.
    started_flow(&store, dir.path(), "next", "codex");
    wait_until("the edited config never took", || {
        dir.path().join("next/typed").exists()
    });

    tell(&store, csv, "Tabs.");
    wait_until("an edited agent took the running worker's adapter", || {
        typed(dir.path(), "csv").contains("Tabs.")
    });

    stop(&paths, handle);
}

#[test]
fn the_start_line_names_the_build_and_the_system() {
    let system = System {
        os: Some("Darwin 25.6.0 arm64".to_string()),
        tools: vec![("glab", crate::system::Probe::Missing)],
    };
    assert_eq!(
        started(&system),
        format!(
            "started: saaio {BUILD}, protocol {PROTOCOL_VERSION}, Darwin 25.6.0 arm64, glab missing"
        )
    );
}

#[test]
fn passes_on_what_the_pane_in_view_copies_and_nothing_else() {
    let dir = TempDir::new().unwrap();
    let store = Store::at(dir.path().to_path_buf());
    let script = |name: &str, body: &str| {
        let path = dir.path().join(name);
        executable(&path, &format!("#!/bin/sh\n{body}\n"));
        let command = vec![path.display().to_string()];
        Agent {
            command: command.clone(),
            prompt: None,
            adapter: None,
            resume: Some(command),
        }
    };
    let printed = dir.path().join("printed");
    // The worker copies again and again, so a copy wrongly passed on reaches the UI before the
    // master's, whenever the server reads it.
    let worker = script(
        "worker",
        &format!(
            "printf '\\033]52;c;Ynll\\007'; touch '{}'\nwhile :; do printf '\\033]52;c;Ynll\\007'; sleep 0.05; done",
            printed.display()
        ),
    );
    let master = script("master", "read line; printf '\\033]52;c;aGk=\\007'; cat");
    started_flow(&store, dir.path(), "csv", "worker");
    let (paths, handle) = start_with_agents(
        dir.path(),
        BTreeMap::from([
            ("claude".to_string(), master),
            ("worker".to_string(), worker),
        ]),
    );
    let mut ui = connect(
        &paths.socket,
        Role::Attach {
            size: Size { cols: 30, rows: 4 },
        },
    );
    wait_until("the worker never copied", || printed.exists());

    proto::write_msg(&mut ui, &ClientMsg::Input(b"go\r".to_vec())).unwrap();

    let deadline = Instant::now() + PATIENCE;
    let copied = loop {
        assert!(Instant::now() < deadline, "nothing was passed on");
        if let ServerMsg::Clipboard(text) = recv(&mut ui) {
            break text;
        }
    };
    assert_eq!(copied, "hi", "the worker is not in view");
    proto::write_msg(&mut ui, &ClientMsg::StopServer).unwrap();
    joined(handle);
}

fn now() -> u64 {
    crate::event::unix_ms(std::time::SystemTime::now())
}

/// A flow idle for ten minutes in a worktree of `repo`.
/// The trust the test server at `dir` keeps.
fn trust_in(dir: &Path) -> Trust {
    Trust::at(&Registry::at(dir.join("state")))
}

fn idle_flow(store: &Store, repo: &Path, name: &str) -> FlowId {
    let id = store
        .create(&LogEvent::new(
            now() - 20 * 60_000,
            EventKind::Started {
                name: name.into(),
                request: "x".into(),
                mode: crate::event::Mode::Auto,
                phases: None,
                kind: None,
                workflow: None,
                prompt: None,
                merges: true,
            },
        ))
        .unwrap();
    fs::create_dir_all(repo).unwrap();
    if !repo.join(".git").exists() {
        crate::workspace::fixtures::init(repo);
    }
    let space = workspace_for(repo, name, Some(format!("flow/{name}")), 4, "claude");
    crate::workspace::create_worktree(repo, &space, None).unwrap();
    let workspace = EventKind::Workspace {
        path: space.path,
        branch: Some(format!("flow/{name}")),
        slot: Some(4),
        window: None,
        agent: "claude".into(),
        base: None,
    };
    store
        .append(id, &LogEvent::new(now() - 20 * 60_000, workspace))
        .unwrap();
    let idle = EventKind::Idle {
        note: "Plan ready.".into(),
    };
    store
        .append(id, &LogEvent::new(now() - 10 * 60_000, idle))
        .unwrap();
    id
}

fn services(store: &Store, id: FlowId) -> Vec<crate::event::ServiceStatus> {
    store
        .events(id)
        .unwrap()
        .into_iter()
        .filter_map(|event| match event.kind {
            EventKind::Services { status, .. } => Some(status),
            _ => None,
        })
        .collect()
}

fn wait_for_services(store: &Store, id: FlowId, last: crate::event::ServiceStatus) {
    wait_until(&format!("never {last:?}"), || {
        services(store, id).last() == Some(&last)
    });
}

#[test]
fn pauses_an_idle_flows_services_and_resumes_them_when_it_works() {
    use crate::event::ServiceStatus::{Paused, Pausing, Resuming, Running};
    let dir = TempDir::new().unwrap();
    let store = Store::at(dir.path().to_path_buf());
    let repo = dir.path().join("shop");
    let untrusted = dir.path().join("cloned");
    let ran = dir.path().join("ran.txt");
    for (repo, name) in [&repo, &untrusted]
        .into_iter()
        .flat_map(|repo| [(repo, "pause"), (repo, "resume")])
    {
        let script = repo.join(".saaio").join(name);
        fs::create_dir_all(script.parent().unwrap()).unwrap();
        let body = format!(
            "#!/bin/sh\necho \"{name} $SAAIO_SLOT $(basename \"$PWD\")\" >> '{}'\n",
            ran.display()
        );
        executable(&script, &body);
    }
    trust_in(dir.path()).grant(&repo).unwrap();
    let id = idle_flow(&store, &repo, "csv");
    let bare = idle_flow(&store, &dir.path().join("plain-repo"), "pdf");
    let stranger = idle_flow(&store, &untrusted, "zip");
    let (paths, handle) = start_at(
        dir.path(),
        BTreeMap::from([(
            "claude".to_string(),
            Agent {
                command: vec!["cat".into()],
                prompt: None,
                adapter: None,
                resume: Some(vec!["cat".into()]),
            },
        )]),
        now,
    );

    wait_for_services(&store, id, Paused);
    assert_eq!(fs::read_to_string(&ran).unwrap(), "pause 4 csv\n");
    store
        .append(id, &LogEvent::new(now(), EventKind::Working))
        .unwrap();
    wait_for_services(&store, id, Running);

    assert_eq!(services(&store, id), [Pausing, Paused, Resuming, Running]);
    assert_eq!(
        fs::read_to_string(&ran).unwrap(),
        "pause 4 csv\nresume 4 csv\n"
    );
    assert!(services(&store, bare).is_empty(), "a repo without scripts");
    assert!(services(&store, stranger).is_empty(), "a repo not trusted");
    stop(&paths, handle);
}

#[test]
fn a_resume_that_cannot_run_fails_so_tool_calls_stop_waiting() {
    use crate::event::ServiceStatus::{Paused, ResumeFailed};
    let dir = TempDir::new().unwrap();
    let store = Store::at(dir.path().to_path_buf());
    let repo = dir.path().join("shop");
    for name in ["pause", "resume"] {
        let script = repo.join(".saaio").join(name);
        fs::create_dir_all(script.parent().unwrap()).unwrap();
        executable(&script, "#!/bin/sh\nexit 0\n");
    }
    let trust = trust_in(dir.path());
    trust.grant(&repo).unwrap();
    let id = idle_flow(&store, &repo, "csv");
    let (paths, handle) = start_at(
        dir.path(),
        BTreeMap::from([(
            "claude".to_string(),
            Agent {
                command: vec!["cat".into()],
                prompt: None,
                adapter: None,
                resume: Some(vec!["cat".into()]),
            },
        )]),
        now,
    );
    wait_for_services(&store, id, Paused);

    trust.revoke(&repo).unwrap();
    store
        .append(id, &LogEvent::new(now(), EventKind::Working))
        .unwrap();

    wait_for_services(&store, id, ResumeFailed);
    let reason = store
        .events(id)
        .unwrap()
        .into_iter()
        .rev()
        .find_map(|event| match event.kind {
            EventKind::Services { reason, .. } => reason,
            _ => None,
        });
    assert_eq!(
        reason.as_deref(),
        Some("the repository is not trusted, so .saaio/resume did not run")
    );
    stop(&paths, handle);
}

#[test]
fn a_pane_that_prints_for_every_line_typed_never_stalls_the_server() {
    let dir = TempDir::new().unwrap();
    let lines = dir.path().join("lines");
    let script = format!(
        "stty raw -echo; while IFS= read -r line; do printf '%200s' x; echo >> {}; done",
        lines.display()
    );
    let chatty = vec!["sh".into(), "-c".into(), script];
    let (paths, handle) = start_with(
        dir.path(),
        Agent {
            command: chatty.clone(),
            prompt: None,
            adapter: None,
            resume: Some(chatty),
        },
    );
    let size = Size { cols: 80, rows: 24 };
    let mut ui = connect(&paths.socket, Role::Attach { size });
    assert!(matches!(recv(&mut ui), ServerMsg::Welcome { .. }));
    let mut typist = ui.try_clone().unwrap();
    let reader =
        thread::spawn(move || while let Ok(Some(_)) = proto::read_msg::<_, ServerMsg>(&mut ui) {});

    proto::write_msg(&mut typist, &ClientMsg::Input(b"y\n".repeat(32 << 10))).unwrap();
    wait_until("the pane read no line", || {
        fs::metadata(&lines).is_ok_and(|meta| meta.len() > 0)
    });

    let mut control = connect(&paths.socket, Role::Control);
    assert!(matches!(recv(&mut control), ServerMsg::Welcome { .. }));
    proto::write_msg(
        &mut control,
        &ClientMsg::CloseFlow(fixtures::flow_id("7f3c")),
    )
    .unwrap();
    assert_eq!(
        recv(&mut control),
        ServerMsg::NotOpen(fixtures::flow_id("7f3c"))
    );
    stop(&paths, handle);
    reader.join().unwrap();
}

/// Closes a Claude Code worker right after the server opened it, within `Timing::resume_grace`: with a
/// transcript it resumed, without one it started fresh in place of a resume.
fn close_within_the_grace(transcript: bool) {
    let dir = TempDir::new().unwrap();
    let store = Store::at(dir.path().to_path_buf());
    let id = hosted_flow(&store, dir.path(), "closed", "fake-claude");
    let project = dir.path().join("claude/projects/-x");
    fs::create_dir_all(&project).unwrap();
    if transcript {
        fs::write(project.join(format!("{id}.jsonl")), "").unwrap();
    }
    let claude = fake_claude_code(dir.path());
    let (paths, handle) = start_with_agents(
        dir.path(),
        BTreeMap::from([("fake-claude".to_string(), claude)]),
    );
    let mut ui = connect(
        &paths.socket,
        Role::Attach {
            size: Size { cols: 30, rows: 4 },
        },
    );
    let mut panes = Vec::new();
    wait_for(&mut ui, &mut panes, id, Some(&PaneStatus::Running));
    let folder = dir.path().join("closed");
    let first = if transcript { "resumed" } else { "fresh" };
    wait_until("the worker never started", || folder.join(first).exists());
    fs::remove_file(folder.join(first)).unwrap();

    let closed = crate::client::close_flow(&paths.socket, id, PATIENCE);

    assert_eq!(closed.unwrap(), crate::client::Closing::Closed);
    wait_for(&mut ui, &mut panes, id, None);
    thread::sleep(WATCH_EVERY * 2);
    assert!(!folder.join("fresh").exists(), "reopened fresh");
    assert!(!folder.join("resumed").exists(), "reopened as a resume");
    proto::write_msg(&mut ui, &ClientMsg::StopServer).unwrap();
    joined(handle);
}

#[test]
fn a_resumed_worker_closed_at_once_stays_closed() {
    close_within_the_grace(true);
}

#[test]
fn a_worker_fresh_in_place_of_a_resume_closed_at_once_stays_closed() {
    close_within_the_grace(false);
}

/// A fake Claude Code that fails at once both fresh and resumed, adding a line to `runs` in its
/// folder for each start: `resume` or `fresh`.
fn fake_claude_code_failing(dir: &Path) -> Agent {
    let script = dir.join("fake-claude-failing");
    executable(
        &script,
        "#!/bin/sh\ncase \" $* \" in *\" --resume \"*) echo resume >> runs ;; *) echo fresh >> runs ;; esac\nexit 1\n",
    );
    let script = script.display().to_string();
    Agent {
        command: vec![script.clone(), "--session-id".into(), "{id}".into()],
        prompt: Some(String::new()),
        adapter: Some(Adapter::ClaudeCode),
        resume: Some(vec![script, "--resume".into(), "{id}".into()]),
    }
}

fn runs(folder: &Path) -> Vec<String> {
    fs::read_to_string(folder.join("runs"))
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

#[test]
fn a_claude_code_worker_refused_fresh_and_resumed_is_blocked() {
    let dir = TempDir::new().unwrap();
    let store = Store::at(dir.path().to_path_buf());
    let id = hosted_flow(&store, dir.path(), "refused", "fake-claude");
    fs::create_dir_all(dir.path().join("claude/projects/-x")).unwrap();
    let claude = fake_claude_code_failing(dir.path());
    // Both starts fail at once, long before saaio calls a start that began no turn stalled.
    let timing = Timing {
        first_turn_grace: PATIENCE,
        ..quick()
    };
    let agents = BTreeMap::from([("fake-claude".to_string(), claude)]);
    let (paths, handle) = start_timed(dir.path(), agents, timing, || 0);

    let blocked = || {
        store
            .events(id)
            .unwrap()
            .iter()
            .filter(|event| matches!(event.kind, EventKind::Blocked { .. }))
            .count()
    };
    wait_until("the worker was never blocked", || blocked() > 0);
    thread::sleep(WATCH_EVERY * 2);
    let folder = dir.path().join("refused");
    let runs = runs(&folder);
    assert_eq!(runs, ["fresh", "resume"]);
    assert_eq!(blocked(), 1);
    stop(&paths, handle);
}

#[test]
fn a_claude_code_master_refused_fresh_and_resumed_stops_there() {
    let dir = TempDir::new().unwrap();
    let home = dir.path().join("master");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(dir.path().join("claude/projects/-x")).unwrap();
    fs::write(
        dir.path().join("master.json"),
        format!(
            r#"{{"session": "5e55a000-0000-4000-8000-000000000000", "cwd": "{}"}}"#,
            home.display()
        ),
    )
    .unwrap();
    let (paths, handle) = start_with(dir.path(), fake_claude_code_failing(dir.path()));

    wait_until("the master never resumed", || runs(&home).len() >= 2);
    thread::sleep(WATCH_EVERY * 2);
    let runs = runs(&home);
    assert_eq!(runs, ["fresh", "resume"]);
    stop(&paths, handle);
}

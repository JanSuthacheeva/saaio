//! The status reports panes send (OSC 7501): a Codex turn that failed, a Claude Code one left to
//! its hook, a dialog before a worker's first turn

use super::*;
use crate::program_status::Need;

/// A path under the crate's fixtures.
fn fixture(path: &str) -> String {
    format!("{}/src/{path}", env!("CARGO_MANIFEST_DIR"))
}

/// A Codex stand-in: marks itself started, waits for `go` in its folder, then replays what Codex
/// 0.172 wrote for `recording` and keeps reading.
fn recorded_codex(dir: &Path, name: &str, recording: &str) -> Agent {
    let script = dir.join(format!("{name}-codex"));
    let raw = fixture(&format!("program_status/fixtures/{recording}.raw"));
    let body = format!(
        "#!/bin/sh\ntouch started\nwhile [ ! -e go ]; do sleep 0.02; done\ncat '{raw}'\nexec cat > /dev/null\n"
    );
    executable(&script, &body);
    Agent {
        command: vec![script.display().to_string()],
        prompt: None,
        adapter: Some(Adapter::Codex),
        resume: Some(vec![script.display().to_string()]),
    }
}

fn blockers(store: &Store, id: FlowId) -> Vec<String> {
    store
        .events(id)
        .unwrap()
        .into_iter()
        .filter_map(|event| match event.kind {
            EventKind::Blocked { reason } => Some(reason),
            _ => None,
        })
        .collect()
}

#[test]
fn a_codex_turn_that_failed_blocks_with_its_error_and_ends_the_turn() {
    let dir = TempDir::new().unwrap();
    let store = Store::at(dir.path().to_path_buf());
    let id = started_flow(&store, dir.path(), "csv", "codex-failing");
    let session = EventKind::Session {
        id: fixtures::session_id("a_codex_turn_that_failed"),
        transcript: Some(fixture("adapter/fixtures/codex/rollout_turn_failed.jsonl")),
    };
    store.append(id, &LogEvent::new(2, session)).unwrap();
    store
        .append(id, &LogEvent::new(3, EventKind::Working))
        .unwrap();
    let codex = recorded_codex(dir.path(), "csv", "codex-0.172-turn-failed");
    let agents = BTreeMap::from([("codex-failing".to_string(), codex)]);
    let (paths, handle) = start_with_agents(dir.path(), agents);
    let waiter = Waiter::Flow(id);
    wait_until("the worker never started", || {
        dir.path().join("csv/started").exists()
    });
    store.set_busy(&waiter, Busy::Turn).unwrap();

    fs::write(dir.path().join("csv/go"), "").unwrap();

    wait_until("the turn never failed", || !blockers(&store, id).is_empty());
    thread::sleep(WATCH_EVERY * 2);
    assert_eq!(
        blockers(&store, id),
        [
            "turn failed: The 'saaio-no-such-model' model is not supported when using Codex with a ChatGPT account."
        ]
    );
    assert_eq!(store.busy(&waiter), Busy::Idle);
    stop(&paths, handle);
}

#[test]
fn an_error_after_the_hooks_ended_the_turn_blocks_nothing() {
    let dir = TempDir::new().unwrap();
    let store = Store::at(dir.path().to_path_buf());
    let id = started_flow(&store, dir.path(), "csv", "codex-failing");
    store
        .append(id, &LogEvent::new(3, EventKind::Working))
        .unwrap();
    let codex = recorded_codex(dir.path(), "csv", "codex-0.172-turn-failed");
    let agents = BTreeMap::from([("codex-failing".to_string(), codex)]);
    let (paths, handle) = start_with_agents(dir.path(), agents);
    wait_until("the worker never started", || {
        dir.path().join("csv/started").exists()
    });

    fs::write(dir.path().join("csv/go"), "").unwrap();
    thread::sleep(WATCH_EVERY * 3);

    assert_eq!(blockers(&store, id), Vec::<String>::new());
    stop(&paths, handle);
}

fn waits_on(store: &Store, id: FlowId, asked: &str) -> usize {
    store
        .events(id)
        .unwrap()
        .iter()
        .filter(
            |event| matches!(&event.kind, EventKind::Waiting { question, .. } if question == asked),
        )
        .count()
}

#[test]
fn a_sign_in_before_a_codex_workers_first_turn_waits_at_once_and_never_stalls() {
    let dir = TempDir::new().unwrap();
    let store = Store::at(dir.path().to_path_buf());
    let id = started_flow(&store, dir.path(), "csv", "codex-sign-in");
    let script = dir.path().join("sign-in-codex");
    warm_executable(
        &script,
        "#!/bin/sh\nprintf '\\033]7501;state=blocked:app=codex:kind=auth\\033\\\\'\nexec cat > /dev/null\n",
    );
    let codex = Agent {
        command: vec![script.display().to_string()],
        prompt: None,
        adapter: Some(Adapter::Codex),
        resume: None,
    };
    let grace = Duration::from_secs(2);
    let timing = Timing {
        first_turn_grace: grace,
        ..quick()
    };
    let agents = BTreeMap::from([("codex-sign-in".to_string(), codex)]);
    let (paths, handle) = start_timed(dir.path(), agents, timing, || 0);
    let sign_in = super::super::startup::dialog_question(None, Some(Need::Auth), None);

    wait_until("the sign-in never waited", || {
        waits_on(&store, id, &sign_in) > 0
    });
    thread::sleep(grace + WATCH_EVERY * 2);

    assert_eq!(waits_on(&store, id, &sign_in), 1);
    assert_eq!(super::stall_questions(&store, id), Vec::<String>::new());
    stop(&paths, handle);
}

#[test]
fn a_startup_dialogs_own_record_before_a_codex_workers_first_turn_waits_at_once_naming_it() {
    let dir = TempDir::new().unwrap();
    let store = Store::at(dir.path().to_path_buf());
    let id = started_flow(&store, dir.path(), "hooks", "codex-hooks");
    let script = dir.path().join("hooks-codex");
    let raw = fixture("program_status/fixtures/codex-0.174-startup.raw");
    warm_executable(
        &script,
        &format!("#!/bin/sh\ncat '{raw}'\nexec cat > /dev/null\n"),
    );
    let codex = Agent {
        command: vec![script.display().to_string()],
        prompt: None,
        adapter: Some(Adapter::Codex),
        resume: None,
    };
    let grace = Duration::from_secs(2);
    let timing = Timing {
        first_turn_grace: grace,
        ..quick()
    };
    let agents = BTreeMap::from([("codex-hooks".to_string(), codex)]);
    let (paths, handle) = start_timed(dir.path(), agents, timing, || 0);
    let asked = "the hooks review holds this worker: answer it in its pane";

    wait_until("the hooks review never waited", || {
        waits_on(&store, id, asked) > 0
    });
    thread::sleep(grace + WATCH_EVERY * 2);

    assert_eq!(waits_on(&store, id, asked), 1);
    assert_eq!(super::stall_questions(&store, id), Vec::<String>::new());
    stop(&paths, handle);
}

#[test]
fn a_startup_dialog_of_a_resumed_worker_keeps_the_question_it_waits_on() {
    let dir = TempDir::new().unwrap();
    let store = Store::at(dir.path().to_path_buf());
    let id = started_flow(&store, dir.path(), "asks", "codex-update");
    let asked = "Which approach: A or B?";
    store
        .append(id, &LogEvent::new(2, EventKind::waiting(asked)))
        .unwrap();
    let script = dir.path().join("update-codex");
    let shown = dir.path().join("shown");
    warm_executable(
        &script,
        &format!(
            "#!/bin/sh\nprintf '\\033]7501;state=blocked:app=codex:kind=permission:id=startup/update\\033\\\\'\ntouch '{}'\nexec cat > /dev/null\n",
            shown.display()
        ),
    );
    let codex = Agent {
        command: vec![script.display().to_string()],
        prompt: None,
        adapter: Some(Adapter::Codex),
        resume: Some(vec![script.display().to_string()]),
    };
    let agents = BTreeMap::from([("codex-update".to_string(), codex)]);

    fs::remove_file(&shown).unwrap();
    let (paths, handle) = start_timed(dir.path(), agents, quick(), || 0);

    wait_until("the update prompt never showed", || shown.exists());
    thread::sleep(WATCH_EVERY * 4);

    let update =
        super::super::startup::dialog_question(Some("update"), Some(Need::Permission), None);
    assert_eq!(waits_on(&store, id, &update), 0);
    stop(&paths, handle);
}

#[test]
fn a_trust_question_before_a_claude_code_workers_first_turn_waits_at_once() {
    let dir = TempDir::new().unwrap();
    let store = Store::at(dir.path().to_path_buf());
    let id = started_flow(&store, dir.path(), "trust", "claude-trust");
    let script = dir.path().join("trust-claude");
    let trust = r"\033]7501;state=blocked:app=claude-code:kind=permission:msg=dHJ1c3QgdGhpcyBmb2xkZXI=\033\\";
    warm_executable(&script, &format!("#!/bin/sh\nprintf '{trust}'\nexec cat\n"));
    let claude = Agent {
        command: vec![script.display().to_string()],
        prompt: None,
        adapter: Some(Adapter::ClaudeCode),
        resume: None,
    };
    let grace = Duration::from_secs(2);
    let timing = Timing {
        first_turn_grace: grace,
        ..quick()
    };
    let agents = BTreeMap::from([("claude-trust".to_string(), claude)]);
    let (paths, handle) = start_timed(dir.path(), agents, timing, || 0);
    let asked = "a permission dialog holds this worker (trust this folder): answer it in its pane";

    wait_until("the dialog never waited", || {
        waits_on(&store, id, asked) > 0
    });
    thread::sleep(grace + WATCH_EVERY * 2);

    assert_eq!(waits_on(&store, id, asked), 1);
    assert_eq!(super::stall_questions(&store, id), Vec::<String>::new());
    stop(&paths, handle);
}

/// A stand-in for `adapter`'s harness: marks itself started, then waits for `go` in `dir` before
/// it reports working and then an error, as a turn that failed does.
fn failing(dir: &Path, adapter: Adapter) -> Agent {
    let script = dir.join(format!("{}-failing", adapter.name()));
    let report = |state: &str| format!(r"\033]7501;state={state}:app={}\033\\", adapter.name());
    let (working, error) = (report("working"), report("error"));
    let (started, go) = (dir.join("started"), dir.join("go"));
    executable(
        &script,
        &format!(
            "#!/bin/sh\ntouch '{}'\nwhile [ ! -e '{}' ]; do sleep 0.02; done\nprintf '{working}{error}'\nexec cat > /dev/null\n",
            started.display(),
            go.display()
        ),
    );
    Agent {
        command: vec![script.display().to_string()],
        prompt: None,
        adapter: Some(adapter),
        resume: Some(vec![script.display().to_string()]),
    }
}

#[test]
fn a_failed_codex_turn_in_the_master_makes_its_turn_idle() {
    let dir = TempDir::new().unwrap();
    let store = Store::at(dir.path().to_path_buf());
    let (paths, handle) = start_with(dir.path(), failing(dir.path(), Adapter::Codex));
    wait_until("the master never started", || {
        dir.path().join("started").exists()
    });
    store.set_busy(&Waiter::Master, Busy::Turn).unwrap();
    let working = MasterTurn {
        state: State::Working,
        at: 1,
    };
    store.set_master_turn(&working).unwrap();

    fs::write(dir.path().join("go"), "").unwrap();

    // The server marks the session idle just after the turn: wait for both.
    wait_until("the master's turn and session never went idle", || {
        store.master_turn().map(|turn| turn.state) == Some(State::Idle)
            && store.busy(&Waiter::Master) == Busy::Idle
    });
    stop(&paths, handle);
}

#[test]
fn a_failed_claude_code_turn_is_left_to_its_stop_failure_hook() {
    let dir = TempDir::new().unwrap();
    let store = Store::at(dir.path().to_path_buf());
    let id = started_flow(&store, dir.path(), "csv", "claude-failing");
    store
        .append(id, &LogEvent::new(3, EventKind::Working))
        .unwrap();
    let folder = dir.path().join("csv");
    let claude = failing(&folder, Adapter::ClaudeCode);
    let agents = BTreeMap::from([("claude-failing".to_string(), claude)]);
    let (paths, handle) = start_with_agents(dir.path(), agents);
    let waiter = Waiter::Flow(id);
    wait_until("the worker never started", || {
        folder.join("started").exists()
    });
    store.set_busy(&waiter, Busy::Turn).unwrap();

    fs::write(folder.join("go"), "").unwrap();
    thread::sleep(WATCH_EVERY * 3);

    assert_eq!(blockers(&store, id), Vec::<String>::new());
    assert_eq!(store.busy(&waiter), Busy::Turn);
    stop(&paths, handle);
}

//! What agy says of a running turn only in its status reports (OSC 7501): its end without a hook, its
//! dialogs. The tests write what the hooks would have

use super::*;
use crate::view::FlowView;

/// One report as agy writes it, its message base64.
fn report(body: &str) -> String {
    format!(r"printf '\033]7501;state={body}:app=antigravity\033\\'")
}

/// An agy stand-in that marks itself started in `folder`, then writes each report once the file
/// `<n>` is there.
fn cued_agy(folder: &Path, reports: &[&str]) -> Agent {
    let at = folder.display();
    let cued = reports
        .iter()
        .enumerate()
        .map(|(n, body)| {
            let report = report(body);
            format!("while [ ! -e '{at}/{n}' ]; do sleep 0.02; done\n{report}\n")
        })
        .collect::<Vec<_>>()
        .concat();
    let script = folder.join("cued-agy");
    executable(
        &script,
        &format!("#!/bin/sh\ntouch '{at}/started'\n{cued}exec cat > '{at}/typed'\n"),
    );
    Agent {
        command: vec![script.display().to_string()],
        prompt: None,
        adapter: Some(Adapter::Agy),
        resume: Some(vec![script.display().to_string()]),
    }
}

/// An agy worker `csv` in a turn its hooks began, and the server that runs it.
struct Worker {
    folder: PathBuf,
    store: Store,
    id: FlowId,
    server: (ServerPaths, thread::JoinHandle<Result<()>>),
}

impl Worker {
    fn in_a_turn(dir: &Path, reports: &[&str]) -> Worker {
        let worker = Worker::started(dir, reports);
        worker.hook(EventKind::Working);
        worker.busy(Busy::Turn);
        worker
    }

    fn started(dir: &Path, reports: &[&str]) -> Worker {
        let store = Store::at(dir.to_path_buf());
        let id = started_flow(&store, dir, "csv", "agy");
        let folder = dir.join("csv");
        let agents = BTreeMap::from([("agy".to_string(), cued_agy(&folder, reports))]);
        let timing = Timing {
            first_turn_grace: PATIENCE * 2,
            ..quick()
        };
        let server = start_timed(dir, agents, timing, || 4);
        wait_until("the worker never started", || {
            folder.join("started").exists()
        });
        Worker {
            folder,
            store,
            id,
            server,
        }
    }

    /// Logs what a hook would.
    fn hook(&self, kind: EventKind) {
        self.store.append(self.id, &LogEvent::new(4, kind)).unwrap();
    }

    fn busy(&self, busy: Busy) {
        self.store.set_busy(&Waiter::Flow(self.id), busy).unwrap();
    }

    /// Lets the stand-in write its report `n`.
    fn cue(&self, n: usize) {
        fs::write(self.folder.join(n.to_string()), "").unwrap();
    }

    fn view(&self) -> FlowView {
        let events = self.store.events(self.id).unwrap();
        fold::fold(self.id, &events, None, 5).unwrap()
    }

    fn wait_for(&self, state: State) -> FlowView {
        wait_until(&format!("it never showed {state:?}"), || {
            self.view().state == state
        });
        self.view()
    }

    fn wait_for_idle_session(&self) {
        wait_until("the session stayed busy", || {
            self.store.busy(&Waiter::Flow(self.id)) == Busy::Idle
        });
    }

    /// What the flow's timeline says last.
    fn last(&self) -> String {
        self.view().timeline.last().unwrap().text.clone()
    }

    fn stop(self) {
        stop(&self.server.0, self.server.1);
    }
}

#[test]
fn an_esc_in_an_agy_turn_ends_it_as_interrupted_and_lets_news_in() {
    let dir = TempDir::new().unwrap();
    let worker = Worker::in_a_turn(dir.path(), &["idle", "working", "idle"]);
    had_a_turn(&worker.store, worker.id);
    worker.cue(0);
    worker.cue(1);
    tell(&worker.store, worker.id, "Tabs.");
    thread::sleep(quick().quiet + WATCH_EVERY * 3);
    assert_eq!(worker.view().state, State::Working);

    worker.cue(2);

    worker.wait_for(State::Idle);
    assert_eq!(worker.last(), "idle: interrupted");
    wait_until_typed(dir.path(), "csv", "Tabs.");
    worker.stop();
}

#[test]
fn a_done_with_no_stop_ends_an_agy_turn_whose_subagent_was_denied() {
    let dir = TempDir::new().unwrap();
    // "I wait for it. Done so far."
    let done = "done:msg=SSB3YWl0IGZvciBpdC4gRG9uZSBzbyBmYXIu";
    let worker = Worker::in_a_turn(dir.path(), &["working", done]);
    worker.hook(EventKind::Delegated {
        description: "Runner".into(),
    });

    worker.cue(0);
    worker.cue(1);

    worker.wait_for(State::Idle);
    assert_eq!(worker.last(), "idle: Done so far.");
    worker.wait_for_idle_session();
    worker.stop();
}

#[test]
fn an_agy_turn_that_fails_before_any_hook_blocks_with_its_error() {
    let dir = TempDir::new().unwrap();
    // "no model"
    let worker = Worker::started(dir.path(), &["working", "error:msg=bm8gbW9kZWw="]);
    worker.busy(Busy::Typed);

    worker.cue(0);
    worker.cue(1);

    let failed = worker.wait_for(State::Blocked);
    assert_eq!(failed.blocker.as_deref(), Some("turn failed: no model"));
    worker.wait_for_idle_session();
    worker.stop();
}

#[test]
fn a_rest_after_agys_stop_hook_changes_nothing() {
    for rest in ["done:msg=b2s=", "error:msg=b2s=", "idle"] {
        let dir = TempDir::new().unwrap();
        let worker = Worker::in_a_turn(dir.path(), &["working", rest]);
        worker.cue(0);
        worker.hook(EventKind::Idle {
            note: "All built.".into(),
        });
        worker.busy(Busy::Idle);
        let events = worker.store.events(worker.id).unwrap().len();

        worker.cue(1);
        thread::sleep(WATCH_EVERY * 3);

        assert_eq!(
            worker.store.events(worker.id).unwrap().len(),
            events,
            "{rest}"
        );
        worker.stop();
    }
}

/// An agy master in a turn its hooks began, its folder for the cues.
fn master_in_a_turn(
    dir: &Path,
    reports: &[&str],
) -> (Store, (ServerPaths, thread::JoinHandle<Result<()>>)) {
    let store = Store::at(dir.to_path_buf());
    let server = start_with(dir, cued_agy(dir, reports));
    wait_until("the master never started", || dir.join("started").exists());
    store.set_busy(&Waiter::Master, Busy::Turn).unwrap();
    let working = MasterTurn {
        state: State::Working,
        at: 1,
    };
    store.set_master_turn(&working).unwrap();
    (store, server)
}

fn wait_for_master(store: &Store, state: State) {
    wait_until(&format!("the master never showed {state:?}"), || {
        store.master_turn().map(|turn| turn.state) == Some(state)
    });
}

#[test]
fn an_esc_in_an_agy_master_makes_its_turn_idle() {
    let dir = TempDir::new().unwrap();
    let (store, (paths, handle)) = master_in_a_turn(dir.path(), &["working", "idle"]);

    for cue in ["0", "1"] {
        fs::write(dir.path().join(cue), "").unwrap();
    }

    wait_for_master(&store, State::Idle);
    wait_until("the master stayed busy", || {
        store.busy(&Waiter::Master) == Busy::Idle
    });
    stop(&paths, handle);
}

/// "Approve Bash: echo hi".
const ASKS: &str = "blocked:kind=permission:msg=QXBwcm92ZSBCYXNoOiBlY2hvIGhp";
/// "Approve subagent action".
const SUBAGENT_ASKS: &str = "blocked:kind=permission:msg=QXBwcm92ZSBzdWJhZ2VudCBhY3Rpb24=";

#[test]
fn an_agy_permission_dialog_waits_until_it_is_answered() {
    let dir = TempDir::new().unwrap();
    let worker = Worker::in_a_turn(dir.path(), &["working", ASKS, "working"]);
    worker.cue(0);
    worker.cue(1);

    let waiting = worker.wait_for(State::Waiting);
    assert_eq!(
        waiting.blocker.as_deref(),
        Some("permission: Approve Bash: echo hi")
    );
    assert!(waiting.permission);
    let events = worker.store.events(worker.id).unwrap().len();
    thread::sleep(WATCH_EVERY * 3);
    assert_eq!(
        worker.store.events(worker.id).unwrap().len(),
        events,
        "recorded once"
    );

    worker.cue(2);
    worker.wait_for(State::Working);
    worker.stop();
}

#[test]
fn an_agy_dialog_refused_or_escaped_ends_the_turn_as_interrupted() {
    let dir = TempDir::new().unwrap();
    let worker = Worker::in_a_turn(dir.path(), &["working", ASKS, "idle"]);
    worker.cue(0);
    worker.cue(1);
    worker.wait_for(State::Waiting);

    worker.cue(2);

    worker.wait_for(State::Idle);
    assert_eq!(worker.last(), "idle: interrupted");
    worker.wait_for_idle_session();
    worker.stop();
}

#[test]
fn a_stop_during_a_subagents_dialog_does_not_hide_it() {
    let dir = TempDir::new().unwrap();
    let worker = Worker::in_a_turn(dir.path(), &["working", SUBAGENT_ASKS, "working"]);
    let delegated = || EventKind::Delegated {
        description: "Runner".into(),
    };
    worker.cue(0);
    worker.hook(delegated());
    worker.hook(EventKind::Working);
    worker.cue(1);
    worker.wait_for(State::Waiting);

    worker.hook(delegated());

    let waiting = worker.wait_for(State::Waiting);
    assert_eq!(
        waiting.blocker.as_deref(),
        Some("permission: Approve subagent action")
    );
    worker.cue(2);
    let back = worker.wait_for(State::Delegated);
    assert_eq!(back.delegate.as_deref(), Some("Runner"));
    worker.stop();
}

/// A worker whose turn showed and closed a dialog, so the server knows that it began.
fn after_a_dialog(dir: &Path, then: &[&str]) -> Worker {
    let reports = [&["working", ASKS, "working"], then].concat();
    let worker = Worker::in_a_turn(dir, &reports);
    worker.cue(0);
    worker.cue(1);
    worker.wait_for(State::Waiting);
    worker.cue(2);
    worker.wait_for(State::Working);
    worker
}

#[test]
fn a_subagents_dialog_denied_after_the_turn_ended_leaves_the_worker_idle() {
    let dir = TempDir::new().unwrap();
    let worker = after_a_dialog(dir.path(), &[SUBAGENT_ASKS, "working", "done:msg=b2s="]);
    worker.hook(EventKind::Idle {
        note: "All built.".into(),
    });
    worker.busy(Busy::Idle);
    worker.cue(3);
    worker.wait_for(State::Waiting);

    worker.cue(4);
    worker.cue(5);

    worker.wait_for(State::Idle);
    assert_eq!(worker.last(), "idle: ok");
    worker.wait_for_idle_session();
    worker.stop();
}

#[test]
fn nothing_is_typed_into_an_agy_dialog() {
    let dir = TempDir::new().unwrap();
    let worker = after_a_dialog(dir.path(), &["idle", "working", SUBAGENT_ASKS, "idle"]);
    had_a_turn(&worker.store, worker.id);
    worker.cue(3);
    worker.wait_for(State::Idle);
    worker.hook(EventKind::waiting("Tabs or spaces?"));
    worker.cue(4);
    worker.cue(5);
    thread::sleep(WATCH_EVERY);

    tell(&worker.store, worker.id, "Tabs.");
    thread::sleep(quick().quiet + WATCH_EVERY * 3);
    assert_eq!(worker.store.delivered(worker.id), 0);

    worker.cue(6);
    wait_until_typed(dir.path(), "csv", "Tabs.");
    worker.stop();
}

#[test]
fn a_question_asked_beside_a_subagents_dialog_keeps_its_options() {
    let dir = TempDir::new().unwrap();
    let worker = Worker::in_a_turn(dir.path(), &["working", SUBAGENT_ASKS, "working"]);
    worker.cue(0);
    worker.cue(1);
    worker.wait_for(State::Waiting);

    worker.hook(cats_or_dogs());
    thread::sleep(WATCH_EVERY * 3);
    assert_eq!(worker.view().questions.len(), 1);

    worker.cue(2);
    thread::sleep(WATCH_EVERY);
    assert_eq!(worker.view().state, State::Waiting, "not answered yet");
    worker.stop();
}

#[test]
fn an_agy_that_exits_in_a_dialog_blocks_its_flow() {
    let dir = TempDir::new().unwrap();
    let worker = Worker::in_a_turn(dir.path(), &["working", ASKS]);
    worker.cue(0);
    worker.cue(1);
    worker.wait_for(State::Waiting);

    let agent = worker.store.agent(worker.id).unwrap();
    let pid = Pid::from_raw(i32::try_from(agent).unwrap()).unwrap();
    kill_process(pid, Signal::KILL).unwrap();

    let blocked = worker.wait_for(State::Blocked);
    assert!(blocked.blocker.unwrap().starts_with("agent exited"));
    worker.stop();
}

/// What the hook of an `ask_question` call records.
fn cats_or_dogs() -> EventKind {
    EventKind::Waiting {
        question: "Cats or dogs?".into(),
        questions: vec![crate::event::Question {
            header: String::new(),
            question: "Cats or dogs?".into(),
            options: Vec::new(),
            multi_select: false,
        }],
        permission: false,
    }
}

#[test]
fn a_question_its_hook_recorded_keeps_its_options_and_its_end() {
    let dir = TempDir::new().unwrap();
    // "Cats or dogs?"
    let asks = "blocked:kind=question:msg=Q2F0cyBvciBkb2dzPw==";
    let worker = Worker::in_a_turn(dir.path(), &["working", asks, "working"]);
    worker.cue(0);
    worker.hook(cats_or_dogs());
    let events = worker.store.events(worker.id).unwrap().len();

    worker.cue(1);
    worker.cue(2);
    thread::sleep(WATCH_EVERY * 3);

    assert_eq!(worker.store.events(worker.id).unwrap().len(), events);
    assert_eq!(worker.view().questions.len(), 1);
    worker.stop();
}

#[test]
fn a_resumed_agys_sign_in_report_is_no_dialog() {
    let dir = TempDir::new().unwrap();
    let worker = Worker::started(dir.path(), &["blocked:kind=auth", "idle"]);
    worker.hook(EventKind::Idle {
        note: "All built.".into(),
    });

    worker.cue(0);
    thread::sleep(WATCH_EVERY * 3);
    worker.cue(1);
    thread::sleep(WATCH_EVERY);

    assert_eq!(worker.view().state, State::Idle);
    worker.stop();
}

#[test]
fn an_agy_masters_dialog_shows_it_waiting_until_it_is_answered() {
    let dir = TempDir::new().unwrap();
    let reports = ["working", ASKS, "working"];
    let (store, (paths, handle)) = master_in_a_turn(dir.path(), &reports);
    let cue = |n: &str| fs::write(dir.path().join(n), "").unwrap();

    cue("0");
    cue("1");
    wait_for_master(&store, State::Waiting);
    cue("2");

    wait_for_master(&store, State::Working);
    stop(&paths, handle);
}

#[test]
fn news_for_a_worker_whose_conversation_is_gone_waits_for_its_first_prompts_turn() {
    let dir = TempDir::new().unwrap();
    let store = Store::at(dir.path().to_path_buf());
    let id = hosted_flow(&store, dir.path(), "csv", "agy");
    had_a_turn(&store, id);
    tell(&store, id, "Tabs.");
    let folder = dir.path().join("csv");
    let mut agy = cued_agy(&folder, &["idle", "working"]);
    agy.command.push("-i={prompt}".into());
    agy.prompt = Some("{request}".into());
    let agents = BTreeMap::from([("agy".to_string(), agy)]);
    let (paths, handle) = start_with_agents(dir.path(), agents);
    wait_until("the worker never started", || {
        folder.join("started").exists()
    });

    fs::write(folder.join("0"), "").unwrap();
    thread::sleep(quick().quiet + WATCH_EVERY * 3);
    assert_eq!(store.delivered(id), 0, "pasted beside its first prompt");
    let waiter = Waiter::Flow(id);
    assert_eq!(store.busy(&waiter), Busy::Typed);

    fs::write(folder.join("1"), "").unwrap();
    store.set_busy(&waiter, Busy::Turn).unwrap();
    store.set_busy(&waiter, Busy::Idle).unwrap();

    wait_until_typed(dir.path(), "csv", "Tabs.");
    stop(&paths, handle);
}

//! agy panes: the plugin written before they start, the sign-in report at every start, news held until
//! the prompt

use super::*;

/// An agy stand-in: keeps the hooks it finds in the plugin at its start in `hooks`, runs `body`,
/// then keeps what is typed into it in `typed`.
fn fake_agy(dir: &Path, body: &str) -> Agent {
    let script = dir.join("fake-agy");
    let hooks = dir.join(PLUGIN).join("hooks.json");
    executable(
        &script,
        &format!(
            "#!/bin/sh\ncat '{}' > hooks\n{body}\nexec cat > typed\n",
            hooks.display()
        ),
    );
    Agent {
        command: vec![script.display().to_string()],
        prompt: None,
        adapter: Some(Adapter::Agy),
        resume: Some(vec![script.display().to_string()]),
    }
}

/// The plugin's folder below a test server's folder.
const PLUGIN: &str = "gemini/config/plugins/saaio";

fn agents(agy: Agent) -> BTreeMap<String, Agent> {
    BTreeMap::from([("agy".to_string(), agy)])
}

#[test]
fn writes_the_plugin_before_an_agy_worker_starts_and_never_over_an_edit() {
    let dir = TempDir::new().unwrap();
    let store = Store::at(dir.path().to_path_buf());
    started_flow(&store, dir.path(), "csv", "agy");
    let plugin = dir.path().join(PLUGIN);
    let (paths, handle) = start_with_agents(dir.path(), agents(fake_agy(dir.path(), "")));
    let seen = |name: &str| fs::read_to_string(dir.path().join(name).join("hooks"));

    wait_until("the worker never started", || {
        seen("csv").is_ok_and(|hooks| hooks.contains("hook agy"))
    });
    assert!(plugin.join("plugin.json").exists());
    fs::write(plugin.join("hooks.json"), "mine").unwrap();
    started_flow(&store, dir.path(), "pdf", "agy");

    wait_until("the edit was lost", || {
        seen("pdf").is_ok_and(|hooks| hooks == "mine")
    });
    stop(&paths, handle);
}

/// agy's reports at a start, as printf writes them: the sign-in, its prompt.
const SIGN_IN: &str = r"printf '\033]7501;state=blocked:kind=auth:app=antigravity\033\\'";
const TRUST: &str = r"printf '\033]7501;state=blocked:kind=permission:app=antigravity\033\\'";
const IDLE: &str = r"printf '\033]7501;state=idle:app=antigravity\033\\'";
const UNTIL_GO: &str = "while [ ! -e go ]; do sleep 0.02; done";

/// An agy worker that had a turn, with a message from the master queued, opened as `body` says.
fn told_worker(
    dir: &Path,
    body: &str,
    timing: Timing,
) -> (ServerPaths, thread::JoinHandle<Result<()>>) {
    let store = Store::at(dir.to_path_buf());
    let id = started_flow(&store, dir, "csv", "agy");
    had_a_turn(&store, id);
    tell(&store, id, "Tabs.");
    let server = start_timed(dir, agents(fake_agy(dir, body)), timing, || 0);
    wait_until("the worker never started", || {
        dir.join("csv/hooks").exists()
    });
    server
}

#[test]
fn holds_news_until_agy_reports_its_prompt() {
    let dir = TempDir::new().unwrap();
    let only_at_its_prompt = Timing {
        quiet: PATIENCE * 2,
        ..quick()
    };
    let body = format!("{SIGN_IN}\n{UNTIL_GO}\n{IDLE}");
    let (paths, handle) = told_worker(dir.path(), &body, only_at_its_prompt);
    let store = Store::at(dir.path().to_path_buf());
    let id = store.logs().0[0].id;

    thread::sleep(WATCH_EVERY * 3);
    assert_eq!(store.delivered(id), 0, "typed before its prompt");
    fs::write(dir.path().join("csv/go"), "").unwrap();

    wait_until_typed(dir.path(), "csv", "Tabs.");
    stop(&paths, handle);
}

/// An agy that stands at its sign-in, which its pane names, until `go` exists.
fn signing_in() -> String {
    format!("{SIGN_IN}\necho signing in\n{UNTIL_GO}\n{IDLE}")
}

/// A UI attached with the flow's pane in view.
fn watch(paths: &ServerPaths, id: FlowId) -> UnixStream {
    let size = Size { cols: 30, rows: 4 };
    let mut ui = connect(&paths.socket, Role::Attach { size });
    wait_for(&mut ui, &mut Vec::new(), id, Some(&PaneStatus::Running));
    proto::write_msg(&mut ui, &ClientMsg::Focus(PaneKey::Flow(id))).unwrap();
    ui
}

/// Waits until the pane in view shows its sign-in, so the server has read the report before it.
fn wait_for_sign_in(ui: &mut UnixStream) {
    recv_until(ui, "it never signed in", |message| {
        matches!(message, ServerMsg::Frame(frame)
            if (0..4).any(|row| text(&frame, row).contains("signing in")))
    });
}

#[test]
fn holds_queued_lines_until_agy_reports_its_prompt() {
    let dir = TempDir::new().unwrap();
    let store = Store::at(dir.path().to_path_buf());
    let id = started_flow(&store, dir.path(), "csv", "agy");
    let answer = EventKind::Answer {
        text: "Plan done.".into(),
    };
    store.append(id, &LogEvent::new(2, answer)).unwrap();
    let agy = agents(fake_agy(dir.path(), &signing_in()));
    let (paths, handle) = start_with_agents(dir.path(), agy);
    wait_for_sign_in(&mut watch(&paths, id));

    queue(&store, id, "go on");
    thread::sleep(quick().quiet + WATCH_EVERY * 3);
    assert_eq!(store.typed(id), 0, "typed before its prompt");
    fs::write(dir.path().join("csv/go"), "").unwrap();

    wait_until_typed(dir.path(), "csv", "go on");
    stop(&paths, handle);
}

#[test]
fn a_reopened_agy_takes_news_only_at_its_new_prompt() {
    let dir = TempDir::new().unwrap();
    let store = Store::at(dir.path().to_path_buf());
    let id = started_flow(&store, dir.path(), "csv", "agy");
    had_a_turn(&store, id);
    let body = format!(
        "if [ ! -e again ]; then touch again; {IDLE}; read -r line; exit 0; fi\n{}",
        signing_in()
    );
    let agy = agents(fake_agy(dir.path(), &body));
    let (paths, handle) = start_with_agents(dir.path(), agy);
    let mut ui = watch(&paths, id);
    proto::write_msg(&mut ui, &ClientMsg::Input(b"\r".to_vec())).unwrap();
    let exited = PaneStatus::Exited { code: Some(0) };
    wait_for(&mut ui, &mut Vec::new(), id, Some(&exited));

    proto::write_msg(&mut ui, &ClientMsg::Reopen(PaneKey::Flow(id))).unwrap();
    wait_for_sign_in(&mut ui);
    tell(&store, id, "Tabs.");
    thread::sleep(quick().quiet + WATCH_EVERY * 3);
    assert_eq!(store.delivered(id), 0, "typed before its new prompt");
    fs::write(dir.path().join("csv/go"), "").unwrap();

    wait_until_typed(dir.path(), "csv", "Tabs.");
    stop(&paths, handle);
}

#[test]
fn types_news_into_an_agy_that_reports_nothing_once_it_was_open_for_a_while() {
    let dir = TempDir::new().unwrap();
    let (paths, handle) = told_worker(dir.path(), "", quick());

    wait_until_typed(dir.path(), "csv", "Tabs.");
    stop(&paths, handle);
}

fn questions(store: &Store, id: FlowId) -> Vec<String> {
    let events = store.events(id).unwrap();
    events
        .into_iter()
        .filter_map(|event| match event.kind {
            EventKind::Waiting { question, .. } => Some(question),
            _ => None,
        })
        .collect()
}

#[test]
fn an_agy_worker_waits_on_its_trust_dialog_but_not_on_the_sign_in_before_it() {
    let dir = TempDir::new().unwrap();
    let store = Store::at(dir.path().to_path_buf());
    let id = started_flow(&store, dir.path(), "csv", "agy");
    let agy = fake_agy(dir.path(), &format!("{SIGN_IN}\nsleep 0.1\n{TRUST}"));
    let timing = Timing {
        first_turn_grace: PATIENCE,
        ..quick()
    };
    let (paths, handle) = start_timed(dir.path(), agents(agy), timing, || 0);

    wait_until("it never waited", || !questions(&store, id).is_empty());

    assert_eq!(
        questions(&store, id),
        ["a permission dialog holds this worker: answer it in its pane"]
    );
    stop(&paths, handle);
}

#[test]
fn an_agy_sign_in_that_lasts_ends_as_a_stalled_start() {
    let dir = TempDir::new().unwrap();
    let store = Store::at(dir.path().to_path_buf());
    let id = started_flow(&store, dir.path(), "csv", "agy");
    let agy = fake_agy(dir.path(), &format!("{SIGN_IN}\necho Sign in with Google"));
    let timing = Timing {
        // Long enough for a slow machine to have shown the screen.
        first_turn_grace: Duration::from_secs(3),
        ..quick()
    };
    let (paths, handle) = start_timed(dir.path(), agents(agy), timing, || 0);

    wait_until("it never waited", || !questions(&store, id).is_empty());

    let question = &questions(&store, id)[0];
    assert!(
        question.starts_with("no turn began after launch"),
        "{question}"
    );
    assert!(question.contains("Sign in with Google"), "{question}");
    stop(&paths, handle);
}

#[test]
fn writes_no_plugin_while_no_agy_pane_opens() {
    let dir = TempDir::new().unwrap();
    let store = Store::at(dir.path().to_path_buf());
    started_flow(&store, dir.path(), "csv", "codex");
    let codex = BTreeMap::from([("codex".to_string(), fake_codex(dir.path()))]);
    let (paths, handle) = start_with_agents(dir.path(), codex);

    wait_until("the worker never started", || {
        dir.path().join("csv/typed").exists()
    });

    assert!(!dir.path().join("gemini").exists());
    stop(&paths, handle);
}

#[test]
fn blocks_an_agy_worker_whose_plugin_cannot_be_written() {
    let dir = TempDir::new().unwrap();
    let store = Store::at(dir.path().to_path_buf());
    fs::write(dir.path().join("gemini"), "in the way").unwrap();
    let id = started_flow(&store, dir.path(), "csv", "agy");
    let (paths, handle) = start_with_agents(dir.path(), agents(fake_agy(dir.path(), "")));

    wait_until("the worker never blocked", || {
        store.events(id).unwrap().iter().any(|event| {
            matches!(&event.kind, EventKind::Blocked { reason }
                if reason.starts_with("could not start the agent: could not ")
                    && reason.contains("gemini/config/plugins/saaio"))
        })
    });
    assert!(!dir.path().join("csv/hooks").exists(), "it never started");
    stop(&paths, handle);
}

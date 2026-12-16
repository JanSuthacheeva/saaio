//! agy panes: the plugin written before they start

use super::*;

/// An agy stand-in: keeps the hooks it finds in the plugin at its start in `hooks`, runs `body`,
/// then keeps what is typed into it in `typed`.
fn fake_agy(dir: &Path, body: &str) -> Agent {
    let script = dir.join("fake-agy");
    let hooks = dir.join(PLUGIN).join("hooks.json");
    warm_executable(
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

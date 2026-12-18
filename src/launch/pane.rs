//! What a pane runs: agent and resume argv, `PaneSpec`, the pane environment

use std::path::{Path, PathBuf};

use semver::Version;

use crate::adapter::Adapter;
use crate::config::Agent;
use crate::config::kind::Kind;
use crate::id::SessionId;
use crate::launch::worktree::{hook_env, repo_of};
use crate::proto::PaneKey;
use crate::text;
use crate::view::{FlowView, Workspace};

/// Set to 1 in the master's pane, so the hooks it shares with workers know whose they are.
pub const MASTER_ENV: &str = "SAAIO_MASTER";

/// The pane's key, which saaio hook, send and wait prove the session with.
pub const PROOF_ENV: &str = "SAAIO_PROOF";

/// Workspace.window of a worker saaio ui has opened once; its next open resumes it.
pub const HOSTED: &str = "saaio-ui";

/// What the server passes on to every pane: its store and the saaio binary a worker's hooks run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LaunchEnv {
    /// The server's store, passed to every pane as SAAIO_HOME.
    pub store: PathBuf,
    pub flow_exe: PathBuf,
}

/// Exactly what a pane runs: its command line, directory and environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaneSpec {
    pub key: PaneKey,
    pub argv: Vec<String>,
    pub cwd: PathBuf,
    pub env: Vec<(String, String)>,
    /// The harness the session is followed through, as it was when it opened.
    pub adapter: Option<Adapter>,
    /// True when it resumes a session, so a resume that fails at once starts fresh instead.
    pub resumes: bool,
    /// True when it would resume but starts fresh, since no conversation to resume was found, so a
    /// start that fails at once resumes after all (Claude Code keeping its transcripts elsewhere).
    pub unresumed: bool,
    /// True when the command line carries a first prompt, so a turn begins without anyone typing.
    pub prompted: bool,
}

/// The agent's command with {id}, {name}, {prompt}, {request} filled in ({prompt} itself filled
/// first, from `prompt`), each in one pass, so a request holding a placeholder is passed on as
/// written; an argument that fills to nothing is dropped, so an empty prompt is no argument.
pub fn agent_argv(
    agent: &Agent,
    prompt: &str,
    id: SessionId,
    name: &str,
    request: &str,
) -> Vec<String> {
    let id = &id.to_string();
    let prompt = fill(prompt, id, name, request, "", "");
    agent
        .command
        .iter()
        .map(|part| fill(part, id, name, request, &prompt, ""))
        .filter(|part| !part.is_empty())
        .collect()
}

/// The agent's command with {id} and {name} filled in and {prompt} and {request} dropped: a plain
/// session opens at an empty prompt.
pub fn plain_argv(agent: &Agent, id: SessionId, name: &str) -> Vec<String> {
    let id = &id.to_string();
    agent
        .command
        .iter()
        .map(|part| fill(part, id, name, "", "", ""))
        .filter(|part| !part.is_empty())
        .collect()
}

/// The agent's resume command with {id}, {name} and {session}, the id the harness resumes by,
/// filled in; None when it has none.
pub fn resume_argv(
    agent: &Agent,
    id: SessionId,
    name: &str,
    session: SessionId,
) -> Option<Vec<String>> {
    let resume = agent.resume.as_ref()?;
    let (id, session) = (&id.to_string(), &session.to_string());
    Some(
        resume
            .iter()
            .map(|part| fill(part, id, name, "", "", session))
            .filter(|part| !part.is_empty())
            .collect(),
    )
}

/// The agent's command the first time, its resume command once it ran somewhere (window set:
/// HOSTED, or a tmux window from before saaio ui), since its session id is taken from then on;
/// either way with the agent's adapter wired in right after the program. A plain session starts
/// without a prompt and gets the adapter's plain wiring. A harness that picks its own session
/// resumes by the one its hooks reported, and starts again when it never reported one (it had no
/// turn); a Claude Code worker's session is named after its flow. It starts again too when its
/// harness kept no `conversation` to resume (Claude Code stopped before its first message, on its
/// folder-trust question). Codex and agy trust the folder only when the person `trusted` its repository.
/// A resumed worker reads this launch's instructions when its harness's `version` allows it.
/// None when the flow has no workspace, or must resume and the agent has no resume template.
pub fn worker_spec(
    flow: &FlowView,
    agent: &Agent,
    env: &LaunchEnv,
    trusted: bool,
    conversation: bool,
    version: Option<&Version>,
) -> Option<PaneSpec> {
    let space = flow.workspace.as_ref()?;
    let own = SessionId::from(flow.id);
    let session = flow.session.as_ref().map(|session| session.id);
    let wants = space.window.is_some() && (session.is_some() || !names_session(agent));
    let resumes = wants && conversation;
    let unresumed = wants && !conversation && agent.resume.is_some();
    let mut argv = if resumes {
        resume_argv(agent, own, &flow.name, session.unwrap_or(own))?
    } else if flow.is_plain() {
        plain_argv(agent, own, &flow.name)
    } else {
        // A flow from before kinds recorded no prompt: the feature kind's.
        let prompt = flow
            .prompt
            .clone()
            .unwrap_or_else(|| Kind::feature().prompt_for(agent, true));
        agent_argv(agent, &prompt, own, &flow.name, &flow.request)
    };
    let prompted = !resumes && argv != plain_argv(agent, own, &flow.name);
    let mut vars = worker_env(flow, space, env);
    if let Some(adapter) = agent.adapter {
        vars.extend(adapter.pane_env(&env.flow_exe));
        let folder = trusted.then_some(Path::new(&space.path));
        let mut wiring = if flow.is_plain() {
            adapter.plain_wiring(&env.flow_exe, folder)
        } else {
            vars.extend(adapter.waiter_env());
            adapter.wiring(&env.flow_exe, folder, space.base.as_deref())
        };
        if resumes && !flow.is_plain() {
            wiring.extend(adapter.resume_wiring(version));
        }
        let at = 1.min(argv.len());
        argv.splice(at..at, wiring);
    }
    Some(PaneSpec {
        key: PaneKey::Flow(flow.id),
        argv,
        cwd: PathBuf::from(&space.path),
        env: vars,
        adapter: agent.adapter,
        resumes,
        unresumed,
        prompted,
    })
}

/// The session a worker resumes: the one its harness reported, else its flow's own.
pub fn resume_session(flow: &FlowView) -> SessionId {
    flow.session
        .as_ref()
        .map_or(SessionId::from(flow.id), |session| session.id)
}

/// True when the agent resumes by the session its harness picked, not by saaio's flow id.
pub fn names_session(agent: &Agent) -> bool {
    agent
        .resume
        .iter()
        .flatten()
        .any(|part| part.contains("{session}"))
}

/// What a worker's session knows of its flow: the hooks' variables, so it can find its own ports
/// from SAAIO_SLOT, then shared_env's.
fn worker_env(flow: &FlowView, space: &Workspace, env: &LaunchEnv) -> Vec<(String, String)> {
    let mut vars = match repo_of(space) {
        Some(repo) => hook_env(flow.id, &flow.name, &repo, space),
        None => vec![("SAAIO_FLOW_ID".to_string(), flow.id.to_string())],
    };
    vars.extend(shared_env(env));
    vars
}

/// SAAIO_HOME (the server's store), TERM=xterm-256color, COLORTERM=truecolor.
pub fn shared_env(env: &LaunchEnv) -> Vec<(String, String)> {
    vec![
        ("SAAIO_HOME".to_string(), env.store.display().to_string()),
        ("TERM".to_string(), "xterm-256color".to_string()),
        ("COLORTERM".to_string(), "truecolor".to_string()),
    ]
}

fn fill(
    template: &str,
    id: &str,
    name: &str,
    request: &str,
    prompt: &str,
    session: &str,
) -> String {
    text::fill(
        template,
        &[
            ("prompt", prompt),
            ("request", request),
            ("name", name),
            ("session", session),
            ("id", id),
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures;
    use std::path::Path;

    use crate::event::{Event, EventKind, Mode};
    use crate::fold;
    use crate::launch::fixtures::{shop, strings};

    #[test]
    fn fills_the_agent_template() {
        let agent = Agent {
            command: strings(&["claude", "-n", "{name}", "--session-id", "{id}", "{prompt}"]),
            prompt: Some("/ship-feature {request}".into()),
            adapter: None,
            resume: None,
        };

        assert_eq!(
            agent_argv(
                &agent,
                "/ship-feature {request}",
                own("7f3c"),
                "shop-217",
                "SHOP-217 add CSV export"
            ),
            strings(&[
                "claude",
                "-n",
                "shop-217",
                "--session-id",
                &own("7f3c").to_string(),
                "/ship-feature SHOP-217 add CSV export"
            ])
        );
    }

    #[test]
    fn drops_an_argument_that_fills_to_nothing() {
        let agent = Agent {
            command: strings(&["claude", "-n", "{name}", "{prompt}"]),
            prompt: None,
            adapter: None,
            resume: None,
        };

        assert_eq!(
            agent_argv(&agent, "", own("7f3c"), "master", ""),
            strings(&["claude", "-n", "master"])
        );
    }

    #[test]
    fn passes_placeholders_in_a_request_on_as_written() {
        let agent = Agent {
            command: strings(&["claude", "-n", "{name}", "{prompt}"]),
            prompt: Some("/ship-feature {request}".into()),
            adapter: None,
            resume: None,
        };
        let request = "fix {request} {request} for {name} in {prompt}";

        assert_eq!(
            agent_argv(
                &agent,
                "/ship-feature {request}",
                own("7f3c"),
                "shop-217",
                request
            ),
            strings(&[
                "claude",
                "-n",
                "shop-217",
                "/ship-feature fix {request} {request} for {name} in {prompt}"
            ])
        );
    }

    #[test]
    fn fills_the_resume_command_when_the_agent_has_one() {
        let mut agent = Agent {
            command: strings(&["claude"]),
            prompt: None,
            adapter: None,
            resume: Some(strings(&["claude", "-n", "{name}", "--resume", "{id}"])),
        };

        assert_eq!(
            resume_argv(&agent, own("7f3c"), "shop-217", own("7f3c")),
            Some(strings(&[
                "claude",
                "-n",
                "shop-217",
                "--resume",
                &own("7f3c").to_string()
            ]))
        );
        agent.resume = Some(strings(&["codex", "resume", "{session}"]));
        assert_eq!(
            resume_argv(&agent, own("7f3c"), "shop-217", session()),
            Some(strings(&["codex", "resume", SESSION]))
        );
        agent.resume = None;
        assert_eq!(
            resume_argv(&agent, own("7f3c"), "shop-217", own("7f3c")),
            None
        );
    }

    #[test]
    fn gives_every_pane_its_store_and_a_terminal_type() {
        let env = LaunchEnv {
            store: PathBuf::from("/state/saaio"),
            ..LaunchEnv::default()
        };
        let pairs = |items: &[(&str, &str)]| -> Vec<(String, String)> {
            items
                .iter()
                .map(|(key, value)| (key.to_string(), value.to_string()))
                .collect()
        };

        assert_eq!(
            shared_env(&env),
            pairs(&[
                ("SAAIO_HOME", "/state/saaio"),
                ("TERM", "xterm-256color"),
                ("COLORTERM", "truecolor"),
            ])
        );
    }

    fn worker(window: Option<&str>) -> FlowView {
        let events = [
            Event::new(
                0,
                EventKind::Started {
                    name: "shop-217".into(),
                    request: "SHOP-217 add CSV export".into(),
                    mode: Mode::Auto,
                    phases: None,
                    kind: None,
                    workflow: None,
                    prompt: None,
                    merges: true,
                },
            ),
            Event::new(
                1,
                EventKind::Workspace {
                    path: "/repo/.saaio/worktrees/shop-217".into(),
                    branch: Some("flow/shop-217".into()),
                    slot: Some(2),
                    window: window.map(String::from),
                    agent: "claude".into(),
                    base: None,
                },
            ),
        ];
        fold::fold(fixtures::flow_id("7f3c"), &events, None, 2).unwrap()
    }

    #[test]
    fn asks_a_worker_the_prompt_its_flow_recorded() {
        let agents = crate::config::builtin_agents();
        let env = LaunchEnv::default();
        let mut fix = worker(None);
        fix.prompt = Some("/ship-fix {request} ({name})".into());

        let spec = worker_spec(&fix, &agents["claude"], &env, true, true, None).unwrap();
        assert_eq!(
            spec.argv.last().map(String::as_str),
            Some("/ship-fix SHOP-217 add CSV export (shop-217)")
        );
        let old = worker_spec(&worker(None), &agents["codex"], &env, true, true, None).unwrap();
        assert_eq!(
            old.argv.last().map(String::as_str),
            Some("$ship-feature SHOP-217 add CSV export"),
            "a flow from before kinds: the feature kind's for its agent"
        );
        fix.workspace.as_mut().unwrap().window = Some(HOSTED.into());
        let resumed = worker_spec(&fix, &agents["claude"], &env, true, true, None).unwrap();
        assert!(
            !resumed.argv.iter().any(|part| part.contains("ship-fix")),
            "a resume asks nothing"
        );
    }

    #[test]
    fn starts_a_worker_fresh_and_resumes_it_once_hosted() {
        let agents = crate::config::builtin_agents();
        let unwired = Agent {
            adapter: None,
            ..agents["claude"].clone()
        };
        let claude = &unwired;
        let env = LaunchEnv::default();

        let fresh = worker_spec(&worker(None), claude, &env, true, true, None).unwrap();
        assert_eq!(fresh.key, PaneKey::Flow(fixtures::flow_id("7f3c")));
        assert_eq!(fresh.cwd, PathBuf::from("/repo/.saaio/worktrees/shop-217"));
        assert_eq!(
            fresh.argv,
            agent_argv(
                claude,
                "ship-feature {request}",
                own("7f3c"),
                "shop-217",
                "SHOP-217 add CSV export"
            ),
            "without an adapter the skill is named bare"
        );
        let mut expected = hook_env(
            fixtures::flow_id("7f3c"),
            "shop-217",
            Path::new("/repo"),
            &shop(),
        );
        expected.extend(shared_env(&env));
        assert_eq!(
            fresh.env, expected,
            "SAAIO_SLOT and the rest, as the hooks get them"
        );

        let resumed = worker_spec(&worker(Some(HOSTED)), claude, &env, true, true, None).unwrap();
        assert_eq!(
            resumed.argv,
            strings(&[
                "claude",
                "-n",
                "shop-217",
                "--resume",
                &own("7f3c").to_string()
            ])
        );
        let old_tmux = worker_spec(&worker(Some("@12")), claude, &env, true, true, None).unwrap();
        assert_eq!(
            old_tmux.argv, resumed.argv,
            "a tmux worker already took its id"
        );
    }

    #[test]
    fn starts_a_hosted_worker_fresh_when_its_harness_kept_no_conversation() {
        let agents = crate::config::builtin_agents();
        let claude = &agents["claude"];
        let env = LaunchEnv::default();

        let fresh = worker_spec(&worker(None), claude, &env, true, false, None).unwrap();
        let untalked = worker_spec(&worker(Some(HOSTED)), claude, &env, true, false, None).unwrap();
        let resumed = worker_spec(&worker(Some(HOSTED)), claude, &env, true, true, None).unwrap();

        assert_eq!(untalked.argv, fresh.argv);
        assert!(!untalked.resumes);
        assert!(
            untalked.unresumed,
            "a refused fresh start resumes after all"
        );
        assert!(!fresh.unresumed, "never ran: nothing to resume");
        assert!(resumed.resumes && !resumed.unresumed);
        let unresumable = Agent {
            resume: None,
            ..claude.clone()
        };
        let untalked =
            worker_spec(&worker(Some(HOSTED)), &unresumable, &env, true, false, None).unwrap();
        assert!(!untalked.unresumed, "no resume template");
        assert!(resumed.argv.contains(&"--resume".to_string()));
    }

    #[test]
    fn wires_the_agents_adapter_in_after_the_program_fresh_and_resumed() {
        let agents = crate::config::builtin_agents();
        let mut claude = agents["claude"].clone();
        claude.adapter = Some(crate::adapter::Adapter::ClaudeCode);
        let env = LaunchEnv {
            flow_exe: PathBuf::from("/bin/saaio"),
            ..LaunchEnv::default()
        };

        let fresh = worker_spec(&worker(None), &claude, &env, true, true, None).unwrap();
        let resumed = worker_spec(&worker(Some(HOSTED)), &claude, &env, true, true, None).unwrap();

        for spec in [&fresh, &resumed] {
            assert_eq!(spec.argv[0], "claude");
            assert_eq!(spec.argv[1], "--settings");
            assert!(spec.argv[2].contains("\"/bin/saaio\""), "{}", spec.argv[2]);
        }
        assert_eq!(fresh.argv[3], "--append-system-prompt");
        assert_eq!(&fresh.argv[5..7], ["-n", "shop-217"]);
        assert_eq!(
            &resumed.argv[7..],
            strings(&["--resume", &own("7f3c").to_string()])
        );
    }

    #[test]
    fn raises_the_wake_cap_of_a_worker_with_a_waiter() {
        let agents = crate::config::builtin_agents();
        let env = LaunchEnv::default();
        let cap = (
            "CLAUDE_CODE_STOP_HOOK_BLOCK_CAP".to_string(),
            crate::adapter::claude_code::WAKE_CAP.to_string(),
        );
        let mut plain = worker(Some(HOSTED));
        plain.mode = Mode::Plain;

        let claude = worker_spec(&worker(None), &agents["claude"], &env, true, true, None).unwrap();
        let resumed = worker_spec(
            &worker(Some(HOSTED)),
            &agents["claude"],
            &env,
            true,
            true,
            None,
        )
        .unwrap();
        let codex = worker_spec(
            &codex_worker(None, None),
            &agents["codex"],
            &env,
            true,
            true,
            None,
        )
        .unwrap();
        let own = worker_spec(&plain, &agents["claude"], &env, true, true, None).unwrap();

        assert!(claude.env.contains(&cap), "{:?}", claude.env);
        assert!(resumed.env.contains(&cap), "{:?}", resumed.env);
        assert!(!codex.env.contains(&cap), "Codex has no waiter");
        assert!(!own.env.contains(&cap), "a plain session has no waiter");
    }

    #[test]
    fn has_a_resumed_worker_read_this_launchs_instructions() {
        let agents = crate::config::builtin_agents();
        let claude = &agents["claude"];
        let env = LaunchEnv::default();
        let current = semver::Version::new(2, 1, 340);
        let off = strings(&["--system-prompt-snapshot", "off"]);
        let snapshot = |spec: &PaneSpec| spec.argv.windows(2).any(|pair| pair == off.as_slice());
        let mut plain = worker(Some(HOSTED));
        plain.mode = Mode::Plain;

        let resumed = worker_spec(
            &worker(Some(HOSTED)),
            claude,
            &env,
            true,
            true,
            Some(&current),
        )
        .unwrap();
        let fresh = worker_spec(&worker(None), claude, &env, true, true, Some(&current)).unwrap();
        let own = worker_spec(&plain, claude, &env, true, true, Some(&current)).unwrap();
        let old = semver::Version::new(2, 1, 256);
        let older =
            worker_spec(&worker(Some(HOSTED)), claude, &env, true, true, Some(&old)).unwrap();

        assert!(snapshot(&resumed), "{:?}", resumed.argv);
        assert_eq!(
            &resumed.argv[3..7],
            [
                "--append-system-prompt",
                crate::adapter::WORKER_PROMPT,
                "--system-prompt-snapshot",
                "off"
            ]
        );
        assert!(
            !snapshot(&fresh),
            "a fresh start records this launch's text anyway"
        );
        assert!(
            !snapshot(&own),
            "a plain session gets no saaio instructions"
        );
        assert!(
            !snapshot(&older),
            "an unknown flag ends Claude Code at once"
        );
    }

    #[test]
    fn tells_a_stacked_worker_its_base_fresh_and_resumed() {
        let agents = crate::config::builtin_agents();
        let env = LaunchEnv {
            flow_exe: PathBuf::from("/bin/saaio"),
            ..LaunchEnv::default()
        };
        let stacked = |window: Option<&str>, session: Option<SessionId>| {
            let mut flow = codex_worker(window, session);
            if let Some(space) = &mut flow.workspace {
                space.base = Some("flow/shop-216".into());
            }
            flow
        };
        let told = "open your merge request against flow/shop-216";

        for (agent, flows) in [
            ("claude", [stacked(None, None), stacked(Some(HOSTED), None)]),
            (
                "codex",
                [stacked(None, None), stacked(Some(HOSTED), Some(session()))],
            ),
        ] {
            for flow in flows {
                let spec = worker_spec(&flow, &agents[agent], &env, true, true, None).unwrap();
                assert!(
                    spec.argv.iter().any(|arg| arg.contains(told)),
                    "{agent}: {:?}",
                    spec.argv
                );
                assert!(
                    spec.env
                        .contains(&("SAAIO_BASE".to_string(), "flow/shop-216".to_string())),
                    "{agent}: {:?}",
                    spec.env
                );
            }
        }
    }

    const SESSION: &str = "01a14000-0000-7000-8000-000000000001";

    fn session() -> SessionId {
        SessionId::parse(SESSION).unwrap()
    }

    /// The session a Claude Code worker of flow `name` runs as.
    fn own(name: &str) -> SessionId {
        SessionId::from(fixtures::flow_id(name))
    }

    fn codex_worker(window: Option<&str>, session: Option<SessionId>) -> FlowView {
        let mut flow = worker(window);
        flow.workspace.as_mut().unwrap().agent = "codex".into();
        flow.session = session.map(|id| crate::view::Session {
            id,
            transcript: None,
        });
        flow
    }

    #[test]
    fn resumes_a_codex_worker_by_the_session_it_picked_or_starts_it_again() {
        let agents = crate::config::builtin_agents();
        let codex = Agent {
            adapter: None,
            ..agents["codex"].clone()
        };
        let env = LaunchEnv::default();

        let resumed = worker_spec(
            &codex_worker(Some(HOSTED), Some(session())),
            &codex,
            &env,
            true,
            true,
            None,
        );
        assert_eq!(
            resumed.unwrap().argv,
            strings(&["codex", "resume", SESSION])
        );
        let never_ran = worker_spec(
            &codex_worker(Some(HOSTED), None),
            &codex,
            &env,
            true,
            true,
            None,
        )
        .unwrap();
        assert_eq!(
            never_ran.argv,
            strings(&["codex", "ship-feature SHOP-217 add CSV export"]),
            "a session that never had a turn starts again"
        );
        let mut plain = codex_worker(Some(HOSTED), None);
        plain.mode = Mode::Plain;
        assert_eq!(
            worker_spec(&plain, &codex, &env, true, true, None)
                .unwrap()
                .argv,
            strings(&["codex"])
        );
    }

    #[test]
    fn wires_codex_hooks_in_before_its_resume_subcommand() {
        let agents = crate::config::builtin_agents();
        let codex = &agents["codex"];
        let env = LaunchEnv {
            flow_exe: PathBuf::from("/bin/saaio"),
            ..LaunchEnv::default()
        };

        let fresh = worker_spec(&codex_worker(None, None), codex, &env, true, true, None).unwrap();
        let resumed = worker_spec(
            &codex_worker(Some(HOSTED), Some(session())),
            codex,
            &env,
            true,
            true,
            None,
        )
        .unwrap();

        let wiring = crate::adapter::Adapter::Codex.wiring(
            Path::new("/bin/saaio"),
            Some(Path::new("/repo/.saaio/worktrees/shop-217")),
            None,
        );
        for spec in [&fresh, &resumed] {
            assert_eq!(spec.argv[0], "codex");
            assert_eq!(spec.argv[1..=wiring.len()], wiring[..]);
        }
        assert_eq!(resumed.argv[wiring.len() + 1..], ["resume", SESSION]);
        let untrusted =
            worker_spec(&codex_worker(None, None), codex, &env, false, true, None).unwrap();
        assert!(
            !untrusted
                .argv
                .iter()
                .any(|arg| arg.starts_with("projects=")),
            "{:?}",
            untrusted.argv
        );
    }

    #[test]
    fn opens_agy_with_its_prompt_trust_and_the_binary_its_plugin_runs() {
        let agents = crate::config::builtin_agents();
        let agy = &agents["agy"];
        let env = LaunchEnv {
            flow_exe: PathBuf::from("/bin/saaio"),
            ..LaunchEnv::default()
        };
        let spec =
            |flow: &FlowView, kept: bool| worker_spec(flow, agy, &env, true, kept, None).unwrap();
        let trust = crate::adapter::Adapter::Agy.plain_wiring(
            Path::new("/bin/saaio"),
            Some(Path::new("/repo/.saaio/worktrees/shop-217")),
        );
        let with_trust = |rest: &[&str]| {
            let mut argv = strings(&["agy"]);
            argv.extend(trust.clone());
            argv.extend(strings(rest));
            argv
        };
        let prompt = "-i=/ship-feature SHOP-217 add CSV export";
        let ran = codex_worker(Some(HOSTED), Some(session()));
        let mut plain = codex_worker(None, None);
        plain.mode = Mode::Plain;

        let fresh = spec(&codex_worker(None, None), true);
        assert_eq!(fresh.argv, with_trust(&[prompt]));
        let resumed = spec(&ran, true);
        assert_eq!(resumed.argv, with_trust(&["--conversation", SESSION]));
        let gone = spec(&ran, false);
        assert_eq!(gone.argv, with_trust(&[prompt]), "its conversation is gone");
        assert!(gone.unresumed);
        assert!(fresh.prompted && gone.prompted && !resumed.prompted);
        let plain = spec(&plain, true);
        assert_eq!(plain.argv, with_trust(&["-i="]));
        assert!(!plain.prompted);
        for spec in [fresh, resumed, plain] {
            assert!(
                spec.env
                    .contains(&("SAAIO_EXE".to_string(), "/bin/saaio".to_string()))
            );
        }
    }

    fn scratch(window: Option<&str>) -> FlowView {
        let events = [
            Event::new(
                0,
                EventKind::Started {
                    name: "scratch".into(),
                    request: String::new(),
                    mode: Mode::Plain,
                    phases: None,
                    kind: None,
                    workflow: None,
                    prompt: None,
                    merges: true,
                },
            ),
            Event::new(
                1,
                EventKind::Workspace {
                    path: "/Users/jan/scratch".into(),
                    branch: None,
                    slot: None,
                    window: window.map(String::from),
                    agent: "claude".into(),
                    base: None,
                },
            ),
        ];
        fold::fold(fixtures::flow_id("9b1d"), &events, None, 2).unwrap()
    }

    #[test]
    fn opens_a_plain_session_in_its_folder_without_a_prompt_or_the_master() {
        let agents = crate::config::builtin_agents();
        let claude = &agents["claude"];
        let env = LaunchEnv {
            flow_exe: PathBuf::from("/bin/saaio"),
            ..LaunchEnv::default()
        };
        let wiring = crate::adapter::Adapter::ClaudeCode.plain_wiring(
            Path::new("/bin/saaio"),
            Some(Path::new("/Users/jan/scratch")),
        );

        let fresh = worker_spec(&scratch(None), claude, &env, true, true, None).unwrap();
        let mut expected = vec![claude.command[0].clone()];
        expected.extend(wiring.clone());
        expected.extend(
            plain_argv(claude, own("9b1d"), "scratch")
                .into_iter()
                .skip(1),
        );
        assert_eq!(fresh.argv, expected);
        assert!(
            !fresh.argv.iter().any(|arg| arg.contains("/ship-feature")),
            "{:?}",
            fresh.argv
        );
        assert_eq!(fresh.cwd, PathBuf::from("/Users/jan/scratch"));
        let mut env_expected = vec![(
            "SAAIO_FLOW_ID".to_string(),
            fixtures::flow_id("9b1d").to_string(),
        )];
        env_expected.extend(shared_env(&env));
        assert_eq!(
            fresh.env, env_expected,
            "no SAAIO_SLOT, SAAIO_WORKTREE or SAAIO_REPO"
        );

        let resumed = worker_spec(&scratch(Some(HOSTED)), claude, &env, true, true, None).unwrap();
        let mut expected = vec![claude.command[0].clone()];
        expected.extend(wiring);
        expected.extend(strings(&[
            "-n",
            "scratch",
            "--resume",
            &own("9b1d").to_string(),
        ]));
        assert_eq!(resumed.argv, expected);
    }

    #[test]
    fn fills_a_plain_sessions_command_without_a_prompt() {
        let agent = Agent {
            command: strings(&["claude", "-n", "{name}", "--session-id", "{id}", "{prompt}"]),
            prompt: Some("/ship-feature {request}".into()),
            adapter: None,
            resume: None,
        };

        assert_eq!(
            plain_argv(&agent, own("9b1d"), "scratch"),
            strings(&[
                "claude",
                "-n",
                "scratch",
                "--session-id",
                &own("9b1d").to_string()
            ])
        );
    }

    #[test]
    fn cannot_resume_a_worker_whose_agent_has_no_resume_template() {
        let agent = Agent {
            command: strings(&["aider"]),
            prompt: None,
            adapter: None,
            resume: None,
        };
        let env = LaunchEnv::default();

        assert!(worker_spec(&worker(None), &agent, &env, true, true, None).is_some());
        assert_eq!(
            worker_spec(&worker(Some(HOSTED)), &agent, &env, true, true, None),
            None
        );
        let mut bare = worker(None);
        bare.workspace = None;
        assert_eq!(worker_spec(&bare, &agent, &env, true, true, None), None);
    }
}

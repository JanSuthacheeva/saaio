//! Which flows need a pane and which panes to close (`Wanted`), pure

use std::collections::HashSet;

use semver::Version;

use crate::adapter::Adapter;
use crate::config::{Agent, Config};
use crate::id::{FlowId, SessionId};
use crate::launch::pane::{self, LaunchEnv, PaneSpec};
use crate::proto::PaneKey;
use crate::view::{FlowView, Workspace};

/// What the server should open and close to match the flows on the board.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Wanted {
    pub open: Vec<PaneSpec>,
    pub close: Vec<PaneKey>,
    pub failed: Vec<(PaneKey, String)>,
}

/// Why worker_spec found no command for an agent: it has no way to resume.
pub fn unopenable(name: &str) -> String {
    format!("agent {name} cannot resume a session")
}

/// What the server tells reconcile about a flow's agent: whether the person trusts a workspace's
/// repository, whether an agent's harness kept a session's conversation to resume, and an agent's
/// version, asked only for a flow that may resume.
pub struct Facts<'a> {
    pub trusted: &'a dyn Fn(&Workspace) -> bool,
    pub conversation: &'a dyn Fn(Option<Adapter>, SessionId) -> bool,
    pub version: &'a dyn Fn(&Agent) -> Option<Version>,
}

/// Opens every unfinished flow with a workspace not in known; closes worker panes whose flow is gone;
/// failed: flows it cannot build a spec for (unknown agent, no resume template), with the reason.
pub fn reconcile(
    flows: &[FlowView],
    open: &[PaneKey],
    known: &HashSet<FlowId>,
    config: &Config,
    env: &LaunchEnv,
    facts: &Facts,
) -> Wanted {
    let mut wanted = Wanted::default();
    for flow in flows {
        let Some(space) = &flow.workspace else {
            continue;
        };
        let key = PaneKey::Flow(flow.id);
        if flow.is_finished() || known.contains(&flow.id) || open.contains(&key) {
            continue;
        }
        let Some((name, agent)) = config.agent(Some(&space.agent)) else {
            wanted
                .failed
                .push((key, format!("no agent named {}", space.agent)));
            continue;
        };
        let kept = (facts.conversation)(agent.adapter, pane::resume_session(flow));
        let version = space.window.as_ref().and_then(|_| (facts.version)(agent));
        match pane::worker_spec(
            flow,
            agent,
            env,
            (facts.trusted)(space),
            kept,
            version.as_ref(),
        ) {
            Some(spec) => wanted.open.push(spec),
            None => wanted.failed.push((key, unopenable(name))),
        }
    }
    for key in open {
        if let PaneKey::Flow(id) = key
            && !flows.iter().any(|flow| flow.id == *id)
        {
            wanted.close.push(*key);
        }
    }
    wanted
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Agent, builtin_agents};
    use crate::event::{Event, EventKind};
    use crate::fixtures;
    use crate::launch::pane::HOSTED;
    use crate::view::Workspace;

    const FACTS: Facts = Facts {
        trusted: &|_| true,
        conversation: &|_, _| true,
        version: &|_| None,
    };

    fn config() -> Config {
        let mut agents = builtin_agents();
        agents.insert(
            "aider".into(),
            Agent {
                command: vec!["aider".into()],
                prompt: None,
                adapter: None,
                resume: None,
            },
        );
        let mut config = Config::default();
        config.agents = agents;
        config
    }

    fn flow(id: &str, agent: &str, window: Option<&str>, ended: bool) -> FlowView {
        let workspace = Workspace {
            window: window.map(String::from),
            ..fixtures::workspace(id, agent)
        };
        let mut events = vec![Event::new(1, workspace.into())];
        if ended {
            events.push(Event::new(2, EventKind::Ended));
        }
        fixtures::flow(id, events, 3)
    }

    fn unstarted(id: &str) -> FlowView {
        fixtures::flow(id, Vec::new(), 1)
    }

    fn keys(wanted: &Wanted) -> Vec<PaneKey> {
        wanted.open.iter().map(|spec| spec.key).collect()
    }

    fn worker(id: &str) -> PaneKey {
        PaneKey::Flow(fixtures::flow_id(id))
    }

    #[test]
    fn opens_unfinished_flows_with_a_workspace_it_has_not_opened() {
        let flows = [
            flow("new", "claude", None, false),
            flow("hosted", "claude", Some(HOSTED), false),
            flow("ended", "claude", None, true),
            unstarted("plain"),
        ];

        let wanted = reconcile(
            &flows,
            &[PaneKey::Master],
            &HashSet::new(),
            &config(),
            &LaunchEnv::default(),
            &FACTS,
        );

        assert_eq!(keys(&wanted), vec![worker("new"), worker("hosted")]);
        assert!(wanted.open[1].argv.contains(&"--resume".to_string()));
        assert_eq!(wanted.close, [] as [PaneKey; 0]);
        assert_eq!(wanted.failed, [] as [(PaneKey, String); 0]);
    }

    #[test]
    fn a_pr_open_worker_can_reopen_its_pane() {
        let mut pr = flow("pr", "claude", Some(HOSTED), false);
        pr.state = crate::view::State::Done;
        pr.merge_request = Some("https://github.com/a/b/pull/7".into());
        let wanted = reconcile(
            &[pr],
            &[],
            &HashSet::new(),
            &config(),
            &LaunchEnv::default(),
            &FACTS,
        );
        assert_eq!(keys(&wanted), vec![worker("pr")]);
    }

    #[test]
    fn leaves_alone_what_is_known_or_already_open() {
        let flows = [
            flow("seen", "claude", Some(HOSTED), false),
            flow("running", "claude", Some(HOSTED), false),
        ];
        let known = HashSet::from([fixtures::flow_id("seen")]);

        let wanted = reconcile(
            &flows,
            &[worker("running")],
            &known,
            &config(),
            &LaunchEnv::default(),
            &FACTS,
        );

        assert_eq!(wanted, Wanted::default());
    }

    #[test]
    fn closes_worker_panes_whose_flow_is_gone_but_never_the_master() {
        let flows = [flow("kept", "claude", Some(HOSTED), true)];

        let wanted = reconcile(
            &flows,
            &[PaneKey::Master, worker("kept"), worker("removed")],
            &HashSet::from([fixtures::flow_id("kept"), fixtures::flow_id("removed")]),
            &config(),
            &LaunchEnv::default(),
            &FACTS,
        );

        assert_eq!(wanted.close, vec![worker("removed")]);
        assert_eq!(wanted.open, [] as [PaneSpec; 0]);
    }

    #[test]
    fn fails_flows_with_an_unknown_agent_or_no_way_to_resume() {
        let flows = [
            flow("gone-agent", "pi", None, false),
            flow("no-resume", "aider", Some(HOSTED), false),
            flow("fresh-aider", "aider", None, false),
        ];

        let wanted = reconcile(
            &flows,
            &[],
            &HashSet::new(),
            &config(),
            &LaunchEnv::default(),
            &FACTS,
        );

        assert_eq!(keys(&wanted), vec![worker("fresh-aider")]);
        assert_eq!(
            wanted.failed,
            vec![
                (worker("gone-agent"), "no agent named pi".to_string()),
                (
                    worker("no-resume"),
                    "agent aider cannot resume a session".to_string()
                ),
            ]
        );
    }
}

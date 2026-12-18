//! What a Codex session does right now, from its hook payloads and its rollout (pure)

use serde_json::Value;

use super::{SPAWN_AGENT, subagent};
use crate::adapter::CallEdge;
use crate::adapter::calls::{Tool, doing};

/// The session's own tool call a payload begins (PreToolUse) or ends (PostToolUse); None for any
/// other payload, for a subagent's (agent_id set) and for one without the call's id.
pub fn call(payload: &Value) -> Option<CallEdge> {
    if payload.get("agent_id").is_some() {
        return None;
    }
    let id = payload["tool_use_id"].as_str()?.to_string();
    match payload["hook_event_name"].as_str()? {
        "PreToolUse" => {
            let name = payload["tool_name"].as_str()?;
            let input = &payload["tool_input"];
            let text = |key: &str| input[key].as_str().unwrap_or("").to_string();
            let (tool, target) = match name {
                "Bash" => (Tool::Shell, text("command")),
                "apply_patch" => (Tool::Edit, text("path")),
                _ if name.ends_with(SPAWN_AGENT) => (Tool::Agent, subagent(input)),
                _ => (Tool::Other(name), text("command")),
            };
            let cwd = payload["cwd"].as_str().unwrap_or("");
            Some(CallEdge::Began {
                id,
                text: doing(tool, &target, cwd),
            })
        }
        "PostToolUse" => Some(CallEdge::Ended { id }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> Value {
        let path = format!(
            "{}/src/adapter/fixtures/codex/{name}.json",
            env!("CARGO_MANIFEST_DIR")
        );
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    #[test]
    fn a_shell_call_begins_before_it_runs_and_ends_after() {
        let pre = fixture("pre_bash_skill");
        let id = pre["tool_use_id"].as_str().unwrap().to_string();

        assert_eq!(
            call(&pre),
            Some(CallEdge::Began {
                id,
                text: "running cat .agents/skills/demo-skill/SKILL.md".into()
            })
        );
        let post = fixture("post_bash");
        assert_eq!(
            call(&post),
            Some(CallEdge::Ended {
                id: post["tool_use_id"].as_str().unwrap().into()
            })
        );
    }

    #[test]
    fn a_spawned_agent_reads_as_one() {
        assert_eq!(
            call(&fixture("pre_spawn_agent")),
            Some(CallEdge::Began {
                id: "call_f4b66771c8e3414baedfc273ab49d955".into(),
                text: "agent: count_files".into()
            })
        );
    }

    #[test]
    fn a_subagents_call_and_any_other_event_are_none() {
        assert_eq!(call(&fixture("subagent_bash")), None);
        assert_eq!(call(&fixture("stop")), None);
        assert_eq!(call(&fixture("user_prompt")), None);
    }
}

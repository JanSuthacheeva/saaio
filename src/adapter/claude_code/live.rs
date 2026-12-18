//! What a Claude Code session does right now, from its hook payloads (pure)

use serde_json::Value;

use crate::adapter::CallEdge;
use crate::adapter::calls::{Tool, doing};

/// The main agent's tool call a payload begins (PreToolUse) or ends (PostToolUse, or
/// PostToolUseFailure for one that failed, which has no PostToolUse); None for any other payload,
/// for a subagent's (agent_id set) and for one without the call's id.
pub fn call(payload: &Value) -> Option<CallEdge> {
    if payload.get("agent_id").is_some() {
        return None;
    }
    let id = payload["tool_use_id"].as_str()?.to_string();
    match payload["hook_event_name"].as_str()? {
        "PreToolUse" => {
            let name = payload["tool_name"].as_str()?;
            let input = &payload["tool_input"];
            let (tool, keys): (Tool, &[&str]) = match name {
                "Bash" => (Tool::Shell, &["command"]),
                "Edit" | "Write" | "NotebookEdit" => (Tool::Edit, &["file_path", "notebook_path"]),
                "Read" => (Tool::Read, &["file_path"]),
                "Grep" | "Glob" => (Tool::Search, &["pattern"]),
                "WebFetch" | "WebSearch" => (Tool::Fetch, &["url", "query"]),
                "Agent" | "Task" => (Tool::Agent, &["description"]),
                _ => (
                    Tool::Other(name),
                    &[
                        "command",
                        "file_path",
                        "path",
                        "url",
                        "pattern",
                        "skill",
                        "description",
                    ],
                ),
            };
            let target = keys
                .iter()
                .find_map(|key| input[*key].as_str())
                .unwrap_or("");
            let cwd = payload["cwd"].as_str().unwrap_or("");
            Some(CallEdge::Began {
                id,
                text: doing(tool, target, cwd),
            })
        }
        "PostToolUse" | "PostToolUseFailure" => Some(CallEdge::Ended { id }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> Value {
        let path = format!(
            "{}/src/adapter/fixtures/claude-code/{name}.json",
            env!("CARGO_MANIFEST_DIR")
        );
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    fn began(id: &str, text: &str) -> CallEdge {
        CallEdge::Began {
            id: id.into(),
            text: text.into(),
        }
    }

    #[test]
    fn a_tool_call_begins_before_it_runs_and_ends_after() {
        assert_eq!(
            call(&fixture("pre_write")),
            Some(began(
                "toolu_01QcJGBeKRLcoisf4eQ4hAqn",
                "editing /private/tmp/fe2e/probe/repo/x.txt"
            ))
        );
        assert_eq!(
            call(&fixture("post_write")),
            Some(CallEdge::Ended {
                id: "toolu_01QcJGBeKRLcoisf4eQ4hAqn".into()
            })
        );
    }

    #[test]
    fn a_tool_call_that_failed_ends_too() {
        let mut failed = fixture("post_write");
        failed["hook_event_name"] = "PostToolUseFailure".into();

        assert_eq!(
            call(&failed),
            Some(CallEdge::Ended {
                id: "toolu_01QcJGBeKRLcoisf4eQ4hAqn".into()
            })
        );
    }

    #[test]
    fn words_each_kind_of_tool() {
        let pre = |tool: &str, input: Value| {
            let mut payload = fixture("pre_write");
            payload["tool_name"] = tool.into();
            payload["tool_input"] = input;
            payload["tool_use_id"] = "t".into();
            match call(&payload) {
                Some(CallEdge::Began { text, .. }) => text,
                other => panic!("{other:?}"),
            }
        };
        let json = |text: &str| serde_json::from_str::<Value>(text).unwrap();

        assert_eq!(
            pre("Bash", json(r#"{"command":"cargo test"}"#)),
            "running cargo test"
        );
        assert_eq!(
            pre("Edit", json(r#"{"file_path":"/repo/src/a.rs"}"#)),
            "editing src/a.rs"
        );
        assert_eq!(pre("Read", json(r#"{"file_path":"/repo/b"}"#)), "reading b");
        assert_eq!(
            pre("Grep", json(r#"{"pattern":"fn main"}"#)),
            "searching fn main"
        );
        assert_eq!(
            pre("WebSearch", json(r#"{"query":"rust"}"#)),
            "fetching rust"
        );
        assert_eq!(pre("Skill", json(r#"{"skill":"commit"}"#)), "Skill(commit)");
        assert_eq!(pre("TodoWrite", json("{}")), "TodoWrite");
        assert_eq!(
            call(&fixture("pre_agent")),
            Some(began(
                "toolu_01ArstpGMTj5gYEXA",
                "agent: Review the changes"
            ))
        );
    }

    #[test]
    fn a_subagents_call_and_any_other_event_are_none() {
        assert_eq!(call(&fixture("subagent_bash")), None);
        assert_eq!(call(&fixture("stop")), None);
        assert_eq!(call(&fixture("user_prompt")), None);
        let mut nameless = fixture("pre_write");
        nameless.as_object_mut().unwrap().remove("tool_use_id");
        assert_eq!(call(&nameless), None, "no id, no call");
    }
}

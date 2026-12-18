//! What an agy session does right now, from its hook payloads and its transcript (pure)

use serde_json::Value;

use super::{READ, SHELL, SUBAGENT, WRITES, event, of_subagent, subagent};
use crate::adapter::CallEdge;
use crate::adapter::calls::{Tool, doing};

/// The conversation's own tool call a payload begins (PreToolUse) or ends (PostToolUse); None for
/// any other payload, for a subagent's and for one without the call's id.
pub fn call(payload: &Value) -> Option<CallEdge> {
    if of_subagent(payload) {
        return None;
    }
    let id = payload["toolCall"]["id"].as_str()?.to_string();
    match event(payload) {
        "PreToolUse" => {
            let name = payload["toolCall"]["name"].as_str()?;
            let args = &payload["toolCall"]["args"];
            let text = |key: &str| args[key].as_str().unwrap_or("").to_string();
            let (tool, target) = match name {
                SHELL => (Tool::Shell, text("CommandLine")),
                READ => (Tool::Read, text("Path")),
                SUBAGENT => (Tool::Agent, subagent(args)),
                _ if WRITES.contains(&name) => (Tool::Edit, text("Path")),
                _ => (Tool::Other(name), text("Path")),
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
            "{}/src/adapter/fixtures/agy/{name}.json",
            env!("CARGO_MANIFEST_DIR")
        );
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    fn began(name: &str) -> String {
        match call(&fixture(name)) {
            Some(CallEdge::Began { text, .. }) => text,
            other => panic!("{name}: {other:?}"),
        }
    }

    #[test]
    fn a_command_begins_before_it_runs_and_ends_after() {
        assert_eq!(
            call(&fixture("pre_run_command")),
            Some(CallEdge::Began {
                id: "call_13664184123571323907".into(),
                text: "running echo exit1".into()
            })
        );
        let post = fixture("post_run_command");
        assert_eq!(
            call(&post),
            Some(CallEdge::Ended {
                id: post["toolCall"]["id"].as_str().unwrap().into()
            })
        );
    }

    #[test]
    fn words_a_write_a_subagent_and_a_question() {
        let write = fixture("pre_write_file");
        let path = write["toolCall"]["args"]["Path"].as_str().unwrap();
        let path = path.strip_prefix("/work/shop/").unwrap_or(path);

        assert_eq!(began("pre_write_file"), format!("editing {path}"));
        assert!(began("pre_invoke_subagent").starts_with("agent: "));
        assert_eq!(began("pre_ask_question"), "ask_question");
    }

    #[test]
    fn a_subagents_call_and_any_other_event_are_none() {
        assert_eq!(call(&fixture("subagent_pre_read_file")), None);
        assert_eq!(call(&fixture("stop")), None);
        assert_eq!(call(&fixture("pre_invocation")), None);
    }
}

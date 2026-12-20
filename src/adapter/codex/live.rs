//! What a Codex session does right now, from its hook payloads and its rollout (pure)

use std::path::Path;

use serde_json::Value;

use super::{SPAWN_AGENT, subagent};
use crate::adapter::calls::{Tool, doing};
use crate::adapter::{CallEdge, LineReader};
use crate::live::Context;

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

/// The session's context use as its rollout (transcript_path) stands: the tokens of its last
/// response (last_token_usage.total_tokens) of the model's window, both from the last
/// token_count line. None for a subagent's payload, one that names no rollout, and before the
/// first response.
pub fn context(payload: &Value, last_line: &LineReader, now: u64) -> Option<Context> {
    if payload.get("agent_id").is_some() {
        return None;
    }
    let rollout = payload["transcript_path"].as_str()?;
    let line = last_line(Path::new(rollout), &|line| usage(line).is_some())?;
    let (tokens, window) = usage(&line)?;
    Context::of(tokens, window, now)
}

/// The tokens and the window a rollout's token_count line names; None for any other line and
/// for one without them.
fn usage(line: &str) -> Option<(u64, u64)> {
    if !line.contains("\"token_count\"") {
        return None;
    }
    let line: Value = serde_json::from_str(line).ok()?;
    let payload = &line["payload"];
    if line["type"] != "event_msg" || payload["type"] != "token_count" {
        return None;
    }
    let info = &payload["info"];
    Some((
        info["last_token_usage"]["total_tokens"].as_u64()?,
        info["model_context_window"].as_u64()?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapter::LineMatch;
    use crate::tail;

    /// A reader of the recorded rollout `name`, whatever file it is asked for.
    fn rollout(name: &'static str) -> impl Fn(&Path, &LineMatch) -> Option<String> {
        move |_, matches| {
            let file = format!(
                "{}/src/adapter/fixtures/codex/{name}.jsonl",
                env!("CARGO_MANIFEST_DIR")
            );
            tail::last_line(Path::new(&file), matches, tail::CHUNK).unwrap()
        }
    }

    #[test]
    fn reads_the_context_use_from_the_rollouts_last_token_count() {
        assert_eq!(
            context(&fixture("post_bash"), &rollout("rollout_token_count"), 9),
            Some(Context {
                percent: 27,
                tokens: 71_010,
                at: 9,
                exact: false,
            })
        );
    }

    #[test]
    fn knows_no_context_use_before_the_first_response_or_for_a_subagent() {
        assert_eq!(
            context(&fixture("post_bash"), &rollout("rollout_turn_ok"), 9),
            None
        );
        assert_eq!(
            context(
                &fixture("subagent_bash"),
                &rollout("rollout_token_count"),
                9
            ),
            None
        );
        let mut nowhere = fixture("post_bash");
        nowhere.as_object_mut().unwrap().remove("transcript_path");
        assert_eq!(context(&nowhere, &rollout("rollout_token_count"), 9), None);
    }

    #[test]
    fn a_token_count_without_its_numbers_is_no_usage() {
        let line = r#"{"type":"event_msg","payload":{"type":"token_count","info":null}}"#;

        assert_eq!(usage(line), None);
        assert_eq!(usage(r#"{"type":"x","text":"\"token_count\""}"#), None);
        assert_eq!(usage("\"token_count\" {"), None);
    }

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

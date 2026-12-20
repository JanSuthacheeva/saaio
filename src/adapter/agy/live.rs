//! What an agy session does right now, from its hook payloads and its transcript (pure)

use serde_json::Value;

use super::{
    READ, RESPONSE, SHELL, SUBAGENT, WRITES, event, last_step, of_subagent, step_of, subagent,
};
use crate::adapter::{CallEdge, LineReader};
use crate::live::Context;

/// Where agy summarises a conversation by itself: its checkpointer's max_token_limit, the default
/// in agy 1.6.0's binary. Nothing agy writes names it or the model's window.
const CHECKPOINT_AT: u64 = 256_000;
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

/// The conversation's context use as its transcript stands: the tokens its last response read
/// (input_tokens and cache_read_tokens) of CHECKPOINT_AT. None for a subagent's payload and
/// before the first response.
pub fn context(payload: &Value, last_line: &LineReader, now: u64) -> Option<Context> {
    if of_subagent(payload) {
        return None;
    }
    let step = last_step(payload, last_line, &|line| tokens(line).is_some())?;
    let fresh = step["input_tokens"].as_u64()?;
    let cached = step["cache_read_tokens"].as_u64().unwrap_or(0);
    Context::of(fresh.saturating_add(cached), CHECKPOINT_AT, now)
}

/// The tokens a transcript's response line read anew; None for any other line.
fn tokens(line: &str) -> Option<u64> {
    step_of(line, &[RESPONSE])?["input_tokens"].as_u64()
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::adapter::LineMatch;
    use crate::tail;

    /// A reader of the recorded transcript `name`, whatever file it is asked for.
    fn transcript(name: &'static str) -> impl Fn(&Path, &LineMatch) -> Option<String> {
        move |_, matches| {
            let file = format!(
                "{}/src/adapter/fixtures/agy/{name}.jsonl",
                env!("CARGO_MANIFEST_DIR")
            );
            tail::last_line(Path::new(&file), matches, tail::CHUNK).unwrap()
        }
    }

    #[test]
    fn reads_the_context_use_from_the_transcripts_last_response() {
        assert_eq!(
            context(
                &fixture("post_run_command"),
                &transcript("transcript_tools"),
                9
            ),
            Some(Context {
                percent: 4,
                tokens: 2_376 + 9_963,
                at: 9,
                exact: false,
            })
        );
    }

    #[test]
    fn knows_no_context_use_before_the_first_response_or_for_a_subagent() {
        assert_eq!(
            context(
                &fixture("pre_invocation"),
                &transcript("transcript_typed"),
                9
            ),
            None
        );
        assert_eq!(
            context(
                &fixture("subagent_pre_read_file"),
                &transcript("transcript_tools"),
                9
            ),
            None
        );
    }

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

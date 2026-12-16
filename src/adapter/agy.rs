//! Antigravity CLI's (agy's) hook events -> flow events, and the replies it reads (pure)

use serde_json::Value;

use crate::adapter::LineReader;
use crate::event::EventKind;
use crate::id::SessionId;
use crate::workflow::Workflow;

/// The shell tool.
const SHELL: &str = "run_command";
/// The tool that asks the user.
const ASK: &str = "ask_question";

/// The flow events one agy hook payload means: first the session it runs in, then what it did.
/// A subagent runs every hook itself; its payloads say nothing about the worker.
pub fn translate(payload: &Value, _workflow: &Workflow, _last_line: &LineReader) -> Vec<EventKind> {
    if of_subagent(payload) {
        return Vec::new();
    }
    session(payload).into_iter().collect()
}

/// The payload is the hook before a tool call, a subagent's included: its tools wait like the
/// worker's.
pub fn before_tool(payload: &Value) -> bool {
    event(payload) == "PreToolUse"
}

/// The shell line of a run_command call before it runs.
pub fn command(payload: &Value) -> Option<&str> {
    if !before_tool(payload) || payload["toolCall"]["name"] != SHELL {
        return None;
    }
    payload["toolCall"]["args"]["CommandLine"].as_str()
}

/// The payload is an ask_question call before it runs.
pub fn asks(payload: &Value) -> bool {
    before_tool(payload) && payload["toolCall"]["name"] == ASK
}

/// The hook event a payload names.
fn event(payload: &Value) -> &str {
    payload["hookEventName"].as_str().unwrap_or("")
}

/// True for a payload of a subagent: its conversation is not the root one.
fn of_subagent(payload: &Value) -> bool {
    payload["rootConversationId"]
        .as_str()
        .is_some_and(|root| payload["conversationId"] != root)
}

/// The session a payload names: agy's conversation id and its transcript; none when the id is no
/// UUID, since a resume passes it to agy as an argument.
fn session(payload: &Value) -> Option<EventKind> {
    let id = SessionId::parse(payload["conversationId"].as_str()?).ok()?;
    Some(EventKind::Session {
        id,
        transcript: payload["transcriptPath"].as_str().map(String::from),
    })
}

#[cfg(test)]
mod tests;

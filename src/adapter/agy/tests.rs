//! Tests of `agy`: recorded payloads as flow events, turns and replies

use std::path::Path;

use super::*;
use crate::adapter::LineMatch;
use crate::id::SessionId;
use crate::tail;

fn fixture_path(name: &str) -> String {
    format!(
        "{}/src/adapter/fixtures/agy/{name}",
        env!("CARGO_MANIFEST_DIR")
    )
}

fn fixture(name: &str) -> Value {
    let text = std::fs::read_to_string(fixture_path(&format!("{name}.json"))).unwrap();
    serde_json::from_str(&text).unwrap()
}

fn phases() -> Workflow {
    Workflow::of(&[("plan", &["demo-plan"]), ("implement", &["implement-plan"])])
}

/// A reader of the recorded transcript `name`, whatever file it is asked for.
fn transcript(name: &str) -> impl Fn(&Path, &LineMatch) -> Option<String> {
    let file = fixture_path(&format!("{name}.jsonl"));
    move |_, matches| tail::last_line(Path::new(&file), matches, tail::CHUNK).unwrap()
}

/// A reader of a transcript that cannot be read.
fn unreadable(_: &Path, _: &LineMatch) -> Option<String> {
    None
}

/// The session of the recorded conversation whose id ends in `last`.
fn session_of(last: u8) -> EventKind {
    let id = format!("0a910000-0000-4000-8000-00000000000{last}");
    EventKind::Session {
        id: SessionId::parse(&id).unwrap(),
        transcript: Some(format!(
            "/Users/jan/.gemini/antigravity-cli/brain/{id}/.system_generated/logs/\
transcript_full.jsonl"
        )),
    }
}

/// `kinds` after the session of the conversation ending in `last`, which every payload names.
fn after_session(last: u8, kinds: Vec<EventKind>) -> Vec<EventKind> {
    std::iter::once(session_of(last)).chain(kinds).collect()
}

#[test]
fn every_payload_of_the_conversation_names_its_session() {
    for name in ["session_start", "post_invocation", "pre_invocation_next"] {
        let kinds = translate(&fixture(name), &phases(), &unreadable);

        assert_eq!(kinds.len(), 1, "{name}");
        assert!(matches!(kinds[0], EventKind::Session { .. }), "{name}");
    }
    assert_eq!(
        translate(&fixture("session_start"), &phases(), &unreadable),
        after_session(6, vec![])
    );
}

#[test]
fn a_conversation_id_that_is_no_uuid_names_no_session() {
    let mut payload = fixture("session_start");
    payload["conversationId"] = "../../etc".into();
    payload["rootConversationId"] = "../../etc".into();

    assert_eq!(translate(&payload, &phases(), &unreadable), vec![]);
}

#[test]
fn a_subagents_payloads_change_nothing() {
    for name in [
        "subagent_session_start",
        "subagent_pre_invocation",
        "subagent_pre_read_file",
        "subagent_post_read_file",
        "subagent_stop",
    ] {
        let payload = fixture(name);

        assert!(of_subagent(&payload), "{name}");
        assert_eq!(
            translate(&payload, &phases(), &transcript("transcript_answer")),
            vec![],
            "{name}"
        );
    }
    assert!(!of_subagent(&fixture("stop")));
}

#[test]
fn knows_the_hook_before_a_tool_call_a_subagents_included() {
    assert!(before_tool(&fixture("pre_run_command")));
    assert!(before_tool(&fixture("subagent_pre_read_file")));
    for other in [
        "post_run_command",
        "pre_invocation",
        "stop",
        "session_start",
    ] {
        assert!(!before_tool(&fixture(other)), "{other}");
    }
}

#[test]
fn reads_the_shell_line_of_a_run_command_before_it_runs() {
    assert_eq!(command(&fixture("pre_run_command")), Some("echo exit1"));
    assert_eq!(
        command(&fixture("pre_run_command_background")),
        Some("sleep 45")
    );
    assert_eq!(command(&fixture("post_run_command")), None);
    assert_eq!(command(&fixture("pre_write_file")), None);
}

#[test]
fn only_ask_question_before_it_runs_asks() {
    assert!(asks(&fixture("pre_ask_question")));
    assert!(!asks(&fixture("post_ask_question")));
    assert!(!asks(&fixture("pre_run_command")));
}

//! Tests of `agy`: recorded payloads as flow events, turns and replies

use std::path::Path;

use super::*;
use crate::adapter::LineMatch;
use crate::id::SessionId;
use crate::tail;
use crate::workflow::Phase;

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
    for name in [
        "session_start",
        "post_invocation",
        "pre_invocation_next",
        "pre_invocation_continued",
        "pre_run_command",
        "pre_write_file",
    ] {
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

#[test]
fn a_typed_prompt_begins_work() {
    assert_eq!(
        translate(
            &fixture("pre_invocation"),
            &phases(),
            &transcript("transcript_typed")
        ),
        after_session(6, vec![EventKind::Working, EventKind::Prompted])
    );
    assert_eq!(
        translate(
            &fixture("pre_invocation_second"),
            &phases(),
            &transcript("transcript_typed_second")
        ),
        after_session(6, vec![EventKind::Working, EventKind::Prompted]),
        "typed after an earlier answer"
    );
}

#[test]
fn a_prompt_that_starts_with_a_phase_skill_starts_its_phase() {
    let plan = EventKind::Phase {
        phase: Phase::of("plan"),
    };

    assert_eq!(
        translate(
            &fixture("pre_invocation_skill"),
            &phases(),
            &transcript("transcript_typed")
        ),
        after_session(1, vec![EventKind::Working, EventKind::Prompted, plan])
    );
    let mut other = fixture("pre_invocation_skill");
    other["lastUserInput"] = "/skills reload".into();
    assert_eq!(
        translate(&other, &phases(), &transcript("transcript_typed")),
        after_session(1, vec![EventKind::Working, EventKind::Prompted])
    );
}

#[test]
fn a_wake_up_begins_work_without_a_prompt() {
    assert_eq!(
        translate(
            &fixture("pre_invocation_wake"),
            &phases(),
            &transcript("transcript_background")
        ),
        after_session(5, vec![EventKind::Working]),
        "a background command ended"
    );
    assert_eq!(
        translate(
            &fixture("pre_invocation_subagent_back"),
            &phases(),
            &transcript("transcript_subagent_out")
        ),
        after_session(2, vec![EventKind::Working]),
        "a subagent reported"
    );
    assert_eq!(
        translate(
            &fixture("pre_invocation_skill"),
            &phases(),
            &transcript("transcript_background")
        ),
        after_session(1, vec![EventKind::Working]),
        "the old prompt's skill starts no phase again"
    );
}

#[test]
fn a_turn_whose_transcript_cannot_be_read_counts_as_typed() {
    assert_eq!(
        translate(&fixture("pre_invocation_wake"), &phases(), &unreadable),
        after_session(5, vec![EventKind::Working, EventKind::Prompted])
    );
    let mut nameless = fixture("pre_invocation");
    nameless.as_object_mut().unwrap().remove("transcriptPath");
    let kinds = translate(&nameless, &phases(), &transcript("transcript_answer"));
    assert_eq!(kinds[1..], [EventKind::Working, EventKind::Prompted]);
}

#[test]
fn the_models_later_steps_begin_nothing() {
    for name in ["pre_invocation_next", "pre_invocation_continued"] {
        let kinds = translate(&fixture(name), &phases(), &transcript("transcript_typed"));

        assert_eq!(kinds.len(), 1, "{name}");
    }
}

#[test]
fn reading_a_phase_skill_starts_its_phase() {
    let plan = EventKind::Phase {
        phase: Phase::of("plan"),
    };

    assert_eq!(
        translate(&fixture("pre_read_skill"), &phases(), &unreadable),
        after_session(1, vec![plan])
    );
    for path in [
        "/work/shop/.agents/skills/other/SKILL.md",
        "/work/shop/.agents/skills/demo-plan/notes.md",
        "/work/shop/demo-plan",
        "SKILL.md",
    ] {
        let mut payload = fixture("pre_read_skill");
        payload["toolCall"]["args"]["Path"] = path.into();
        assert_eq!(
            translate(&payload, &phases(), &unreadable),
            after_session(1, vec![]),
            "{path}"
        );
    }
}

#[test]
fn ask_question_waits_on_its_questions_and_options() {
    let choice = |label: &str| Choice {
        label: label.to_string(),
        description: String::new(),
    };

    assert_eq!(
        translate(&fixture("pre_ask_question"), &phases(), &unreadable),
        after_session(
            1,
            vec![EventKind::Waiting {
                question: "Red or blue?".to_string(),
                questions: vec![Question {
                    header: String::new(),
                    question: "Red or blue?".to_string(),
                    options: vec![choice("Red"), choice("Blue")],
                    multi_select: false,
                }],
                permission: false,
            }]
        )
    );
    assert_eq!(
        translate(&fixture("post_ask_question"), &phases(), &unreadable),
        after_session(1, vec![EventKind::Working]),
        "answered"
    );
}

#[test]
fn ask_question_keeps_every_question_and_leaves_a_malformed_one_out() {
    let mut payload = fixture("pre_ask_question");
    payload["toolCall"]["args"]["questions"] = serde_json::json!([
        { "question": "Which?", "options": ["A", "B"], "is_multi_select": true },
        { "options": ["no question"] },
        { "question": "Sure?" },
    ]);

    let kinds = translate(&payload, &phases(), &unreadable);

    let EventKind::Waiting {
        question,
        questions,
        ..
    } = &kinds[1]
    else {
        panic!("{kinds:?}");
    };
    assert_eq!(question, "Which?");
    assert_eq!(questions.len(), 2);
    assert!(questions[0].multi_select);
    assert_eq!(questions[1].question, "Sure?");
    assert!(questions[1].options.is_empty());

    payload["toolCall"]["args"] = serde_json::json!({});
    assert_eq!(
        translate(&payload, &phases(), &unreadable),
        after_session(1, vec![])
    );
}

#[test]
fn invoking_a_subagent_delegates_to_its_role() {
    assert_eq!(
        translate(&fixture("pre_invoke_subagent"), &phases(), &unreadable),
        after_session(
            2,
            vec![EventKind::Delegated {
                description: "File Reader".to_string()
            }]
        )
    );
    assert_eq!(
        translate(&fixture("post_invoke_subagent"), &phases(), &unreadable),
        after_session(2, vec![]),
        "the subagent still runs"
    );
    let described = |args: Value| {
        let mut payload = fixture("pre_invoke_subagent");
        payload["toolCall"]["args"] = args;
        match translate(&payload, &phases(), &unreadable).pop() {
            Some(EventKind::Delegated { description }) => description,
            other => panic!("{other:?}"),
        }
    };
    assert_eq!(
        described(serde_json::json!({ "Role": "", "TypeName": "research" })),
        "research"
    );
    assert_eq!(described(serde_json::json!({})), "a subagent");
    assert_eq!(
        described(serde_json::json!({ "Role": "r".repeat(300) })).len(),
        crate::adapter::REPORT_TEXT_LIMIT
    );
}

#[test]
fn a_finished_tool_call_means_work() {
    assert_eq!(
        translate(&fixture("post_run_command"), &phases(), &unreadable),
        after_session(4, vec![EventKind::Working])
    );
    assert_eq!(
        translate(
            &fixture("post_run_command_background"),
            &phases(),
            &unreadable
        ),
        after_session(5, vec![EventKind::Working]),
        "a background command's end"
    );
}

#[test]
fn a_run_command_that_created_a_merge_request_reports_it() {
    assert_eq!(
        translate(
            &fixture("post_run_command_merge_request"),
            &phases(),
            &unreadable
        ),
        after_session(
            4,
            vec![
                EventKind::Working,
                EventKind::MergeRequest {
                    url: "https://github.com/probe/repo/pull/7".to_string()
                }
            ]
        )
    );
}

#[test]
fn the_write_tools_report_the_file_they_edited() {
    for name in ["post_write_file", "post_edit_file", "post_edit_file_edits"] {
        assert_eq!(
            translate(&fixture(name), &phases(), &unreadable),
            after_session(
                2,
                vec![
                    EventKind::Working,
                    EventKind::Edited {
                        path: "/work/shop/a.txt".to_string()
                    }
                ]
            ),
            "{name}"
        );
    }
    assert_eq!(
        translate(&fixture("pre_write_file"), &phases(), &unreadable),
        after_session(2, vec![]),
        "nothing is written yet"
    );
}

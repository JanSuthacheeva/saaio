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

/// A reader of a transcript with these lines.
fn lines(text: String) -> impl Fn(&Path, &LineMatch) -> Option<String> {
    move |_, matches| {
        text.lines()
            .rev()
            .find(|line| matches(line))
            .map(str::to_string)
    }
}

/// The recorded transcript `name` with `line` after it.
fn transcript_then(name: &str, line: &Value) -> String {
    let text = std::fs::read_to_string(fixture_path(&format!("{name}.jsonl"))).unwrap();
    format!("{}\n{line}\n", text.trim_end())
}

fn idle(note: &str) -> EventKind {
    EventKind::Idle {
        note: note.to_string(),
    }
}

fn answer_of(text: &str) -> EventKind {
    EventKind::Answer {
        text: text.to_string(),
    }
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
    assert_eq!(questions[1].options, vec![]);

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

#[test]
fn a_stop_reads_its_answer_from_the_transcript_and_ends_the_turn() {
    let payload = fixture("stop");
    let reader = transcript("transcript_answer");

    assert_eq!(
        translate(&payload, &phases(), &reader),
        after_session(6, vec![answer_of("A"), idle("A")])
    );
    assert_eq!(turn(&payload, &reader), Some(Turn::Ended));
}

#[test]
fn a_stop_reads_the_transcript_its_payload_names() {
    let payload = fixture("stop");
    let asked = std::cell::RefCell::new(Vec::new());
    let reader = |file: &Path, _: &LineMatch| {
        asked.borrow_mut().push(file.to_path_buf());
        None
    };

    translate(&payload, &phases(), &reader);

    assert_eq!(
        asked.borrow().as_slice(),
        [Path::new(payload["transcriptPath"].as_str().unwrap())]
    );
}

#[test]
fn an_answer_that_asks_waits_for_the_person() {
    let asks =
        serde_json::json!({ "type": "PLANNER_RESPONSE", "content": "Done.\n\nShall I go on?\n" });
    let reader = lines(transcript_then("transcript_answer", &asks));

    assert_eq!(
        translate(&fixture("stop"), &phases(), &reader),
        after_session(
            6,
            vec![
                answer_of("Done.\n\nShall I go on?"),
                EventKind::waiting("Shall I go on?")
            ]
        )
    );
}

#[test]
fn a_question_followed_by_its_options_waits_for_the_person() {
    let text = "Which of these would you like me to do?\n\n\
                1. Count the fuzz targets in `.fuzz/fuzz_targets`\n\
                2. Count the files in `src/adapter`";

    assert_eq!(
        translate(
            &fixture("stop"),
            &phases(),
            &transcript("transcript_question_list")
        ),
        after_session(
            6,
            vec![
                answer_of(text),
                EventKind::waiting("Which of these would you like me to do?")
            ]
        )
    );
}

#[test]
fn a_stop_a_hook_continued_ends_its_turn_like_any_other() {
    let payload = fixture("stop_continued");
    let reader = transcript("transcript_answer");

    assert_eq!(
        translate(&payload, &phases(), &reader),
        after_session(1, vec![answer_of("A"), idle("A")])
    );
    assert_eq!(turn(&payload, &reader), Some(Turn::Ended));
}

#[test]
fn a_busy_stop_with_a_subagent_out_is_delegated_and_ends_no_turn() {
    let payload = fixture("stop_subagent_out");
    let reader = transcript("transcript_subagent_out");

    assert_eq!(
        translate(&payload, &phases(), &reader),
        after_session(
            2,
            vec![
                answer_of("I am waiting for the subagent to read `a.txt` and report its contents."),
                EventKind::Delegated {
                    description: "File Reader".to_string()
                }
            ]
        )
    );
    assert_eq!(turn(&payload, &reader), None);
}

#[test]
fn a_busy_stop_that_asks_the_person_waits_and_ends_the_turn() {
    let payload = fixture("stop_subagent_out");
    let asks = serde_json::json!({ "type": "PLANNER_RESPONSE", "content": "Which file next?" });
    let reader = lines(transcript_then("transcript_subagent_out", &asks));

    assert_eq!(
        translate(&payload, &phases(), &reader),
        after_session(
            2,
            vec![
                answer_of("Which file next?"),
                EventKind::waiting("Which file next?")
            ]
        )
    );
    assert_eq!(turn(&payload, &reader), Some(Turn::Ended));
}

#[test]
fn a_stop_after_the_subagent_reported_ends_the_turn() {
    let reader = transcript("transcript_subagent_back");
    let recorded = fixture("stop_subagent_back");
    let mut busy = recorded.clone();
    busy["fullyIdle"] = false.into();

    for payload in [recorded, busy] {
        assert_eq!(
            translate(&payload, &phases(), &reader),
            after_session(2, vec![answer_of("FINISHED"), idle("FINISHED")]),
            "fullyIdle {}",
            payload["fullyIdle"]
        );
        assert_eq!(turn(&payload, &reader), Some(Turn::Ended));
    }
}

#[test]
fn a_busy_stop_with_only_a_background_command_ends_the_turn() {
    let payload = fixture("stop_background");
    let reader = transcript("transcript_background");

    assert_eq!(payload["fullyIdle"], false);
    assert_eq!(
        translate(&payload, &phases(), &reader),
        after_session(5, vec![answer_of("STARTED"), idle("STARTED")])
    );
    assert_eq!(turn(&payload, &reader), Some(Turn::Ended));

    let after = fixture("stop_after_background");
    let reader = transcript("transcript_after_background");
    let said = "The background command `sleep 45` (`task-2`) finished after 45s with exit code 0.";
    assert_eq!(translate(&after, &phases(), &reader)[1], answer_of(said));
    assert_eq!(turn(&after, &reader), Some(Turn::Ended));
}

#[test]
fn a_subagent_that_failed_said_nothing_or_was_stopped_is_no_longer_out() {
    let mut busy = fixture("stop_subagent_back");
    busy["fullyIdle"] = false.into();
    for end in [
        "transcript_subagent_failed",
        "transcript_subagent_silent",
        "transcript_subagent_killed",
    ] {
        let reader = transcript(end);

        assert_eq!(turn(&busy, &reader), Some(Turn::Ended), "{end}");
        assert!(
            !translate(&busy, &phases(), &reader)
                .iter()
                .any(|kind| matches!(kind, EventKind::Delegated { .. })),
            "{end}"
        );
    }
}

#[test]
fn a_background_commands_end_is_no_subagents_message() {
    let recorded =
        std::fs::read_to_string(fixture_path("transcript_after_background.jsonl")).unwrap();
    let ended = recorded
        .lines()
        .find(|line| line.contains("/task-2 priority="));
    let notice = serde_json::from_str(ended.unwrap()).unwrap();
    let payload = fixture("stop_subagent_out");
    let reader = lines(transcript_then("transcript_subagent_out", &notice));

    assert_eq!(turn(&payload, &reader), None, "the subagent is still out");
}

#[test]
fn a_notice_of_the_system_itself_is_no_subagents_message() {
    let notice = serde_json::json!({
        "type": "SYSTEM_MESSAGE",
        "content": "<SYSTEM_MESSAGE>\n[Message] timestamp=2026-12-15T23:11:30Z sender=system \
    priority=MESSAGE_PRIORITY_HIGH content=context was compacted\n</SYSTEM_MESSAGE>",
    });
    let payload = fixture("stop_subagent_out");
    let reader = lines(transcript_then("transcript_subagent_out", &notice));

    assert_eq!(turn(&payload, &reader), None, "the subagent is still out");
}

#[test]
fn a_stop_that_ended_on_an_error_blocks_on_it_and_ends_the_turn() {
    let payload = fixture("stop_error");
    let blocked = EventKind::Blocked {
        reason: "turn failed: generating and executing: request failed: Post \
    \"https://daily-cloudcode-pa.googleapis.com/v1internal:streamGenerateContent?alt=sse\": Forbidden"
            .to_string(),
    };

    for reader in [&transcript("transcript_error") as &LineReader, &unreadable] {
        assert_eq!(
            translate(&payload, &phases(), reader),
            after_session(7, vec![blocked.clone()])
        );
    }
    assert_eq!(
        translate(&payload, &phases(), &transcript("transcript_answer"))[1..],
        [answer_of("A"), blocked],
        "what it said before it failed"
    );
    assert_eq!(turn(&payload, &unreadable), Some(Turn::Ended));

    let mut busy = fixture("stop_subagent_out");
    busy["terminationReason"] = "ERROR".into();
    let reader = transcript("transcript_subagent_out");
    assert_eq!(
        translate(&busy, &phases(), &reader).pop(),
        Some(EventKind::Blocked {
            reason: "turn failed: unknown".to_string()
        }),
        "no error text, a subagent out"
    );
    assert_eq!(turn(&busy, &reader), Some(Turn::Ended));
}

#[test]
fn a_stop_whose_transcript_cannot_be_read_ends_the_turn_without_an_answer() {
    for name in ["stop", "stop_subagent_out", "stop_background"] {
        let payload = fixture(name);

        let kinds = translate(&payload, &phases(), &unreadable);

        assert_eq!(kinds[1..], [idle("turn ended")], "{name}");
        assert_eq!(turn(&payload, &unreadable), Some(Turn::Ended), "{name}");
    }
    let garbage = lines("not json\n{\"type\":\"PLANNER_RESPONSE\"}\n".to_string());
    assert_eq!(
        translate(&fixture("stop"), &phases(), &garbage)[1..],
        [idle("turn ended")]
    );
}

#[test]
fn a_prompt_with_no_response_yet_is_no_answer() {
    let kinds = translate(&fixture("stop"), &phases(), &transcript("transcript_typed"));

    assert_eq!(kinds[1..], [idle("turn ended")]);
}

#[test]
fn only_the_models_first_step_begins_a_turn() {
    let reader = transcript("transcript_typed");

    assert_eq!(turn(&fixture("pre_invocation"), &reader), Some(Turn::Began));
    assert_eq!(
        turn(&fixture("pre_invocation_wake"), &reader),
        Some(Turn::Began)
    );
    for name in [
        "pre_invocation_next",
        "pre_invocation_continued",
        "post_invocation",
        "session_start",
        "pre_run_command",
        "post_run_command",
        "subagent_pre_invocation",
        "subagent_stop",
    ] {
        assert_eq!(turn(&fixture(name), &reader), None, "{name}");
    }
}

#[test]
fn only_the_conversations_own_session_start_takes_instructions() {
    assert!(takes_instructions(&fixture("session_start")));
    assert!(!takes_instructions(&fixture("subagent_session_start")));
    assert!(!takes_instructions(&fixture("pre_invocation")));
}

#[test]
fn every_reply_is_one_line_of_json_with_agys_keys() {
    let parsed = |reply: &Reply| -> Value {
        let line = super::reply(reply);
        assert!(!line.contains('\n'), "{line}");
        serde_json::from_str(&line).unwrap()
    };
    let news = "message from the saaio master:\n  say \"hi\" \\ now";

    assert_eq!(super::reply(&Reply::Nothing), "{}");
    assert_eq!(
        parsed(&Reply::News(news.to_string())),
        json!({ "decision": "continue", "reason": news })
    );
    assert_eq!(
        parsed(&Reply::Instructions(
            "You run as a worker.\nBe brief.".to_string()
        )),
        json!({ "injectSteps": [
            { "systemMessage": { "systemMessage": "You run as a worker.\nBe brief." } }
        ] })
    );
}

mod properties {
    use proptest::prelude::*;

    use crate::fuzzing;
    use crate::strategies;

    proptest! {
        #[test]
        fn any_payload_translates_into_events_the_log_keeps_and_a_reply_agy_reads(
            text in prop_oneof![strategies::hook_payload("agy"), strategies::text()],
        ) {
            fuzzing::agy_hook(&text);
        }

        #[test]
        fn any_transcript_line_leaves_a_payload_readable(
            text in strategies::hook_payload("agy"),
            line in prop_oneof![strategies::transcript_line("agy"), strategies::text()],
        ) {
            fuzzing::agy_hook_reading(&text, &line);
        }
    }
}

fn plugin_text(name: &str) -> &'static str {
    let files = plugin(Path::new("/home/jan/.gemini"));
    let path = Path::new("/home/jan/.gemini/config/plugins/saaio").join(name);
    let (_, file) = files.iter().find(|(file, _)| *file == path).unwrap();
    file.text
}

/// Every hook of the plugin: its event and its handler.
fn plugin_hooks() -> Vec<(String, Value)> {
    let hooks: Value = serde_json::from_str(plugin_text("hooks.json")).unwrap();
    let events = hooks["saaio"].as_object().unwrap();
    events
        .iter()
        .map(|(event, entries)| {
            let [entry] = entries.as_array().unwrap().as_slice() else {
                panic!("one entry for {event}");
            };
            let tool = event.ends_with("ToolUse");
            assert_eq!(tool, entry["matcher"] == "*", "{event}");
            let handler = if tool { &entry["hooks"][0] } else { entry };
            (event.clone(), handler.clone())
        })
        .collect()
}

#[test]
fn the_plugin_hooks_every_event_and_gives_a_tool_call_time_to_wait() {
    let manifest: Value = serde_json::from_str(plugin_text("plugin.json")).unwrap();
    assert_eq!(manifest["name"], "saaio");

    let mut timeouts: Vec<(String, u64)> = plugin_hooks()
        .into_iter()
        .map(|(event, hook)| (event, hook["timeout"].as_u64().unwrap()))
        .collect();
    timeouts.sort();

    assert_eq!(
        timeouts,
        [
            ("PostInvocation", 10),
            ("PostToolUse", 10),
            ("PreInvocation", 10),
            ("PreToolUse", 1980),
            ("SessionStart", 10),
            ("Stop", 10),
        ]
        .map(|(event, timeout)| (event.to_string(), timeout))
    );
}

#[test]
fn the_plugin_runs_saaio_only_in_a_session_saaio_started() {
    let dir = tempfile::TempDir::new().unwrap();
    let exe = dir.path().join("my saaio");
    crate::fixtures::executable(&exe, "#!/bin/sh\necho \"ran $*: $(cat)\"\n");
    let exe = exe.display().to_string();
    let run = |command: &str, vars: &[(&str, &str)]| {
        let mut child = std::process::Command::new("sh")
            .args(["-c", command])
            .env_remove("SAAIO_PROOF")
            .env_remove("SAAIO_EXE")
            .env_remove("ANTIGRAVITY_AGENT")
            .envs(vars.iter().copied())
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        // A hook that says `{}` at once may be gone before it is written to.
        let _ = std::io::Write::write_all(&mut child.stdin.take().unwrap(), b"payload");
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout).unwrap()
    };
    let ours = [("SAAIO_PROOF", "k"), ("SAAIO_EXE", exe.as_str())];

    for (event, hook) in plugin_hooks() {
        let command = hook["command"].as_str().unwrap();
        assert_eq!(run(command, &ours), "ran hook agy: payload\n", "{event}");
        let marked = [ours[0], ours[1], ("ANTIGRAVITY_AGENT", "")];
        assert_eq!(run(command, &marked), "ran hook agy: payload\n");
        let nested = [ours[0], ours[1], ("ANTIGRAVITY_AGENT", "1")];
        for silent in [&[][..], &ours[..1], &ours[1..], &nested] {
            assert_eq!(run(command, silent), "{}\n", "{event} with {silent:?}");
        }
    }
}

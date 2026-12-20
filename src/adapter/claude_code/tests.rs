//! Tests of `claude_code`: recorded payloads as flow events and turns, the `--settings` hooks

use super::*;
use crate::adapter::REPORT_TEXT_LIMIT;
use crate::workflow::Phase;

fn fixture(name: &str) -> Value {
    let path = format!(
        "{}/src/adapter/fixtures/claude-code/{name}.json",
        env!("CARGO_MANIFEST_DIR")
    );
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn phases() -> Workflow {
    Workflow::of(&[
        ("plan", &["design-code"]),
        ("implement", &["implement-plan"]),
    ])
}

fn events(name: &str) -> Vec<EventKind> {
    translate(&fixture(name), &phases())
}

fn waiting(question: &str) -> EventKind {
    EventKind::waiting(question)
}

fn permission(question: &str) -> EventKind {
    EventKind::Waiting {
        question: question.into(),
        questions: Vec::new(),
        permission: true,
    }
}

#[test]
fn a_prompt_means_working_and_a_typed_skill_its_phase() {
    assert_eq!(
        events("user_prompt"),
        vec![EventKind::Working, EventKind::Prompted]
    );
    assert_eq!(
        events("user_prompt_skill"),
        vec![
            EventKind::Working,
            EventKind::Prompted,
            EventKind::Phase {
                phase: Phase::of("implement")
            }
        ]
    );
}

#[test]
fn a_skill_sets_the_phase_and_a_subagent_is_delegated() {
    assert_eq!(
        events("pre_skill"),
        vec![EventKind::Phase {
            phase: Phase::of("plan")
        }]
    );
    assert_eq!(
        events("pre_agent"),
        vec![EventKind::Delegated {
            description: "Review the changes".into()
        }]
    );
    assert_eq!(events("pre_agent_background"), vec![], "it runs on its own");
    assert_eq!(events("pre_write"), vec![]);
}

fn edited(path: &str) -> EventKind {
    EventKind::Edited { path: path.into() }
}

#[test]
fn a_file_the_main_agent_changed_is_an_edit() {
    assert_eq!(
        events("post_edit"),
        vec![EventKind::Working, edited("/repo/x.txt")]
    );
    assert_eq!(
        events("post_write"),
        vec![
            EventKind::Working,
            edited("/private/tmp/fe2e/probe/repo/x.txt")
        ]
    );
    let changed = |tool: &str, input: Value| {
        let payload = json!({
            "hook_event_name": "PostToolUse",
            "tool_name": tool,
            "tool_input": input,
        });
        translate(&payload, &phases())
    };
    assert_eq!(
        changed("MultiEdit", json!({"file_path": "/repo/a.rs", "edits": []})),
        vec![EventKind::Working, edited("/repo/a.rs")]
    );
    assert_eq!(
        changed("NotebookEdit", json!({"notebook_path": "/repo/n.ipynb"})),
        vec![EventKind::Working, edited("/repo/n.ipynb")]
    );
    assert_eq!(changed("Edit", json!({})), vec![EventKind::Working]);
    assert_eq!(
        changed("Read", json!({"file_path": "/repo/a.rs"})),
        vec![EventKind::Working]
    );
}

#[test]
fn of_a_subagents_events_only_a_phase_skill_counts() {
    assert_eq!(events("subagent_bash"), vec![]);
    let mut edit = fixture("post_edit");
    edit["agent_id"] = json!("a939a6772fbea50e7");
    assert_eq!(
        translate(&edit, &phases()),
        vec![],
        "a review fixing its findings"
    );
    let review = json!({
        "agent_id": "a939a6772fbea50e7",
        "hook_event_name": "PreToolUse",
        "tool_name": "Skill",
        "tool_input": {"skill": "review-changes"}
    });
    let phases = Workflow::of(&[("review", &["review-changes"])]);
    assert_eq!(
        translate(&review, &phases),
        vec![EventKind::Phase {
            phase: Phase::of("review")
        }]
    );
}

#[test]
fn a_turn_beside_running_subagents_is_delegated_to_them() {
    let running = "Both sleeper agents are running in the background.";
    assert_eq!(
        events("stop_subagents"),
        vec![
            EventKind::Answer {
                text: running.into()
            },
            EventKind::Delegated {
                description: "sleeper A, sleeper B".into()
            }
        ]
    );
    let mut pending = fixture("stop_background");
    pending["background_tasks"][0]["status"] = json!("pending");
    assert_eq!(
        translate(&pending, &phases()).last(),
        Some(&EventKind::Delegated {
            description: "background sleeper".into()
        })
    );
}

#[test]
fn a_turn_that_asks_beside_running_subagents_waits_for_the_person() {
    let mut asking = fixture("stop_subagents");
    let question = "Which color do you prefer, red or blue?";
    asking["last_assistant_message"] = json!(question);
    assert_eq!(
        translate(&asking, &phases()),
        vec![
            EventKind::Answer {
                text: question.into()
            },
            waiting(question)
        ]
    );
}

#[test]
fn a_question_before_its_options_beside_running_subagents_waits_for_the_person() {
    let mut asking = fixture("stop_subagents");
    let text = "Which color do you prefer?\n\n1. Red\n2. Blue";
    asking["last_assistant_message"] = json!(text);
    assert_eq!(
        translate(&asking, &phases()),
        vec![
            EventKind::Answer { text: text.into() },
            waiting("Which color do you prefer?")
        ]
    );
}

#[test]
fn a_turn_ends_beside_shells_and_monitors_which_may_never_finish() {
    let sleeping = "The sleeper is still running.";
    let mut shell = fixture("stop_background");
    shell["background_tasks"] = json!([{
        "id": "b8k2x9q1p",
        "type": "shell",
        "status": "running",
        "description": "Start the dev server",
        "command": "npm run dev"
    }]);
    assert_eq!(
        translate(&shell, &phases()),
        vec![
            EventKind::Answer {
                text: sleeping.into()
            },
            EventKind::Idle {
                note: sleeping.into()
            }
        ]
    );
    let mut finished = fixture("stop_background");
    finished["background_tasks"][0]["status"] = json!("completed");
    assert_eq!(
        translate(&finished, &phases()).last(),
        Some(&EventKind::Idle {
            note: sleeping.into()
        })
    );
    let link = "https://claude.ai/artifact/CUmbqod2Bv8mGRtioXWRH7";
    assert_eq!(
        events("stop_artifact_watch"),
        vec![
            EventKind::Answer { text: link.into() },
            EventKind::Idle { note: link.into() }
        ]
    );
}

fn question(header: &str, text: &str, options: &[(&str, &str)], multi: bool) -> Question {
    Question {
        header: header.into(),
        question: text.into(),
        options: options
            .iter()
            .map(|(label, description)| Choice {
                label: (*label).into(),
                description: (*description).into(),
            })
            .collect(),
        multi_select: multi,
    }
}

#[test]
fn a_question_or_a_permission_waits_for_you() {
    assert_eq!(
        events("pre_ask"),
        vec![EventKind::Waiting {
            question: "Red or blue?".into(),
            questions: vec![question(
                "Color",
                "Red or blue?",
                &[("Red", "Choose red"), ("Blue", "Choose blue")],
                false
            )],
            permission: false,
        }]
    );
    assert_eq!(
        events("permission_ask"),
        vec![],
        "the question already says it"
    );
    assert_eq!(
        events("permission_bash"),
        vec![permission("permission: Bash(rm -rf build)")]
    );
}

#[test]
fn a_dialog_keeps_every_question_with_its_options() {
    let [
        EventKind::Waiting {
            question: first,
            questions,
            ..
        },
    ] = &events("pre_ask_two")[..]
    else {
        panic!("one waiting event");
    };

    assert_eq!(first, "Which color?");
    assert_eq!(
        questions,
        &vec![
            question(
                "Color",
                "Which color?",
                &[
                    ("Red", "A warm, bold color"),
                    ("Green", "A calm, natural color"),
                    ("Blue", "A cool, steady color"),
                ],
                false
            ),
            question(
                "Toppings",
                "Which toppings?",
                &[
                    ("Cheese", "Melted cheese"),
                    ("Ham", "Sliced ham"),
                    ("Olives", "Black olives"),
                ],
                true
            ),
        ]
    );
}

#[test]
fn leaves_out_a_question_without_text_and_reads_missing_fields_as_empty() {
    let mut payload = fixture("pre_ask_two");
    payload["tool_input"]["questions"][1] = json!({"header": "Broken"});
    payload["tool_input"]["questions"][0]["options"][0] = json!({"label": "Red"});
    payload["tool_input"]["questions"][0]
        .as_object_mut()
        .unwrap()
        .remove("multiSelect");

    let [EventKind::Waiting { questions, .. }] = &translate(&payload, &phases())[..] else {
        panic!("one waiting event");
    };

    assert_eq!(questions.len(), 1);
    assert_eq!(questions[0].options[0].description, "");
    assert!(!questions[0].multi_select);
}

#[test]
fn names_a_file_inside_the_session_folder_by_its_relative_path() {
    let mut payload = fixture("permission_bash");
    payload["tool_name"] = json!("Write");
    payload["tool_input"] = json!({"file_path": "/repo/src/export.rs", "content": "x"});

    assert_eq!(
        translate(&payload, &phases()),
        vec![permission("permission: Write(src/export.rs)")]
    );
    payload["tool_input"] = json!({"file_path": "/etc/hosts"});
    assert_eq!(
        translate(&payload, &phases()),
        vec![permission("permission: Write(/etc/hosts)")]
    );
}

#[test]
fn after_a_tool_it_works_on_and_reports_tasks_blocks_and_merge_requests() {
    assert_eq!(events("post_bash"), vec![EventKind::Working]);
    assert_eq!(
        events("post_plan_progress"),
        vec![EventKind::Working, EventKind::Tasks { done: 4, total: 9 }]
    );
    assert_eq!(
        events("post_plan_progress_blocked"),
        vec![
            EventKind::Working,
            EventKind::Blocked {
                reason: "Task 5: the migration needs a default".into()
            }
        ]
    );
    assert_eq!(
        events("post_bash_merge_request"),
        vec![
            EventKind::Working,
            EventKind::MergeRequest {
                url: "https://gitlab.com/shop/app/-/merge_requests/418".into()
            }
        ]
    );
}

#[test]
fn the_end_of_a_turn_waits_with_its_question_and_only_exit_ends_the_flow() {
    let [
        EventKind::Answer { text },
        EventKind::Waiting { question, .. },
    ] = &events("stop")[..]
    else {
        panic!("expected the answer, then waiting");
    };
    assert!(text.starts_with("I ran `rm -f`"), "{text}");
    assert!(
        text.ends_with("Let me know if you still want it."),
        "{text}"
    );
    assert_eq!(question, "Let me know if you still want it.");
    assert_eq!(
        events("stop_woken").last(),
        Some(&waiting("Shall I also quote every field?")),
        "a turn saaio woke ends like any other"
    );
    assert_eq!(events("session_end_exit"), vec![EventKind::Ended]);
    assert_eq!(events("session_end_hangup"), vec![], "a hangup resumes");
}

#[test]
fn a_prompt_or_compaction_begins_a_turn_and_a_stop_or_its_end_leaves_it_idle() {
    assert_eq!(turn(&fixture("user_prompt")), Some(Turn::Began));
    assert_eq!(turn(&fixture("pre_compact")), Some(Turn::Began));
    assert_eq!(turn(&fixture("post_compact")), Some(Turn::Idle));
    assert_eq!(turn(&fixture("stop")), Some(Turn::Ended));
    assert_eq!(turn(&fixture("stop_artifact_watch")), Some(Turn::Ended));
    assert_eq!(turn(&fixture("stop_background")), None);
    assert_eq!(
        turn(&fixture("stop_subagents")),
        None,
        "its subagents still run"
    );
    let mut asking = fixture("stop_subagents");
    asking["last_assistant_message"] = json!("Which color do you prefer, red or blue?");
    assert_eq!(
        turn(&asking),
        Some(Turn::Ended),
        "a question ends it for the person"
    );
    assert_eq!(turn(&fixture("subagent_bash")), None);
    assert_eq!(turn(&fixture("pre_write")), None);
    assert_eq!(events("pre_compact"), vec![]);
    assert_eq!(events("post_compact"), vec![]);
}

#[test]
fn an_interrupt_leaves_the_turn_idle_however_it_came() {
    let interrupted = vec![EventKind::Idle {
        note: INTERRUPTED.to_string(),
    }];
    assert_eq!(events("interrupt"), interrupted, "an Esc mid-answer");
    assert_eq!(
        events("interrupt_dialog"),
        interrupted,
        "an Esc on a dialog"
    );
    assert_eq!(turn(&fixture("interrupt")), Some(Turn::Idle));
    assert_eq!(turn(&fixture("interrupt_dialog")), Some(Turn::Idle));
    let mut subagent = fixture("interrupt");
    subagent["agent_id"] = json!("a939a6772fbea50e7");
    assert_eq!(translate(&subagent, &phases()), vec![]);
    assert_eq!(turn(&subagent), None, "not the session's turn");
}

#[test]
fn a_failed_turn_is_blocked_on_its_error_and_ends_the_turn() {
    let blocked = |reason: &str| {
        vec![EventKind::Blocked {
            reason: reason.to_string(),
        }]
    };
    assert_eq!(
        events("stop_failure_rate_limit"),
        blocked(
            "turn failed: rate_limit: API Error: Server is temporarily limiting requests \
             (not your usage limit) · Rate limited"
        )
    );
    let server_error = events("stop_failure_server_error");
    assert!(
        matches!(&server_error[..], [EventKind::Blocked { reason }]
            if reason.starts_with("turn failed: server_error: API Error: 529 Overloaded.")),
        "{server_error:?}"
    );
    assert_eq!(turn(&fixture("stop_failure_rate_limit")), Some(Turn::Ended));
    assert_eq!(
        turn(&fixture("stop_failure_server_error")),
        Some(Turn::Ended)
    );
    let mut subagent = fixture("stop_failure_rate_limit");
    subagent["agent_id"] = json!("a939a6772fbea50e7");
    assert_eq!(translate(&subagent, &phases()), vec![]);
    assert_eq!(turn(&subagent), None, "not the session's turn");
}

#[test]
fn a_failure_without_a_message_or_an_error_still_says_it_failed() {
    let mut bare = fixture("stop_failure_rate_limit");
    bare["last_assistant_message"] = json!("  ");
    assert_eq!(failure(&bare), "turn failed: rate_limit");
    bare.as_object_mut()
        .unwrap()
        .remove("last_assistant_message");
    assert_eq!(failure(&bare), "turn failed: rate_limit");
    let mut unknown = fixture("stop_failure_rate_limit");
    unknown.as_object_mut().unwrap().remove("error");
    assert_eq!(
        failure(&unknown),
        "turn failed: unknown: API Error: Server is temporarily limiting requests \
         (not your usage limit) · Rate limited"
    );
    let mut long = fixture("stop_failure_server_error");
    long["last_assistant_message"] = json!("x".repeat(500));
    let cut_short = failure(&long);
    assert_eq!(cut_short.chars().count(), REPORT_TEXT_LIMIT);
    assert!(cut_short.starts_with("turn failed: server_error: xxx"));
}

#[test]
fn ignores_events_and_shapes_it_does_not_know() {
    let phases = phases();
    assert_eq!(translate(&json!({}), &phases), vec![]);
    assert_eq!(
        translate(&json!({"hook_event_name": "Notification"}), &phases),
        vec![]
    );
    assert_eq!(
        translate(
            &json!({"hook_event_name": "PreToolUse", "tool_name": "AskUserQuestion"}),
            &phases
        ),
        vec![]
    );
}

#[test]
fn reads_task_counts_and_typed_skills() {
    assert_eq!(task_counts("ok, 4/9 done - next: 2.4"), Some((4, 9)));
    assert_eq!(task_counts("ok, all 9 done - plan complete"), Some((9, 9)));
    assert_eq!(task_counts("ok, all 09 done"), Some((9, 9)));
    assert_eq!(task_counts("refused: 2.4 matches two items"), None);
    assert_eq!(typed_skill(" /design-code add csv"), Some("design-code"));
    assert_eq!(typed_skill("please design"), None);
    assert_eq!(typed_skill("/"), None);
}

#[test]
fn wires_every_event_to_flow_hook_claude_code() {
    let settings: Value = serde_json::from_str(&settings(Path::new("/bin/saaio"))).unwrap();

    for event in EVENTS {
        let handler = &settings["hooks"][event][0]["hooks"][0];
        assert_eq!(handler["command"], "/bin/saaio", "{event}");
        assert_eq!(handler["args"], json!(["hook", "claude-code"]), "{event}");
    }
    for event in ["PreToolUse", "PostToolUse", "PostToolUseFailure"] {
        assert_eq!(settings["hooks"][event][0]["matcher"], "*", "{event}");
    }
    assert_eq!(EVENTS.len(), 11);
    for event in ["Stop", "StopFailure", "Interrupt"] {
        assert_eq!(settings["hooks"][event][0].get("matcher"), None, "{event}");
    }
    let timeout = |event: &str| settings["hooks"][event][0]["hooks"][0]["timeout"].clone();
    assert_eq!(timeout("PreToolUse"), TOOL_HOOK_TIMEOUT_SECS);
    assert_eq!(timeout("PostToolUse"), HOOK_TIMEOUT_SECS);
    assert_eq!(timeout("StopFailure"), HOOK_TIMEOUT_SECS);
    assert_eq!(timeout("Interrupt"), HOOK_TIMEOUT_SECS);
}

#[test]
fn a_plain_session_reports_but_neither_waits_nor_hears_of_the_master() {
    let plain: Value = serde_json::from_str(&plain_settings(Path::new("/bin/saaio"))).unwrap();

    let hooks = plain["hooks"].as_object().unwrap();
    assert_eq!(hooks.len(), EVENTS.len(), "no SessionStart waiter");
    for event in EVENTS {
        let handlers = hooks[event][0]["hooks"].as_array().unwrap();
        assert_eq!(handlers.len(), 1, "{event}");
        assert_eq!(
            handlers[0]["args"],
            json!(["hook", "claude-code"]),
            "{event}"
        );
    }
    assert_eq!(
        Adapter::ClaudeCode.plain_wiring(Path::new("/bin/saaio"), Some(Path::new("/worktree"))),
        [
            "--settings".to_string(),
            plain_settings(Path::new("/bin/saaio"))
        ]
    );
}

#[test]
fn every_session_waits_for_news_at_its_start_and_each_turn_end() {
    let waiter = |args: Value| {
        json!({
            "type": "command",
            "command": "/bin/saaio",
            "args": args,
            "asyncRewake": true,
            "timeout": WAIT_TIMEOUT_SECS,
        })
    };
    let worker: Value = serde_json::from_str(&settings(Path::new("/bin/saaio"))).unwrap();
    let master: Value = serde_json::from_str(&master_settings(Path::new("/bin/saaio"))).unwrap();

    assert_eq!(WAIT_EVENTS, ["SessionStart", "Stop", "StopFailure"]);
    assert_eq!(
        worker["hooks"]["Interrupt"][0]["hooks"]
            .as_array()
            .unwrap()
            .len(),
        1,
        "an Interrupt's waiter would never wake it and take over from one that does"
    );
    for event in WAIT_EVENTS {
        let hooks = worker["hooks"][event][0]["hooks"].as_array().unwrap();
        assert_eq!(hooks.last().unwrap(), &waiter(json!(["wait"])), "{event}");
        let hooks = master["hooks"][event][0]["hooks"].as_array().unwrap();
        assert_eq!(
            hooks.last().unwrap(),
            &waiter(json!(["wait", "--master"])),
            "{event}"
        );
    }
    assert_eq!(
        worker["hooks"]["SessionStart"][0]["hooks"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn the_master_reports_every_event_and_always_waits() {
    let master: Value = serde_json::from_str(&master_settings(Path::new("/bin/saaio"))).unwrap();

    for event in EVENTS {
        let handler = &master["hooks"][event][0]["hooks"][0];
        assert_eq!(handler["args"], json!(["hook", "claude-code"]), "{event}");
    }
    let waiters = master["hooks"]
        .as_object()
        .unwrap()
        .values()
        .flat_map(|entries| entries[0]["hooks"].as_array().unwrap())
        .filter(|handler| handler["args"] == json!(["wait", "--master"]))
        .count();
    assert_eq!(waiters, WAIT_EVENTS.len());
}

mod properties {
    use proptest::prelude::*;

    use crate::fuzzing;
    use crate::strategies;

    proptest! {
        #[test]
        fn any_payload_translates_into_events_the_log_keeps(
            text in prop_oneof![strategies::hook_payload("claude-code"), strategies::text()],
        ) {
            fuzzing::claude_code_hook(&text);
        }
    }
}

#[test]
fn turns_the_system_prompt_record_off_on_resume_where_it_can() {
    let version = |text: &str| semver::Version::parse(text).unwrap();
    let off = ["--system-prompt-snapshot", "off"];

    assert_eq!(resume_args(Some(&version("2.1.257"))), off);
    assert_eq!(resume_args(Some(&version("2.1.340"))), off);
    assert_eq!(resume_args(Some(&version("3.0.0"))), off);
    assert!(
        resume_args(Some(&version("2.1.256"))).is_empty(),
        "an unknown flag ends Claude Code at once"
    );
    assert!(
        resume_args(None).is_empty(),
        "a version saaio could not read"
    );
}

#[test]
fn a_worker_and_a_plain_session_get_saaios_status_line_and_the_master_keeps_its_own() {
    let exe = Path::new("/bin/saaio");
    let parsed = |text: String| serde_json::from_str::<Value>(&text).unwrap();
    let line = json!({ "type": "command", "command": "'/bin/saaio' statusline" });

    assert_eq!(parsed(settings(exe))["statusLine"], line);
    assert_eq!(parsed(plain_settings(exe))["statusLine"], line);
    assert_eq!(parsed(master_settings(exe)).get("statusLine"), None);
}

//! Tests of `fold`: states, phases, steps, merge requests, services, the board, name lookups

use super::*;
use crate::event::{Question, ServiceStatus};
use crate::fixtures;
use crate::view::{Services, TurnWait};

mod setup;

const MIN: u64 = 60_000;

#[test]
fn codex_permission_waits_after_a_grace_period_and_completion_cancels_it() {
    let pending = at(
        1_000,
        EventKind::PermissionPending {
            question: "permission: Bash(touch notes.txt)".into(),
        },
    );
    let started = started(0);
    let events = [started, pending];
    assert!(changes(
        fixtures::flow_id("x"),
        &events[..1],
        &events[1].kind,
        1_000
    ));
    assert_eq!(view(&events, 3_999).state, State::Working);
    let waiting = view(&events, 4_000);
    assert_eq!(waiting.state, State::Waiting);
    assert_eq!(
        waiting.blocker.as_deref(),
        Some("permission: Bash(touch notes.txt)")
    );
    assert_eq!(waiting.changed_at, 4_000);
    assert!(waiting.permission);
    assert!(!view(&events, 3_999).permission, "inside its grace");
    assert!(changes(
        fixtures::flow_id("x"),
        &events,
        &EventKind::Working,
        2_000
    ));
    let completed = [
        events[0].clone(),
        events[1].clone(),
        at(2_000, EventKind::Working),
    ];
    assert_eq!(view(&completed, 10_000).state, State::Working);
    assert_eq!(texts(&view(&completed, 10_000)), vec!["started"]);
}

#[test]
fn an_idle_worker_does_not_need_you_but_shows_its_last_line() {
    let idle = |note: &str| EventKind::Idle { note: note.into() };
    let events = vec![
        started(0),
        Event::new(1, idle("The review is still running.")),
    ];

    let flow = fold(fixtures::flow_id("x"), &events, None, 2).unwrap();

    assert_eq!(flow.state, State::Idle);
    assert!(!flow.needs_you());
    assert_eq!(flow.blocker, None);
    assert_eq!(
        flow.timeline.last().unwrap().text,
        "idle: The review is still running."
    );
    assert!(!changes(
        fixtures::flow_id("x"),
        &events,
        &idle("The review is still running."),
        3
    ));
    assert!(changes(
        fixtures::flow_id("x"),
        &events,
        &idle("Tests pass."),
        3
    ));
    assert!(changes(
        fixtures::flow_id("x"),
        &events,
        &EventKind::Working,
        3
    ));
}

#[test]
fn a_message_is_in_the_timeline_and_leaves_the_state() {
    let events = vec![
        started(0),
        at(1, EventKind::waiting("Which delimiter?")),
        at(
            2,
            EventKind::Message {
                text: "Semicolons.".into(),
            },
        ),
    ];

    let flow = fold(fixtures::flow_id("x"), &events, None, 3).unwrap();

    assert_eq!(flow.state, State::Waiting);
    assert_eq!(flow.changed_at, 1);
    assert_eq!(flow.timeline.last().unwrap().text, "master: Semicolons.");
    assert!(changes(
        fixtures::flow_id("x"),
        &events,
        &EventKind::Message {
            text: "Semicolons.".into()
        },
        3
    ));
}

#[test]
fn a_typed_line_is_in_the_timeline_and_leaves_the_state() {
    let typed = EventKind::Typed {
        text: "/compact".into(),
    };
    let events = vec![
        started(0),
        at(
            1,
            EventKind::Idle {
                note: "plan done".into(),
            },
        ),
        at(2, typed.clone()),
    ];

    let flow = fold(fixtures::flow_id("x"), &events, None, 3).unwrap();

    assert_eq!(flow.state, State::Idle);
    assert_eq!(flow.changed_at, 1);
    assert_eq!(flow.timeline.last().unwrap().text, "master typed: /compact");
    assert!(changes(fixtures::flow_id("x"), &events, &typed, 3));
}

#[test]
fn keeps_the_last_answer_whole() {
    let long = "word ".repeat(300);
    let answer = |text: &str| EventKind::Answer { text: text.into() };
    let events = vec![started(0), at(1, answer("first")), at(2, answer(&long))];

    let flow = fold(fixtures::flow_id("x"), &events, None, 3).unwrap();

    assert_eq!(flow.answer.as_deref(), Some(long.as_str()));
    assert_eq!(flow.timeline.len(), 1, "an answer adds no entry");
    assert!(!changes(fixtures::flow_id("x"), &events, &answer(&long), 3));
    assert!(changes(
        fixtures::flow_id("x"),
        &events,
        &answer("other"),
        3
    ));
}

#[test]
fn keeps_the_harness_session_without_showing_it() {
    let session = |name: &str| EventKind::Session {
        id: fixtures::session_id(name),
        transcript: Some(format!("/home/dev/.codex/sessions/rollout-{name}.jsonl")),
    };
    let events = vec![started(0), at(1, session("01a1"))];

    let flow = fold(fixtures::flow_id("x"), &events, None, 2).unwrap();

    assert_eq!(
        flow.session,
        Some(Session {
            id: fixtures::session_id("01a1"),
            transcript: Some("/home/dev/.codex/sessions/rollout-01a1.jsonl".into()),
        })
    );
    assert_eq!(flow.timeline.len(), 1, "a session adds no entry");
    assert_eq!(
        flow.state,
        fold(fixtures::flow_id("x"), &events[..1], None, 2)
            .unwrap()
            .state
    );
    assert!(
        !changes(fixtures::flow_id("x"), &events, &session("01a1"), 2),
        "a repeat"
    );
    assert!(
        changes(fixtures::flow_id("x"), &events, &session("02b2"), 2),
        "a new session"
    );
    assert_eq!(
        fold(fixtures::flow_id("x"), &events[..1], None, 2)
            .unwrap()
            .session,
        None
    );
}

#[test]
fn a_new_idle_note_counts_as_a_change() {
    let idle = |note: &str| EventKind::Idle { note: note.into() };
    let events = vec![
        started(0),
        at(1, idle("Design is ready.")),
        at(5, idle("Plan is ready.")),
    ];

    assert_eq!(
        fold(fixtures::flow_id("x"), &events, None, 6)
            .unwrap()
            .changed_at,
        5
    );
}

#[test]
fn a_phase_a_delegate_starts_keeps_the_flow_delegated() {
    let events = vec![
        started(0),
        Event::new(
            1,
            EventKind::Delegated {
                description: "reviewer".into(),
            },
        ),
        Event::new(
            2,
            EventKind::Phase {
                phase: Phase::of("review"),
            },
        ),
    ];

    let flow = fold(fixtures::flow_id("x"), &events, None, 3).unwrap();

    assert_eq!(flow.state, State::Delegated);
    assert_eq!(flow.phase, Some(Phase::of("review")));
    assert_eq!(flow.delegate.as_deref(), Some("reviewer"));
}

#[test]
fn the_master_is_in_the_state_its_last_saying_kind_puts_it() {
    let kinds = [
        EventKind::Working,
        EventKind::Answer {
            text: "done".into(),
        },
        EventKind::Idle {
            note: "done".into(),
        },
        EventKind::Session {
            id: fixtures::session_id("s1"),
            transcript: None,
        },
    ];

    assert_eq!(master_state(&kinds), Some(State::Idle));
    assert_eq!(
        master_state(&[EventKind::Blocked {
            reason: "may I?".into()
        }]),
        Some(State::Blocked)
    );
}

#[test]
fn kinds_that_say_no_state_leave_the_master_as_it_was() {
    let kinds = [
        EventKind::Answer {
            text: "done".into(),
        },
        EventKind::Phase {
            phase: Phase::of("implement"),
        },
    ];

    assert_eq!(master_state(&kinds), None);
    assert_eq!(master_state(&[]), None);
}

fn started(at: u64) -> Event {
    Event {
        at,
        ..fixtures::started("shop-221", "SHOP-221 add CSV export")
    }
}

fn at(at: u64, kind: EventKind) -> Event {
    Event::new(at, kind)
}

fn phase(at_ms: u64, phase: Phase) -> Event {
    at(at_ms, EventKind::Phase { phase })
}

fn view(events: &[Event], now: u64) -> FlowView {
    fold(fixtures::flow_id("7f3c"), events, None, now).expect("a started flow folds")
}

fn texts(view: &FlowView) -> Vec<&str> {
    view.timeline
        .iter()
        .map(|entry| entry.text.as_str())
        .collect()
}

fn steps(view: &FlowView) -> Vec<(StepStatus, Option<u64>)> {
    view.steps
        .iter()
        .map(|step| (step.status, step.duration_ms))
        .collect()
}

#[test]
fn says_whether_an_event_changes_what_the_flow_shows() {
    let started = Event::new(
        0,
        EventKind::Started {
            name: "csv".into(),
            request: "x".into(),
            mode: Mode::Auto,
            phases: None,
            kind: None,
            workflow: None,
            prompt: None,
            merges: true,
        },
    );
    let waiting = Event::new(1, EventKind::waiting("Which?"));
    let events = vec![started.clone(), waiting.clone()];

    assert!(
        !changes(fixtures::flow_id("id"), &events, &waiting.kind, 2),
        "the same question again"
    );
    assert!(changes(
        fixtures::flow_id("id"),
        &events,
        &EventKind::Working,
        2
    ));
    assert!(
        !changes(
            fixtures::flow_id("id"),
            std::slice::from_ref(&started),
            &EventKind::Working,
            2
        ),
        "it already works"
    );
    assert!(changes(
        fixtures::flow_id("id"),
        &[started],
        &EventKind::Phase {
            phase: Phase::of("plan")
        },
        2
    ));
    assert!(
        changes(fixtures::flow_id("id"), &[], &EventKind::Working, 2),
        "a log without a start"
    );
}

#[test]
fn a_plain_session_has_no_steps_but_keeps_its_phase() {
    let plain = at(
        1,
        EventKind::Started {
            name: "scratch".into(),
            request: String::new(),
            mode: Mode::Plain,
            phases: None,
            kind: None,
            workflow: None,
            prompt: None,
            merges: true,
        },
    );

    assert_eq!(
        view(std::slice::from_ref(&plain), 2).state,
        State::Idle,
        "it opens at an empty prompt"
    );
    let flow = view(&[plain, phase(2, Phase::of("plan"))], 3);

    assert_eq!(flow.steps, [] as [Step; 0]);
    assert_eq!(flow.phase, Some(Phase::of("plan")));
}

#[test]
fn needs_a_started_event_to_name_the_flow() {
    assert_eq!(
        fold(
            fixtures::flow_id("7f3c"),
            &[at(1, EventKind::Working)],
            None,
            2
        ),
        None
    );
    assert_eq!(fold(fixtures::flow_id("7f3c"), &[], None, 2), None);
}

#[test]
fn a_started_flow_is_working_with_four_open_steps() {
    let flow = view(&[started(1_000)], 2_000);

    assert_eq!(flow.id, fixtures::flow_id("7f3c"));
    assert_eq!(flow.name, "shop-221");
    assert_eq!(flow.request, "SHOP-221 add CSV export");
    assert_eq!(flow.mode, Mode::Auto);
    assert_eq!(flow.state, State::Working);
    assert_eq!(flow.phase, None);
    assert_eq!(flow.started_at, 1_000);
    assert_eq!(flow.changed_at, 1_000);
    assert_eq!(
        flow.steps
            .iter()
            .map(|step| step.phase.name())
            .collect::<Vec<_>>(),
        ["plan", "implement", "review", "merge-request"]
    );
    assert_eq!(steps(&flow), vec![(StepStatus::Open, None); 4]);
    assert_eq!(texts(&flow), vec!["started"]);
    assert_eq!(flow.timeline[0].tone, Tone::Neutral);
}

#[test]
fn phases_close_the_previous_step_and_the_current_one_runs_until_now() {
    let flow = view(
        &[
            started(0),
            phase(0, Phase::of("plan")),
            phase(9 * MIN, Phase::of("implement")),
        ],
        40 * MIN,
    );

    assert_eq!(flow.phase, Some(Phase::of("implement")));
    assert_eq!(
        steps(&flow),
        vec![
            (StepStatus::Done, Some(9 * MIN)),
            (StepStatus::Current, Some(31 * MIN)),
            (StepStatus::Open, None),
            (StepStatus::Open, None),
        ]
    );
    assert_eq!(
        texts(&flow),
        vec!["started", "phase: plan", "phase: implement"]
    );
    assert_eq!(flow.timeline[1].tone, Tone::Progress);
    assert_eq!(flow.changed_at, 9 * MIN);
}

#[test]
fn going_back_a_phase_adds_to_its_time_and_makes_later_steps_stale() {
    let flow = view(
        &[
            started(0),
            phase(0, Phase::of("implement")),
            phase(10 * MIN, Phase::of("review")),
            phase(15 * MIN, Phase::of("implement")),
        ],
        20 * MIN,
    );

    assert_eq!(
        steps(&flow),
        vec![
            (StepStatus::Done, None),
            (StepStatus::Current, Some(15 * MIN)),
            (StepStatus::Stale, Some(5 * MIN)),
            (StepStatus::Open, None),
        ]
    );
}

#[test]
fn the_same_phase_reported_twice_changes_nothing() {
    let once = view(&[started(0), phase(1, Phase::of("plan"))], 10);
    let twice = view(
        &[
            started(0),
            phase(1, Phase::of("plan")),
            phase(5, Phase::of("plan")),
        ],
        10,
    );

    assert_eq!(once, twice);
}

#[test]
fn a_new_phase_clears_a_blocker_and_a_delegate() {
    let flow = view(
        &[
            started(0),
            at(
                1,
                EventKind::Delegated {
                    description: "build".into(),
                },
            ),
            at(
                2,
                EventKind::Blocked {
                    reason: "no default".into(),
                },
            ),
            phase(3, Phase::of("review")),
        ],
        4,
    );

    assert_eq!(flow.state, State::Working);
    assert_eq!(flow.blocker, None);
    assert_eq!(flow.delegate, None);
}

#[test]
fn a_stop_while_delegated_lets_the_delegate_go() {
    let delegated = at(
        1,
        EventKind::Delegated {
            description: "sleeper A, sleeper B".into(),
        },
    );
    let stops = [
        EventKind::Blocked {
            reason: "agent exited (code 1)".into(),
        },
        EventKind::waiting("Which color?"),
    ];
    for stop in stops {
        let flow = view(&[started(0), delegated.clone(), at(2, stop.clone())], 3);

        assert_ne!(flow.state, State::Delegated, "{stop:?}");
        assert_eq!(flow.delegate, None, "{stop:?}");
    }
}

#[test]
fn delegated_keeps_what_the_agent_does() {
    let flow = view(
        &[
            started(0),
            at(
                5,
                EventKind::Delegated {
                    description: "implement plan".into(),
                },
            ),
        ],
        6,
    );

    assert_eq!(flow.state, State::Delegated);
    assert_eq!(flow.delegate.as_deref(), Some("implement plan"));
    assert_eq!(flow.changed_at, 5);
    assert_eq!(texts(&flow), vec!["started"]);
}

#[test]
fn waiting_and_blocked_set_the_blocker_once_per_question() {
    let waiting = view(
        &[
            started(0),
            at(1, EventKind::waiting("Approve the plan?")),
            at(2, EventKind::waiting("Approve the plan?")),
        ],
        3,
    );
    assert_eq!(waiting.state, State::Waiting);
    assert_eq!(waiting.blocker.as_deref(), Some("Approve the plan?"));
    assert_eq!(
        texts(&waiting),
        vec!["started", "waiting: Approve the plan?"]
    );
    assert_eq!(waiting.timeline[1].tone, Tone::Attention);
    assert_eq!(waiting.changed_at, 1);

    let blocked = view(
        &[
            started(0),
            at(
                1,
                EventKind::Blocked {
                    reason: "no default".into(),
                },
            ),
            at(
                2,
                EventKind::Blocked {
                    reason: "no default".into(),
                },
            ),
            at(
                3,
                EventKind::Blocked {
                    reason: "tests red".into(),
                },
            ),
        ],
        4,
    );
    assert_eq!(blocked.state, State::Blocked);
    assert_eq!(blocked.blocker.as_deref(), Some("tests red"));
    assert_eq!(
        texts(&blocked),
        vec!["started", "blocked: no default", "blocked: tests red"]
    );
    assert_eq!(blocked.timeline[1].tone, Tone::Problem);
}

fn dialog(at_ms: u64, questions: Vec<Question>) -> Event {
    let question = questions[0].question.clone();
    at(
        at_ms,
        EventKind::Waiting {
            question,
            questions,
            permission: false,
        },
    )
}

#[test]
fn a_dialog_shows_its_questions_until_the_flow_leaves_waiting() {
    let asked = vec![
        Question::of("Which color?", &["Red", "Blue"], false),
        Question::of("Which toppings?", &["Cheese", "Ham"], true),
    ];
    let events = vec![started(0), dialog(1, asked.clone())];

    let flow = view(&events, 2);
    assert_eq!(flow.state, State::Waiting);
    assert_eq!(flow.blocker.as_deref(), Some("Which color?"));
    assert_eq!(flow.questions, asked);

    let worded = EventKind::waiting("Ship it?");
    for next in [
        EventKind::Working,
        EventKind::Idle {
            note: "declined".into(),
        },
        EventKind::Blocked {
            reason: "no answer".into(),
        },
        worded,
        EventKind::Ended,
    ] {
        let mut after = events.clone();
        after.push(at(3, next.clone()));
        assert_eq!(view(&after, 4).questions, Vec::new(), "{next:?}");
    }
    let mut messaged = events.clone();
    messaged.push(at(3, EventKind::Message { text: "Red".into() }));
    assert_eq!(
        view(&messaged, 4).questions,
        asked,
        "a message leaves it open"
    );
}

#[test]
fn a_permission_prompt_shows_until_the_flow_leaves_waiting() {
    let asked = EventKind::Waiting {
        question: "permission: Bash(curl -sI https://example.org)".into(),
        questions: Vec::new(),
        permission: true,
    };
    let events = vec![started(0), at(1, asked)];

    let flow = view(&events, 2);
    assert_eq!(flow.state, State::Waiting);
    assert!(flow.permission);
    assert!(!view(&[started(0), at(1, EventKind::waiting("Ship it?"))], 2).permission);

    for next in [
        EventKind::Working,
        EventKind::waiting("Ship it?"),
        EventKind::Ended,
    ] {
        let mut after = events.clone();
        after.push(at(3, next.clone()));
        assert!(!view(&after, 4).permission, "{next:?}");
    }
    let mut messaged = events.clone();
    messaged.push(at(3, EventKind::Message { text: "Hi".into() }));
    assert!(view(&messaged, 4).permission, "a message leaves it open");
}

#[test]
fn a_question_or_reason_does_not_outlive_waiting_or_blocked() {
    let asked = at(
        2 * MIN,
        EventKind::waiting("Should I also update the README?"),
    );
    let stuck = at(
        2 * MIN,
        EventKind::Blocked {
            reason: "exited with code 1".into(),
        },
    );
    let delegated = EventKind::Delegated {
        description: "review the branch".into(),
    };
    for stop in [asked, stuck] {
        for next in [EventKind::Ended, delegated.clone()] {
            let events = [
                started(0),
                opened(MIN, PR),
                stop.clone(),
                at(3 * MIN, next.clone()),
            ];
            let flow = view(&events, 4 * MIN);
            assert_eq!(flow.blocker, None, "{:?} then {next:?}", stop.kind);
        }
    }
}

#[test]
fn a_new_dialog_with_the_same_first_question_is_a_change() {
    let events = vec![
        started(0),
        dialog(
            1,
            vec![Question::of("Which color?", &["Red", "Blue"], false)],
        ),
    ];
    let same = events[1].kind.clone();
    let other = EventKind::Waiting {
        question: "Which color?".into(),
        questions: vec![Question::of("Which color?", &["Red", "Teal"], false)],
        permission: false,
    };

    assert!(!changes(fixtures::flow_id("x"), &events, &same, 2));
    assert!(changes(fixtures::flow_id("x"), &events, &other, 2));
}

#[test]
fn working_after_a_stop_is_an_answer_and_clears_the_blocker() {
    let flow = view(
        &[
            started(0),
            at(1, EventKind::Working),
            at(
                2,
                EventKind::Blocked {
                    reason: "no default".into(),
                },
            ),
            at(3, EventKind::Working),
            at(4, EventKind::Working),
        ],
        5,
    );

    assert_eq!(flow.state, State::Working);
    assert_eq!(flow.blocker, None);
    assert_eq!(
        texts(&flow),
        vec!["started", "blocked: no default", "answered"]
    );
    assert_eq!(flow.changed_at, 3);
}

#[test]
fn decisions_are_kept_once_and_do_not_change_the_state() {
    let flow = view(
        &[
            started(0),
            at(1, EventKind::waiting("Which approach?")),
            at(
                2,
                EventKind::Decision {
                    text: "approach B".into(),
                },
            ),
            at(
                3,
                EventKind::Decision {
                    text: "approach B".into(),
                },
            ),
        ],
        4,
    );

    assert_eq!(flow.decisions, vec!["approach B"]);
    assert_eq!(flow.state, State::Waiting);
    assert_eq!(
        texts(&flow),
        vec!["started", "waiting: Which approach?", "decided: approach B"]
    );
    assert_eq!(flow.changed_at, 1);
}

#[test]
fn tasks_and_review_counts_are_the_latest_report() {
    let flow = view(
        &[
            started(0),
            at(1, EventKind::Tasks { done: 3, total: 9 }),
            at(2, EventKind::Tasks { done: 4, total: 9 }),
            at(3, EventKind::Review { fixed: 3, open: 1 }),
        ],
        4,
    );

    assert_eq!(flow.tasks, Some(Tasks { done: 4, total: 9 }));
    assert_eq!(flow.review, Some(ReviewCount { fixed: 3, open: 1 }));
    assert_eq!(texts(&flow), vec!["started", "review: 3 fixed, 1 open"]);
    assert_eq!(flow.timeline[1].tone, Tone::Attention);
    assert_eq!(flow.changed_at, 0);

    let clean = view(
        &[started(0), at(1, EventKind::Review { fixed: 2, open: 0 })],
        2,
    );
    assert_eq!(clean.timeline[1].tone, Tone::Progress);
}

#[test]
fn a_merge_request_finishes_the_flow_and_every_step() {
    let flow = view(
        &[
            started(0),
            phase(0, Phase::of("review")),
            at(
                6 * MIN,
                EventKind::MergeRequest {
                    url: "https://x/88".into(),
                },
            ),
        ],
        60 * MIN,
    );

    assert_eq!(flow.state, State::Done);
    assert_eq!(flow.phase, Some(Phase::of("merge-request")));
    assert_eq!(flow.merge_request.as_deref(), Some("https://x/88"));
    assert_eq!(
        steps(&flow),
        vec![
            (StepStatus::Done, None),
            (StepStatus::Done, None),
            (StepStatus::Done, Some(6 * MIN)),
            (StepStatus::Done, Some(0)),
        ]
    );
    assert_eq!(flow.timeline.last().unwrap().text, "MR opened");
    assert_eq!(flow.timeline.last().unwrap().tone, Tone::Success);
}

const PR: &str = "https://github.com/a/b/pull/42";

#[test]
fn a_question_after_pr_is_waiting() {
    let events = [
        started(0),
        opened(MIN, PR),
        at(2 * MIN, EventKind::waiting("Ship with the race fix?")),
    ];
    let flow = view(&events, 3 * MIN);
    assert_eq!(flow.state, State::Waiting);
    assert_eq!(flow.blocker.as_deref(), Some("Ship with the race fix?"));
    assert_eq!(flow.merge_request.as_deref(), Some(PR));
    assert!(!flow.is_finished());
    assert!(
        flow.steps
            .iter()
            .all(|step| step.status == StepStatus::Done)
    );
}

#[test]
fn ended_after_pr_is_finished() {
    let flow = view(
        &[started(0), opened(MIN, PR), at(2 * MIN, EventKind::Ended)],
        3 * MIN,
    );
    assert_eq!(flow.state, State::Ended);
    assert!(flow.is_finished());
    assert_eq!(flow.merge_request.as_deref(), Some(PR));
}

#[test]
fn forge_update_does_not_revive_ended_worker() {
    let flow = view(
        &[
            started(0),
            opened(MIN, PR),
            at(2 * MIN, EventKind::Ended),
            merged(3 * MIN, PR),
        ],
        4 * MIN,
    );
    assert_eq!(flow.state, State::Ended);
    assert!(flow.merged);
    assert!(flow.is_finished());
}

fn opened(at_ms: u64, url: &str) -> Event {
    at(at_ms, EventKind::MergeRequest { url: url.into() })
}

fn merged(at_ms: u64, url: &str) -> Event {
    at(
        at_ms,
        EventKind::Merged {
            url: url.into(),
            into: None,
        },
    )
}

fn closed(at_ms: u64, url: &str) -> Event {
    at(at_ms, EventKind::MergeRequestClosed { url: url.into() })
}

#[test]
fn keeps_the_branch_a_merge_went_into_out_of_the_json() {
    let into = at(
        MIN,
        EventKind::Merged {
            url: PR.into(),
            into: Some("main".into()),
        },
    );

    let flow = view(&[started(0), into], 2 * MIN);

    assert_eq!(flow.merged_into.as_deref(), Some("main"));
    assert!(!serde_json::to_string(&flow).unwrap().contains("mergedInto"));
}

#[test]
fn a_merge_seen_at_review_finishes_the_flow_merged() {
    let events = [
        started(0),
        phase(0, Phase::of("review")),
        merged(6 * MIN, PR),
    ];
    let flow = view(&events, 60 * MIN);

    assert_eq!(flow.state, State::Done);
    assert!(flow.merged);
    assert_eq!(flow.phase, Some(Phase::of("merge-request")));
    assert_eq!(flow.merge_request.as_deref(), Some(PR));
    assert_eq!(flow.merged_into, None);
    assert_eq!(flow.changed_at, 6 * MIN);
    assert!(
        steps(&flow)
            .iter()
            .all(|(status, _)| *status == StepStatus::Done)
    );
    assert_eq!(flow.timeline.last().unwrap().text, "PR #42 merged");
    assert_eq!(flow.timeline.last().unwrap().tone, Tone::Success);
}

#[test]
fn an_open_or_merged_request_keeps_the_final_phase_after_worker_events() {
    for mr in [opened(2 * MIN, PR), merged(2 * MIN, PR)] {
        let events = [
            started(0),
            phase(MIN, Phase::of("review")),
            mr,
            at(4 * MIN, EventKind::Working),
            at(
                5 * MIN,
                EventKind::Idle {
                    note: "review finished".into(),
                },
            ),
        ];
        let flow = view(&events, 6 * MIN);
        assert_eq!(flow.state, State::Idle);
        assert_eq!(flow.phase, Some(Phase::of("merge-request")));
        assert_eq!(flow.merge_request.as_deref(), Some(PR));
        assert!(
            steps(&flow)
                .iter()
                .all(|(status, _)| *status == StepStatus::Done)
        );
    }
}

#[test]
fn a_custom_workflow_merge_keeps_its_last_phase_after_a_late_skill() {
    let events = [
        at(
            0,
            EventKind::Started {
                name: "csv".into(),
                request: "add csv".into(),
                mode: Mode::Auto,
                phases: Some(vec![Phase::of("build"), Phase::of("release")]),
                kind: None,
                workflow: None,
                prompt: None,
                merges: true,
            },
        ),
        phase(MIN, Phase::of("build")),
        merged(2 * MIN, PR),
        phase(3 * MIN, Phase::of("build")),
    ];
    let flow = view(&events, 4 * MIN);
    assert_eq!(flow.phase, Some(Phase::of("release")));
    assert_eq!(flow.state, State::Done);
}

#[test]
fn a_merge_of_an_open_one_keeps_the_flow_done_and_its_change_time() {
    let events = [started(0), opened(MIN, PR), merged(9 * MIN, PR)];
    let flow = view(&events, 60 * MIN);

    assert_eq!(flow.state, State::Done);
    assert!(flow.merged);
    assert_eq!(flow.changed_at, MIN, "the state did not change");
    assert_eq!(texts(&flow), vec!["started", "MR opened", "PR #42 merged"]);
    assert!(changes(
        fixtures::flow_id("x"),
        &events[..2],
        &EventKind::Merged {
            url: PR.into(),
            into: None
        },
        10 * MIN
    ));
    assert!(!changes(
        fixtures::flow_id("x"),
        &events,
        &EventKind::Merged {
            url: PR.into(),
            into: None
        },
        10 * MIN
    ));
}

#[test]
fn closing_the_open_one_takes_the_flow_back_to_idle_at_its_last_phase() {
    let events = [
        started(0),
        phase(0, Phase::of("review")),
        opened(5 * MIN, PR),
        closed(8 * MIN, PR),
    ];
    let flow = view(&events, 10 * MIN);

    assert_eq!(flow.state, State::Idle);
    assert!(!flow.is_finished());
    assert_eq!(flow.merge_request, None);
    assert_eq!(flow.phase, Some(Phase::of("merge-request")));
    assert_eq!(steps(&flow)[3], (StepStatus::Current, Some(5 * MIN)));
    assert_eq!(flow.changed_at, 8 * MIN);
    assert_eq!(flow.timeline.last().unwrap().text, "PR #42 closed");
    assert_eq!(flow.timeline.last().unwrap().tone, Tone::Attention);
}

#[test]
fn closing_another_or_a_merged_one_changes_nothing() {
    let other = view(
        &[
            started(0),
            opened(MIN, PR),
            closed(2 * MIN, "https://github.com/a/b/pull/41"),
        ],
        3 * MIN,
    );
    assert_eq!(other.state, State::Done);
    assert_eq!(other.merge_request.as_deref(), Some(PR));
    assert_eq!(texts(&other), vec!["started", "MR opened"]);

    let after_merge = view(&[started(0), merged(MIN, PR), closed(2 * MIN, PR)], 3 * MIN);
    assert_eq!(after_merge.state, State::Done);
    assert!(after_merge.merged);
}

#[test]
fn closing_a_pr_after_the_worker_ended_keeps_the_flow_ended() {
    let events = [
        started(0),
        phase(0, Phase::of("implement")),
        at(MIN, EventKind::Ended),
        opened(2 * MIN, PR),
        closed(3 * MIN, PR),
    ];
    let before_close = view(&events[..4], 10 * MIN);
    let flow = view(&events, 10 * MIN);
    assert_eq!(flow.state, State::Ended);
    assert!(flow.is_finished());
    assert_eq!(flow.merge_request, None);
    assert_eq!(flow.changed_at, 3 * MIN);
    assert_eq!(flow.timeline.last().unwrap().text, "PR #42 closed");
    assert_eq!(flow.steps[1].duration_ms, before_close.steps[1].duration_ms);
    assert_eq!(flow.steps[3].duration_ms, before_close.steps[3].duration_ms);
}

#[test]
fn closing_a_pr_opened_before_the_worker_ended_keeps_the_flow_ended() {
    let flow = view(
        &[
            started(0),
            opened(MIN, PR),
            at(2 * MIN, EventKind::Ended),
            closed(3 * MIN, PR),
        ],
        4 * MIN,
    );

    assert_eq!(flow.state, State::Ended);
    assert!(flow.is_finished());
    assert_eq!(flow.merge_request, None);
    assert_eq!(flow.timeline.last().unwrap().text, "PR #42 closed");
}

#[test]
fn ended_stops_the_clock_and_finishes_a_pr_open_flow() {
    let ended = view(
        &[
            started(0),
            phase(0, Phase::of("implement")),
            at(5 * MIN, EventKind::Ended),
        ],
        60 * MIN,
    );
    assert_eq!(ended.state, State::Ended);
    assert_eq!(steps(&ended)[1], (StepStatus::Current, Some(5 * MIN)));
    assert_eq!(texts(&ended), vec!["started", "phase: implement", "ended"]);

    let done = view(
        &[
            started(0),
            at(
                1,
                EventKind::MergeRequest {
                    url: "https://x/88".into(),
                },
            ),
            at(2, EventKind::Ended),
        ],
        3,
    );
    assert_eq!(done.state, State::Ended);
}

#[test]
fn a_silent_heartbeat_means_not_responding_unless_finished() {
    let running = [started(0), phase(0, Phase::of("implement"))];
    let beat = Some(10 * MIN);

    assert_eq!(
        fold(
            fixtures::flow_id("a"),
            &running,
            beat,
            10 * MIN + SILENT_AFTER_MS
        )
        .unwrap()
        .state,
        State::Working
    );
    assert_eq!(
        fold(
            fixtures::flow_id("a"),
            &running,
            beat,
            10 * MIN + SILENT_AFTER_MS + 1
        )
        .unwrap()
        .state,
        State::NotResponding
    );
    assert_eq!(
        fold(fixtures::flow_id("a"), &running, None, 99 * MIN)
            .unwrap()
            .state,
        State::Working
    );

    let ended = [started(0), at(1, EventKind::Ended)];
    assert_eq!(
        fold(fixtures::flow_id("a"), &ended, beat, 99 * MIN)
            .unwrap()
            .state,
        State::Ended
    );
}

fn flow_in(name: &str, state: State, changed_at: u64) -> FlowView {
    let mut flow = view(&[started(0)], 1);
    flow.id = fixtures::flow_id(&format!("{name}-{changed_at}"));
    flow.name = name.to_string();
    flow.state = state;
    flow.changed_at = changed_at;
    flow
}

#[test]
fn the_board_puts_flows_needing_you_first_then_ready_then_running_then_finished() {
    let board = board(
        vec![
            flow_in("idle", State::Idle, 1),
            flow_in("done-old", State::Done, 1),
            flow_in("working-old", State::Working, 2),
            flow_in("blocked", State::Blocked, 3),
            flow_in("done-new", State::Done, 4),
            flow_in("working-new", State::Delegated, 5),
            flow_in("silent", State::NotResponding, 6),
            flow_in("ended", State::Ended, 7),
            flow_in("waiting", State::Waiting, 0),
        ],
        100,
    );

    let names: Vec<&str> = board.flows.iter().map(|flow| flow.name.as_str()).collect();
    assert_eq!(
        names,
        vec![
            "silent",
            "blocked",
            "waiting",
            "idle",
            "working-new",
            "working-old",
            "ended",
            "done-new",
            "done-old"
        ]
    );
    assert_eq!(board.version, VIEW_VERSION);
    assert_eq!(board.now, 100);
    assert_eq!(board.count, 9);
    assert_eq!(board.needs_you, 3);
}

#[test]
fn resolves_an_id_then_the_unfinished_flow_then_the_newest_finished_one() {
    let flows = vec![
        flow_in("shop-221", State::Done, 1),
        flow_in("shop-221", State::Done, 5),
        flow_in("shop-230", State::Done, 2),
        flow_in("shop-230", State::Working, 1),
    ];

    let id = fixtures::flow_id("shop-221-1").to_string();
    assert_eq!(resolve(&flows, &id).unwrap().changed_at, 1);
    assert_eq!(resolve(&flows, &id.to_uppercase()), None);
    assert_eq!(resolve(&flows, "shop-221").unwrap().changed_at, 5);
    assert_eq!(resolve(&flows, "shop-230").unwrap().state, State::Done);
    assert_eq!(resolve(&flows, "shop-999"), None);
}

fn workspace(slot: u8, window: Option<&str>) -> EventKind {
    EventKind::Workspace {
        path: "/repo/.saaio/worktrees/shop-221".into(),
        branch: Some("flow/shop-221".into()),
        slot: Some(slot),
        window: window.map(String::from),
        agent: "claude".into(),
        base: None,
    }
}

#[test]
fn keeps_the_last_workspace_without_changing_the_state() {
    let flow = view(
        &[
            started(0),
            at(1, workspace(1, None)),
            at(2, workspace(1, Some("@14"))),
        ],
        3,
    );

    assert_eq!(
        flow.workspace.as_ref().and_then(|ws| ws.window.as_deref()),
        Some("@14")
    );
    assert_eq!(flow.workspace.as_ref().and_then(|ws| ws.slot), Some(1));
    assert_eq!(flow.state, State::Working);
    assert_eq!(flow.changed_at, 0);
    assert_eq!(texts(&flow), vec!["started"]);
    assert_eq!(view(&[started(0)], 1).workspace, None);
}

#[test]
fn moves_a_stacked_flow_onto_where_its_base_merged() {
    let mut stacked = workspace(1, None);
    if let EventKind::Workspace { base, .. } = &mut stacked {
        *base = Some("flow/shop-220".into());
    }
    let merged = EventKind::BaseMerged {
        base: "flow/shop-220".into(),
        onto: "main".into(),
    };

    let flow = view(&[started(0), at(1, stacked), at(2, merged)], 3);

    assert_eq!(
        flow.workspace.as_ref().and_then(|ws| ws.base.as_deref()),
        Some("main")
    );
    assert_eq!(
        flow.timeline
            .last()
            .map(|entry| (entry.text.as_str(), entry.tone)),
        Some(("base flow/shop-220 merged, now on main", Tone::Attention))
    );
    assert_eq!(flow.state, State::Working);
}

#[test]
fn keeps_the_base_a_stacked_flow_started_from() {
    let mut stacked = workspace(1, None);
    if let EventKind::Workspace { base, .. } = &mut stacked {
        *base = Some("flow/shop-220".into());
    }

    let flow = view(&[started(0), at(1, stacked)], 2);

    assert_eq!(
        flow.workspace.and_then(|ws| ws.base).as_deref(),
        Some("flow/shop-220")
    );
}

#[test]
fn ignores_a_second_started_event() {
    let flow = view(
        &[
            started(0),
            Event::new(
                5,
                EventKind::Started {
                    name: "other".into(),
                    request: "other".into(),
                    mode: Mode::Guided,
                    phases: None,
                    kind: None,
                    workflow: None,
                    prompt: None,
                    merges: true,
                },
            ),
        ],
        6,
    );

    assert_eq!(flow.name, "shop-221");
    assert_eq!(texts(&flow), vec!["started"]);
}

fn started_with(at: u64, phases: &[&str]) -> Event {
    Event::new(
        at,
        EventKind::Started {
            name: "shop-221".into(),
            request: "SHOP-221 add CSV export".into(),
            mode: Mode::Auto,
            phases: Some(phases.iter().copied().map(Phase::of).collect()),
            kind: None,
            workflow: None,
            prompt: None,
            merges: true,
        },
    )
}

#[test]
fn a_flow_walks_the_phases_it_started_with() {
    let flow = view(
        &[
            started_with(0, &["spec", "build", "ship"]),
            phase(MIN, Phase::of("build")),
        ],
        3 * MIN,
    );

    assert_eq!(
        flow.steps
            .iter()
            .map(|step| step.phase.name())
            .collect::<Vec<_>>(),
        ["spec", "build", "ship"]
    );
    assert_eq!(flow.phase, Some(Phase::of("build")));
    assert_eq!(
        steps(&flow),
        vec![
            (StepStatus::Done, None),
            (StepStatus::Current, Some(2 * MIN)),
            (StepStatus::Open, None),
        ]
    );
}

#[test]
fn a_log_without_its_phases_walks_the_builtin_four() {
    let flow = view(
        &[
            started(0),
            phase(MIN, Phase::of("design")),
            phase(2 * MIN, Phase::of("implement")),
        ],
        3 * MIN,
    );

    assert_eq!(flow.phase, Some(Phase::of("implement")));
    assert_eq!(texts(&flow), ["started", "phase: implement"]);
    assert_eq!(
        flow.steps
            .iter()
            .map(|step| step.phase.name())
            .collect::<Vec<_>>(),
        ["plan", "implement", "review", "merge-request"]
    );
}

#[test]
fn a_phase_the_flow_does_not_have_changes_nothing() {
    let events = [
        started_with(0, &["spec", "build"]),
        phase(MIN, Phase::of("spec")),
    ];

    let flow = view(
        &[
            events[0].clone(),
            events[1].clone(),
            phase(2 * MIN, Phase::of("review")),
        ],
        3 * MIN,
    );

    assert_eq!(flow.phase, Some(Phase::of("spec")));
    assert_eq!(texts(&flow), ["started", "phase: spec"]);
    assert!(!changes(
        fixtures::flow_id("x"),
        &events,
        &EventKind::Phase {
            phase: Phase::of("review")
        },
        3 * MIN
    ));
}

#[test]
fn a_merge_request_enters_the_last_phase_whatever_its_name() {
    let flow = view(
        &[
            started_with(0, &["spec", "build", "ship"]),
            phase(0, Phase::of("build")),
            at(
                MIN,
                EventKind::MergeRequest {
                    url: "https://x/88".into(),
                },
            ),
        ],
        2 * MIN,
    );

    assert_eq!(flow.phase, Some(Phase::of("ship")));
    assert!(
        flow.steps
            .iter()
            .all(|step| step.status == StepStatus::Done)
    );
}

#[test]
fn a_log_with_an_empty_phase_list_folds_without_steps() {
    let flow = view(
        &[
            started_with(0, &[]),
            phase(0, Phase::of("build")),
            at(
                MIN,
                EventKind::MergeRequest {
                    url: "https://x/88".into(),
                },
            ),
        ],
        2 * MIN,
    );

    assert_eq!(flow.state, State::Done);
    assert_eq!(flow.phase, None);
    assert_eq!(flow.steps, [] as [Step; 0]);
}

fn services(at_ms: u64, status: ServiceStatus, reason: Option<&str>) -> Event {
    at(
        at_ms,
        EventKind::Services {
            status,
            reason: reason.map(str::to_string),
        },
    )
}

#[test]
fn services_show_where_they_stand_without_moving_the_flow() {
    let idle = at(
        MIN,
        EventKind::Idle {
            note: "Plan ready.".into(),
        },
    );
    let events = [
        started(0),
        idle,
        services(6 * MIN, ServiceStatus::Pausing, None),
        services(6 * MIN + 1, ServiceStatus::Paused, None),
    ];

    let flow = view(&events, 7 * MIN);

    assert_eq!(flow.state, State::Idle);
    assert_eq!(flow.changed_at, MIN, "a pause is no change of the flow");
    assert_eq!(
        flow.services,
        Some(Services {
            status: ServiceStatus::Paused,
            since: 6 * MIN + 1,
            reason: None,
        })
    );
    assert_eq!(texts(&flow), vec!["started", "idle: Plan ready."]);
    assert_eq!(view(&events[..2], 7 * MIN).services, None);
}

#[test]
fn a_failed_pause_or_resume_is_a_problem_in_the_timeline() {
    let events = [
        started(0),
        services(
            MIN,
            ServiceStatus::PauseFailed,
            Some("docker is not running"),
        ),
        services(
            2 * MIN,
            ServiceStatus::ResumeFailed,
            Some("port 8003 is taken"),
        ),
    ];

    let flow = view(&events, 3 * MIN);

    let failures: Vec<_> = flow.timeline[1..]
        .iter()
        .map(|entry| (entry.text.as_str(), entry.tone))
        .collect();
    assert_eq!(
        failures,
        vec![
            ("pause failed: docker is not running", Tone::Problem),
            ("resume failed: port 8003 is taken", Tone::Problem),
        ]
    );
    let services = flow.services.unwrap();
    assert_eq!(services.status, ServiceStatus::ResumeFailed);
    assert_eq!(services.reason.as_deref(), Some("port 8003 is taken"));
    assert_eq!(flow.changed_at, 0);
}

fn turn_waiting(at_ms: u64) -> Event {
    at(
        at_ms,
        EventKind::TurnWaiting {
            command: "artisan test".into(),
            holder: "shop-42".into(),
        },
    )
}

#[test]
fn a_call_waiting_for_its_turn_shows_until_it_has_it() {
    let events = [
        started(0),
        at(MIN, EventKind::Working),
        turn_waiting(2 * MIN),
        at(5 * MIN, EventKind::TurnTaken),
    ];

    let waiting = view(&events[..3], 3 * MIN);
    assert_eq!(waiting.state, State::Working);
    assert_eq!(
        waiting.turn,
        Some(TurnWait {
            command: "artisan test".into(),
            holder: "shop-42".into(),
            since: 2 * MIN,
        })
    );
    assert_eq!(
        waiting.changed_at,
        view(&events[..2], 3 * MIN).changed_at,
        "waiting is no change of the flow"
    );
    assert_eq!(view(&events, 6 * MIN).turn, None);
}

#[test]
fn a_turn_stops_waiting_when_the_flow_stops_or_gets_a_prompt() {
    let stops = [
        EventKind::Idle {
            note: "Done.".into(),
        },
        EventKind::waiting("Which one?"),
        EventKind::Blocked {
            reason: "tests fail".into(),
        },
        EventKind::Ended,
        EventKind::Prompted,
    ];
    for stop in stops {
        let events = [
            started(0),
            at(MIN, EventKind::Working),
            turn_waiting(2 * MIN),
            at(3 * MIN, stop.clone()),
        ];
        assert_eq!(view(&events, 4 * MIN).turn, None, "{stop:?}");
    }
}

#[test]
fn waiting_for_a_turn_and_having_it_change_the_flow() {
    let events = [started(0), at(MIN, EventKind::Working)];
    let waiting = turn_waiting(2 * MIN);
    assert!(changes(
        fixtures::flow_id("x"),
        &events,
        &waiting.kind,
        2 * MIN
    ));
    assert!(
        !changes(
            fixtures::flow_id("x"),
            &events,
            &EventKind::TurnTaken,
            2 * MIN
        ),
        "nothing waited"
    );
    let events = [started(0), at(MIN, EventKind::Working), waiting];
    assert!(changes(
        fixtures::flow_id("x"),
        &events,
        &EventKind::TurnTaken,
        3 * MIN
    ));
}

#[test]
fn a_prompt_changes_the_flow_only_when_a_call_waited_for_its_turn() {
    let events = [started(0), at(MIN, EventKind::Working)];
    assert!(!changes(
        fixtures::flow_id("x"),
        &events,
        &EventKind::Prompted,
        2 * MIN
    ));
    let events = [
        started(0),
        at(MIN, EventKind::Working),
        turn_waiting(2 * MIN),
    ];
    assert!(changes(
        fixtures::flow_id("x"),
        &events,
        &EventKind::Prompted,
        3 * MIN
    ));
}

#[test]
fn services_still_fold_after_the_worker_ended() {
    let events = [
        started(0),
        at(MIN, EventKind::Ended),
        services(7 * MIN, ServiceStatus::Paused, None),
    ];

    let flow = view(&events, 8 * MIN);

    assert_eq!(flow.state, State::Ended);
    assert_eq!(flow.changed_at, MIN);
    assert_eq!(flow.services.unwrap().status, ServiceStatus::Paused);
}

fn started_as(kind: &str, workflow: Workflow, merges: bool) -> Event {
    Event::new(
        0,
        EventKind::Started {
            name: "shop-230".into(),
            request: "SHOP-230 why are refunds off".into(),
            mode: Mode::Guided,
            phases: None,
            kind: Some(kind.into()),
            workflow: Some(workflow),
            prompt: Some("/ship-fix {request}".into()),
            merges,
        },
    )
}

#[test]
fn takes_the_phases_kind_and_prompt_from_the_recorded_workflow() {
    let fix = Workflow::of(&[
        ("diagnose", &["diagnose-bug"]),
        ("implement", &["implement-plan"]),
    ]);
    let events = [
        started_as("fix", fix.clone(), true),
        phase(MIN, Phase::of("diagnose")),
    ];

    let flow = view(&events, 2 * MIN);

    assert_eq!(flow.kind.as_deref(), Some("fix"));
    assert_eq!(flow.workflow, Some(fix));
    assert_eq!(flow.prompt.as_deref(), Some("/ship-fix {request}"));
    assert!(flow.merges);
    assert_eq!(flow.phase, Some(Phase::of("diagnose")));
    assert_eq!(
        flow.steps
            .iter()
            .map(|step| step.phase.name())
            .collect::<Vec<_>>(),
        ["diagnose", "implement"]
    );
    let old = view(&[started(0)], MIN);
    assert_eq!((old.kind, old.workflow, old.merges), (None, None, true));
}

#[test]
fn a_first_phase_without_skills_starts_with_the_first_turn() {
    let research = Workflow::of(&[("research", &[])]);
    let events = [
        started_as("research", research, false),
        at(MIN, EventKind::Working),
    ];

    let flow = view(&events, 2 * MIN);

    assert_eq!(flow.phase, Some(Phase::of("research")));
    assert_eq!(texts(&flow), ["started", "phase: research"]);
    let asked = [
        started_as(
            "fix",
            Workflow::of(&[("diagnose", &["diagnose-bug"])]),
            true,
        ),
        at(MIN, EventKind::Working),
    ];
    assert_eq!(view(&asked, 2 * MIN).phase, None, "its skill starts it");
}

#[test]
fn a_flow_that_merges_nothing_is_done_once_it_answers() {
    let research = Workflow::of(&[("research", &[])]);
    let idle = |ms, note: &str| at(ms, EventKind::Idle { note: note.into() });
    let mut events = vec![
        started_as("research", research, false),
        at(MIN, EventKind::Working),
        idle(3 * MIN, "Refunds round per line."),
    ];

    let done = view(&events, 10 * MIN);
    assert_eq!(done.state, State::Done);
    assert_eq!(done.changed_at, 3 * MIN);
    assert_eq!(
        texts(&done).last(),
        Some(&"answered: Refunds round per line.")
    );
    assert_eq!(steps(&done), [(StepStatus::Done, Some(2 * MIN))]);
    assert!(done.is_clearable());
    assert!(!changes(
        fixtures::flow_id("7f3c"),
        &events,
        &events[2].kind,
        11 * MIN
    ));

    events.push(at(12 * MIN, EventKind::Working));
    let again = view(&events, 13 * MIN);
    assert_eq!(again.state, State::Working);
    assert!(!again.is_clearable());
    events.push(idle(14 * MIN, "And per invoice."));
    let answered = view(&events, 20 * MIN);
    assert_eq!(answered.state, State::Done);
    assert_eq!(steps(&answered), [(StepStatus::Done, Some(4 * MIN))]);
}

const WORKTREE: &str = "/repo/.saaio/worktrees/shop-221";

fn edited(at_ms: u64, path: &str) -> Event {
    at(at_ms, EventKind::Edited { path: path.into() })
}

fn idle(at_ms: u64, note: &str) -> Event {
    at(at_ms, EventKind::Idle { note: note.into() })
}

/// Planned, built, reviewed, and the review's turn ended: the person can ask for more.
fn reviewed() -> Vec<Event> {
    vec![
        started(0),
        at(0, workspace(1, None)),
        phase(MIN, Phase::of("plan")),
        phase(2 * MIN, Phase::of("implement")),
        phase(3 * MIN, Phase::of("review")),
        idle(4 * MIN, "review done"),
    ]
}

#[test]
fn steps_back_to_implement_on_an_edit_after_the_review_turn() {
    let mut events = reviewed();
    let edit = EventKind::Edited {
        path: format!("{WORKTREE}/src/csv.rs"),
    };
    assert!(changes(fixtures::flow_id("7f3c"), &events, &edit, 5 * MIN));
    events.push(at(5 * MIN, EventKind::Working));
    events.push(at(5 * MIN, edit.clone()));

    let flow = view(&events, 6 * MIN);

    assert_eq!(flow.phase, Some(Phase::of("implement")));
    assert_eq!(flow.state, State::Working);
    assert_eq!(flow.steps[1].status, StepStatus::Current);
    assert_eq!(texts(&flow).last(), Some(&"phase: implement (back)"));
    assert!(
        !changes(fixtures::flow_id("7f3c"), &events, &edit, 7 * MIN),
        "once is enough"
    );
}

#[test]
fn an_edit_in_the_turn_that_entered_review_is_part_of_the_review() {
    let mut events = reviewed();
    events.pop();
    events.push(edited(4 * MIN, &format!("{WORKTREE}/src/csv.rs")));

    assert_eq!(view(&events, 5 * MIN).phase, Some(Phase::of("review")));
}

#[test]
fn an_edit_outside_the_worktree_does_not_step_back() {
    let mut events = reviewed();
    events.push(edited(5 * MIN, "/tmp/scratch/mr.md"));
    events.push(edited(5 * MIN, "/repo/.saaio/worktrees/shop-2210/x.rs"));

    assert_eq!(view(&events, 6 * MIN).phase, Some(Phase::of("review")));
}

#[test]
fn an_edit_without_a_workspace_or_an_implement_phase_does_not_step_back() {
    let mut bare = reviewed();
    bare.remove(1);
    bare.push(edited(5 * MIN, &format!("{WORKTREE}/src/csv.rs")));
    assert_eq!(view(&bare, 6 * MIN).phase, Some(Phase::of("review")));

    let custom = [
        started_with(0, &["spec", "build", "ship"]),
        at(0, workspace(1, None)),
        phase(MIN, Phase::of("build")),
        phase(2 * MIN, Phase::of("ship")),
        idle(3 * MIN, "shipped"),
        edited(4 * MIN, &format!("{WORKTREE}/src/csv.rs")),
    ];
    assert_eq!(view(&custom, 5 * MIN).phase, Some(Phase::of("ship")));
}

#[test]
fn an_edit_at_or_before_implement_stays_where_it_is() {
    let events = [
        started(0),
        at(0, workspace(1, None)),
        phase(MIN, Phase::of("plan")),
        idle(2 * MIN, "plan written"),
        edited(3 * MIN, &format!("{WORKTREE}/.claude/plans/plan.md")),
    ];
    assert_eq!(view(&events, 4 * MIN).phase, Some(Phase::of("plan")));
}

#[test]
fn an_edit_after_the_merge_request_opened_only_works() {
    let mut events = reviewed();
    events.push(phase(5 * MIN, Phase::of("merge-request")));
    events.push(opened(6 * MIN, PR));
    events.push(idle(7 * MIN, "PR open"));
    events.push(at(8 * MIN, EventKind::Working));
    events.push(edited(8 * MIN, &format!("{WORKTREE}/src/csv.rs")));

    let flow = view(&events, 9 * MIN);
    assert_eq!(flow.phase, Some(Phase::of("merge-request")));
    assert_eq!(flow.state, State::Working);
}

#[test]
fn a_phase_skill_after_the_merge_request_moves_the_phase() {
    let mut events = reviewed();
    events.push(phase(5 * MIN, Phase::of("merge-request")));
    events.push(opened(6 * MIN, PR));
    events.push(idle(7 * MIN, "PR open"));
    let skill = EventKind::Phase {
        phase: Phase::of("implement"),
    };
    assert!(changes(fixtures::flow_id("7f3c"), &events, &skill, 8 * MIN));
    events.push(at(8 * MIN, skill));

    let flow = view(&events, 9 * MIN);

    assert_eq!(flow.phase, Some(Phase::of("implement")));
    assert_eq!(flow.state, State::Working);
    assert_eq!(flow.merge_request.as_deref(), Some(PR));
    assert_eq!(flow.steps[1].status, StepStatus::Current);
    assert_eq!(flow.steps[0].status, StepStatus::Done);
}

#[test]
fn a_phase_skill_after_the_merge_changes_nothing() {
    let mut events = reviewed();
    events.push(merged(5 * MIN, PR));
    events.push(phase(6 * MIN, Phase::of("implement")));

    let flow = view(&events, 7 * MIN);

    assert_eq!(flow.phase, Some(Phase::of("merge-request")));
    assert!(
        flow.steps
            .iter()
            .all(|step| step.status == StepStatus::Done)
    );
}

fn statuses(view: &FlowView) -> Vec<StepStatus> {
    view.steps.iter().map(|step| step.status).collect()
}

#[test]
fn later_phases_are_stale_once_back_at_implement_and_done_after_they_ran_again() {
    use StepStatus::{Current, Done, Open, Stale};
    let mut events = reviewed();
    events.push(edited(5 * MIN, &format!("{WORKTREE}/src/csv.rs")));
    assert_eq!(
        statuses(&view(&events, 6 * MIN)),
        [Done, Current, Stale, Open]
    );

    events.push(phase(7 * MIN, Phase::of("review")));
    events.push(phase(8 * MIN, Phase::of("merge-request")));
    events.push(opened(9 * MIN, PR));
    events.push(idle(10 * MIN, "PR open"));
    events.push(phase(11 * MIN, Phase::of("implement")));
    let back = view(&events, 12 * MIN);
    assert_eq!(statuses(&back), [Done, Current, Stale, Stale]);
    assert_eq!(back.steps[2].duration_ms, Some(3 * MIN));

    events.push(phase(13 * MIN, Phase::of("review")));
    assert_eq!(
        statuses(&view(&events, 14 * MIN)),
        [Done, Done, Current, Stale]
    );
    events.push(phase(15 * MIN, Phase::of("merge-request")));
    assert_eq!(statuses(&view(&events, 16 * MIN)), [Done; 4]);
}

#[test]
fn a_phase_skill_after_the_merge_request_runs_the_clock_again() {
    let mut events = reviewed();
    events.push(phase(5 * MIN, Phase::of("merge-request")));
    events.push(opened(6 * MIN, PR));
    events.push(idle(7 * MIN, "PR open"));
    events.push(phase(8 * MIN, Phase::of("implement")));

    let flow = view(&events, 10 * MIN);

    assert_eq!(
        flow.steps[1].duration_ms,
        Some(3 * MIN),
        "1 min, then 2 again"
    );
    assert_eq!(
        flow.steps[3].duration_ms,
        Some(MIN),
        "until the request opened"
    );
}

mod live {
    use super::*;
    use crate::live::{Call, Context, Live};
    use crate::store::FlowLog;
    use crate::view::{ContextUse, Level};

    fn seen(events: Vec<Event>) -> FlowView {
        let log = FlowLog {
            id: fixtures::flow_id("shop"),
            events,
            beat: None,
            live: Live {
                call: Some(Call {
                    id: "toolu_1".into(),
                    text: "running cargo test".into(),
                    at: 2,
                }),
                context: Context::of(41, 100, 2),
            },
        };
        views(&[log], 10).remove(0)
    }

    #[test]
    fn a_working_flow_shows_its_call_and_its_context_use() {
        let flow = seen(vec![started(0), at(1, EventKind::Working)]);

        assert_eq!(flow.call.as_deref(), Some("running cargo test"));
        assert_eq!(
            flow.context,
            Some(ContextUse {
                percent: 41,
                tokens: 41
            })
        );
    }

    #[test]
    fn a_delegated_flow_shows_its_call() {
        let delegated = EventKind::Delegated {
            description: "review".into(),
        };

        assert!(seen(vec![started(0), at(1, delegated)]).call.is_some());
    }

    #[test]
    fn a_flow_that_stopped_or_waits_for_its_turn_shows_no_call_but_its_context_use() {
        let idle = EventKind::Idle {
            note: "done".into(),
        };
        let waiting = EventKind::Waiting {
            question: "which?".into(),
            questions: Vec::new(),
            permission: false,
        };
        let blocked = EventKind::Blocked { reason: "x".into() };
        let turn = EventKind::TurnWaiting {
            command: "cargo test".into(),
            holder: "csv".into(),
        };
        for kind in [idle, waiting, blocked, turn] {
            let flow = seen(vec![started(0), at(1, kind.clone())]);

            assert_eq!(flow.call, None, "{kind:?}");
            assert!(flow.context.is_some(), "{kind:?}");
        }
    }

    #[test]
    fn a_finished_flow_shows_neither() {
        let flow = seen(vec![started(0), at(1, EventKind::Ended)]);

        assert_eq!((flow.call, flow.context), (None, None));
    }

    #[test]
    fn a_flow_without_a_call_or_a_context_use_shows_none() {
        let log = FlowLog {
            id: fixtures::flow_id("shop"),
            events: vec![started(0)],
            beat: None,
            live: Live::default(),
        };
        let flow = views(&[log], 10).remove(0);

        assert_eq!((flow.call, flow.context), (None, None));
    }

    #[test]
    fn a_log_that_folds_to_no_flow_does_not_lend_its_call_to_the_next() {
        let live = |text: &str| Live {
            call: Some(Call {
                id: "toolu_1".into(),
                text: text.into(),
                at: 2,
            }),
            context: None,
        };
        let cut_short = FlowLog {
            id: fixtures::flow_id("cut"),
            events: Vec::new(),
            beat: None,
            live: live("running the other flow's call"),
        };
        let working = FlowLog {
            id: fixtures::flow_id("shop"),
            events: vec![started(0), at(1, EventKind::Working)],
            beat: None,
            live: live("running cargo test"),
        };

        let flows = views(&[cut_short, working], 10);

        assert_eq!(flows.len(), 1);
        assert_eq!(flows[0].call.as_deref(), Some("running cargo test"));
    }

    #[test]
    fn a_context_use_is_more_pressing_the_fuller_it_is() {
        let level = |percent| ContextUse { percent, tokens: 0 }.level();

        assert_eq!(
            [0, 49, 50, 79, 80, 89, 90, 100].map(level),
            [
                Level::Low,
                Level::Low,
                Level::Mid,
                Level::Mid,
                Level::High,
                Level::High,
                Level::Critical,
                Level::Critical
            ]
        );
    }
}

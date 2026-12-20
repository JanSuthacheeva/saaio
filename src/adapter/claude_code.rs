//! Claude Code's `--settings` hooks and its hook events -> flow events and turns (pure)

pub mod live;

use std::path::Path;

use semver::Version;
use serde_json::{Value, json};

use crate::adapter::answer::turn_end;
use crate::adapter::calls::{created_merge_request, tool_call};
use crate::adapter::{Adapter, INTERRUPTED, Turn, cut, status_line, typed_skill};
use crate::event::{Choice, EventKind, Question};
use crate::workflow::Workflow;

/// The hook events saaio listens to.
const EVENTS: [&str; 11] = [
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "PostToolUseFailure",
    "PermissionRequest",
    "Stop",
    "StopFailure",
    "Interrupt",
    "SessionEnd",
    "PreCompact",
    "PostCompact",
];
/// Seconds Claude Code waits for `saaio hook` before it goes on without it.
const HOOK_TIMEOUT_SECS: u64 = 10;
/// Seconds Claude Code waits for `saaio hook` before a tool call: long enough for paused services
/// to come back (hook::RESUME_WAIT) and a heavy command to wait for its turn (hook::TURN_WAIT).
const TOOL_HOOK_TIMEOUT_SECS: u64 = 1_980;
/// Seconds Claude Code lets an asyncRewake waiter sleep before it ends it: a week.
const WAIT_TIMEOUT_SECS: u64 = 604_800;
/// The events that arm a session's waiter: its start (the master starts without a prompt) and
/// the end of a turn, a Stop or a failure. Never Interrupt: Claude Code (2.1.340) ignores the wake
/// of a waiter it started there, and that waiter would take over from one that still wakes it.
const WAIT_EVENTS: [&str; 3] = ["SessionStart", "Stop", "StopFailure"];
/// How many wakes in a row a waiter gets before Claude Code holds its news for the next prompt
/// (Claude Code's own cap since 2.1.333 is 8). Finite, so a `saaio wait` that keeps failing with
/// exit 2 does not wake the session forever.
pub const WAKE_CAP: u32 = 100;
const _: () = assert!(WAKE_CAP > 8, "past Claude Code's own cap");
/// The environment variable that sets WAKE_CAP.
pub const WAKE_CAP_ENV: &str = "CLAUDE_CODE_STOP_HOOK_BLOCK_CAP";
/// The first Claude Code that knows `--system-prompt-snapshot`.
const SNAPSHOT_SINCE: Version = Version::new(2, 1, 257);
/// plan-progress's report tool, whose answers carry the plan's task counts.
const PLAN_PROGRESS_TOOL: &str = "mcp__plan-progress__report";
/// How a Stop's background_tasks name a subagent: it finishes, unlike a shell or a monitor.
const SUBAGENT_TASK: &str = "subagent";

/// The arguments that make a resumed session read this launch's system prompt instead of the one
/// recorded on its first request: `--system-prompt-snapshot off`, for a `version` that knows it
/// (an unknown flag ends Claude Code at once), else none.
pub fn resume_args(version: Option<&Version>) -> Vec<String> {
    match version {
        Some(version) if *version >= SNAPSHOT_SINCE => {
            vec!["--system-prompt-snapshot".to_string(), "off".to_string()]
        }
        _ => Vec::new(),
    }
}

/// The --settings JSON: report_hooks, each event in WAIT_EVENTS also arming `<flow_exe> wait`, and
/// saaio's status line.
pub fn settings(flow_exe: &Path) -> String {
    let mut hooks = report_hooks(flow_exe);
    arm(&mut hooks, &waiter(flow_exe, &["wait"]));
    json!({ "hooks": hooks, "statusLine": status_line::entry(flow_exe, Adapter::ClaudeCode) })
        .to_string()
}

/// A plain session's --settings JSON: report_hooks and saaio's status line; it waits for no
/// master.
pub fn plain_settings(flow_exe: &Path) -> String {
    json!({
        "hooks": report_hooks(flow_exe),
        "statusLine": status_line::entry(flow_exe, Adapter::ClaudeCode),
    })
    .to_string()
}

/// Each event in EVENTS runs `<flow_exe> hook claude-code`, synchronously so the events reach the
/// log in order.
fn report_hooks(flow_exe: &Path) -> serde_json::Map<String, Value> {
    let handler = |timeout: u64| {
        json!({
            "type": "command",
            "command": flow_exe.display().to_string(),
            "args": ["hook", Adapter::ClaudeCode.name()],
            "timeout": timeout,
        })
    };
    EVENTS
        .iter()
        .map(|event| {
            let timeout = if *event == "PreToolUse" {
                TOOL_HOOK_TIMEOUT_SECS
            } else {
                HOOK_TIMEOUT_SECS
            };
            let hooks = json!([handler(timeout)]);
            let entry = if event.contains("ToolUse") || *event == "PermissionRequest" {
                json!({ "matcher": "*", "hooks": hooks })
            } else {
                json!({ "hooks": hooks })
            };
            (event.to_string(), json!([entry]))
        })
        .collect()
}

/// The master's --settings JSON: report_hooks, `<flow_exe> wait --master` on each event in
/// WAIT_EVENTS, and saaio's status line; the waiter itself reads [master] wake.
pub fn master_settings(flow_exe: &Path) -> String {
    let mut hooks = report_hooks(flow_exe);
    arm(&mut hooks, &waiter(flow_exe, &["wait", "--master"]));
    json!({ "hooks": hooks, "statusLine": status_line::entry(flow_exe, Adapter::ClaudeCode) })
        .to_string()
}

/// Adds `waiter` to each event in WAIT_EVENTS; settings and master_settings share it.
fn arm(hooks: &mut serde_json::Map<String, Value>, waiter: &Value) {
    for event in WAIT_EVENTS {
        let entry = hooks
            .entry(event)
            .or_insert_with(|| json!([{ "hooks": [] }]));
        entry[0]["hooks"]
            .as_array_mut()
            .expect("an entry holds a hooks list")
            .push(waiter.clone());
    }
}

/// A hook Claude Code runs in the background; its exit 2 wakes the session with its stderr.
fn waiter(flow_exe: &Path, args: &[&str]) -> Value {
    json!({
        "type": "command",
        "command": flow_exe.display().to_string(),
        "args": args,
        "asyncRewake": true,
        "timeout": WAIT_TIMEOUT_SECS,
    })
}

/// The flow events one Claude Code hook payload means. Of a subagent's events (agent_id set) only
/// a phase skill counts, as when a review runs in a fresh agent; the rest follows the main agent,
/// whose changed files are edits that may take the flow back to its build phase. A Stop beside
/// running subagents that asks nothing is delegated to them.
pub fn translate(payload: &Value, workflow: &Workflow) -> Vec<EventKind> {
    let tool = payload["tool_name"].as_str().unwrap_or("");
    let input = &payload["tool_input"];
    if payload.get("agent_id").is_some() {
        let starts_skill = payload["hook_event_name"] == "PreToolUse" && tool == "Skill";
        return match input["skill"].as_str() {
            Some(skill) if starts_skill => workflow
                .phase_of(skill)
                .map(|phase| vec![EventKind::Phase { phase }])
                .unwrap_or_default(),
            _ => Vec::new(),
        };
    }
    match payload["hook_event_name"].as_str().unwrap_or("") {
        "UserPromptSubmit" => {
            let mut kinds = vec![EventKind::Working, EventKind::Prompted];
            let skill = payload["prompt"].as_str().and_then(typed_skill);
            if let Some(phase) = skill.and_then(|skill| workflow.phase_of(skill)) {
                kinds.push(EventKind::Phase { phase });
            }
            kinds
        }
        "PreToolUse" => match tool {
            "Skill" => input["skill"]
                .as_str()
                .and_then(|skill| workflow.phase_of(skill))
                .map(|phase| vec![EventKind::Phase { phase }])
                .unwrap_or_default(),
            "Agent" if input["run_in_background"] != Value::Bool(true) => {
                let description = input["description"].as_str().unwrap_or("a subagent");
                vec![EventKind::Delegated {
                    description: cut(description),
                }]
            }
            "AskUserQuestion" => input["questions"][0]["question"]
                .as_str()
                .map(|question| {
                    vec![EventKind::Waiting {
                        question: cut(question),
                        questions: questions(input),
                        permission: false,
                    }]
                })
                .unwrap_or_default(),
            _ => Vec::new(),
        },
        "PostToolUse" => {
            let mut kinds = vec![EventKind::Working];
            match tool {
                PLAN_PROGRESS_TOOL => kinds.extend(plan_report(input, &payload["tool_response"])),
                "Bash" => {
                    let command = input["command"].as_str().unwrap_or("");
                    let stdout = payload["tool_response"]["stdout"].as_str().unwrap_or("");
                    if let Some(url) = created_merge_request(command, stdout) {
                        kinds.push(EventKind::MergeRequest { url });
                    }
                }
                "Edit" | "Write" | "MultiEdit" | "NotebookEdit" => {
                    let path = input["file_path"]
                        .as_str()
                        .or(input["notebook_path"].as_str());
                    if let Some(path) = path {
                        kinds.push(EventKind::Edited {
                            path: path.to_string(),
                        });
                    }
                }
                _ => {}
            }
            kinds
        }
        "PermissionRequest" if tool != "AskUserQuestion" && !tool.is_empty() => {
            let cwd = payload["cwd"].as_str().unwrap_or("");
            vec![EventKind::Waiting {
                question: cut(&format!("permission: {}", tool_call(tool, input, cwd))),
                questions: Vec::new(),
                permission: true,
            }]
        }
        "Stop" => stop(payload),
        "StopFailure" => vec![EventKind::Blocked {
            reason: failure(payload),
        }],
        "Interrupt" => vec![EventKind::Idle {
            note: INTERRUPTED.to_string(),
        }],
        "SessionEnd" if payload["reason"] == "prompt_input_exit" => vec![EventKind::Ended],
        _ => Vec::new(),
    }
}

/// A Stop's events: its answer, then the turn's end, or delegated to its running subagents.
fn stop(payload: &Value) -> Vec<EventKind> {
    let answer = payload["last_assistant_message"].as_str().unwrap_or("");
    let mut kinds = Vec::new();
    if !answer.trim().is_empty() {
        kinds.push(EventKind::Answer {
            text: answer.trim().to_string(),
        });
    }
    kinds.push(match delegated_stop(payload) {
        Some(names) => EventKind::Delegated {
            description: cut(&names),
        },
        None => turn_end(answer),
    });
    kinds
}

/// What a StopFailure failed on: "turn failed: rate_limit: API Error: Rate limit reached",
/// "turn failed: rate_limit" without a message, "unknown" without an error, cut to
/// REPORT_TEXT_LIMIT.
fn failure(payload: &Value) -> String {
    let error = payload["error"].as_str().unwrap_or("unknown");
    let message = payload["last_assistant_message"]
        .as_str()
        .unwrap_or("")
        .trim();
    if message.is_empty() {
        cut(&format!("turn failed: {error}"))
    } else {
        cut(&format!("turn failed: {error}: {message}"))
    }
}

/// The questions of an AskUserQuestion input; a malformed one is left out.
fn questions(input: &Value) -> Vec<Question> {
    let text = |value: &Value| value.as_str().unwrap_or_default().to_string();
    input["questions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|asked| asked["question"].is_string())
        .map(|asked| Question {
            header: text(&asked["header"]),
            question: text(&asked["question"]),
            options: asked["options"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|option| Choice {
                    label: text(&option["label"]),
                    description: text(&option["description"]),
                })
                .collect(),
            multi_select: asked["multiSelect"] == Value::Bool(true),
        })
        .collect()
}

/// A prompt or a compaction begins a turn, a Stop ends it unless background subagents still run
/// and it asks nothing (Claude Code resumes it with a hand-back prompt when one finishes; a shell or
/// monitor may never finish, a question waits for the person), and so does a StopFailure, even
/// beside them; the compaction's end leaves it at its prompt with no Stop, as does an interrupt
/// (an Esc, whoever and however); a subagent's (agent_id set) are not the session's.
pub fn turn(payload: &Value) -> Option<Turn> {
    if payload.get("agent_id").is_some() {
        return None;
    }
    match payload["hook_event_name"].as_str()? {
        "UserPromptSubmit" | "PreCompact" => Some(Turn::Began),
        "Stop" if delegated_stop(payload).is_some() => None,
        "Stop" | "StopFailure" => Some(Turn::Ended),
        "PostCompact" | "Interrupt" => Some(Turn::Idle),
        _ => None,
    }
}

/// The names a Stop is delegated to: its running subagents, when its message asks nothing.
fn delegated_stop(payload: &Value) -> Option<String> {
    let answer = payload["last_assistant_message"].as_str().unwrap_or("");
    if matches!(turn_end(answer), EventKind::Waiting { .. }) {
        return None;
    }
    running_subagents(&payload["background_tasks"])
}

/// The descriptions of the Stop's running or pending subagents, joined with ", "; None when none
/// runs. Shells and monitors are left out: a dev server or an Artifact watch never finishes.
fn running_subagents(tasks: &Value) -> Option<String> {
    let names: Vec<&str> = tasks
        .as_array()?
        .iter()
        .filter(|task| task["type"] == SUBAGENT_TASK)
        .filter(|task| task["status"] == "running" || task["status"] == "pending")
        .map(|task| task["description"].as_str().unwrap_or("a subagent"))
        .collect();
    (!names.is_empty()).then(|| names.join(", "))
}

/// tasks from "ok, N/M done", or blocked "item: note" when the item is reported blocked.
fn plan_report(input: &Value, response: &Value) -> Vec<EventKind> {
    if input["status"] == "blocked" {
        let item = match &input["item"] {
            Value::String(item) => item.clone(),
            Value::Null => String::new(),
            other => other.to_string(),
        };
        let reason = match input["note"].as_str() {
            Some(note) => format!("{item}: {note}"),
            None => item,
        };
        return vec![EventKind::Blocked {
            reason: cut(&reason),
        }];
    }
    task_counts(&text_of(response))
        .map(|(done, total)| vec![EventKind::Tasks { done, total }])
        .unwrap_or_default()
}

/// A tool response as text: a string, text blocks joined, or anything else as JSON.
fn text_of(response: &Value) -> String {
    match response {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|block| block["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        other => other.to_string(),
    }
}

/// "ok, 4/9 done" -> (4, 9); "ok, all 9 done" -> (9, 9).
fn task_counts(result: &str) -> Option<(u32, u32)> {
    if let Some(rest) = result.split("ok, all ").nth(1)
        && let Some((count, after)) = rest.split_once(' ')
        && after.starts_with("done")
    {
        let total = count.parse().ok()?;
        return Some((total, total));
    }
    let rest = result.split("ok, ").nth(1)?;
    let (counts, after) = rest.split_once(' ')?;
    if !after.starts_with("done") {
        return None;
    }
    let (done, total) = counts.split_once('/')?;
    Some((done.parse().ok()?, total.parse().ok()?))
}

#[cfg(test)]
mod tests;

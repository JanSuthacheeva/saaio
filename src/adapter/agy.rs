//! Antigravity CLI's (agy's) global plugin and launch arguments, its hook events -> flow events, and
//! the replies it reads (pure)

pub mod live;

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::adapter::answer::turn_end;
use crate::adapter::calls::created_merge_request;
use crate::adapter::{Adapter, LineReader, Reply, Turn, cut, status_line, typed_skill};
use crate::default_file::DefaultFile;
use crate::event::{Choice, EventKind, Question};
use crate::id::SessionId;
use crate::workflow::{Phase, Workflow};

/// The shell tool.
const SHELL: &str = "run_command";
/// The tool that asks the user.
const ASK: &str = "ask_question";
/// The tool that starts a subagent.
const SUBAGENT: &str = "invoke_subagent";
/// The tool that stops one (`Action` kill), which no message tells.
const SUBAGENTS: &str = "manage_subagents";
/// The tool that reads a file; agy has no Skill tool, a SKILL.md read is the phase signal.
const READ: &str = "read_file";
/// The tools that change a file, as hooks see them.
const WRITES: [&str; 2] = ["write_file", "edit_file"];

/// What makes agy load the folder it is in as the plugin `saaio`.
const MANIFEST: DefaultFile = DefaultFile {
    text: include_str!("agy/plugin.json"),
    earlier: &[],
};
/// The plugin's hooks: `$SAAIO_EXE hook agy` in a session saaio started, else `{}`; also `{}` in an
/// agy that session's shell tool runs, which sets $ANTIGRAVITY_AGENT. A PreToolUse may last as long
/// as it waits for services to come back (hook::RESUME_WAIT) and a turn (hook::TURN_WAIT).
const HOOKS: DefaultFile = DefaultFile {
    text: include_str!("agy/hooks.json"),
    earlier: &[],
};

/// The global plugin's files in agy's home (~/.gemini): agy takes hooks from no argument.
pub fn plugin(gemini_home: &Path) -> Vec<(PathBuf, DefaultFile)> {
    let folder = gemini_home.join("config/plugins/saaio");
    vec![
        (folder.join("plugin.json"), MANIFEST),
        (folder.join("hooks.json"), HOOKS),
    ]
}

/// The environment the plugin's hooks need: this binary, and no $ANTIGRAVITY_AGENT left from an agy
/// whose shell tool started saaio.
pub fn pane_env(flow_exe: &Path) -> Vec<(String, String)> {
    vec![
        ("SAAIO_EXE".to_string(), flow_exe.display().to_string()),
        ("ANTIGRAVITY_AGENT".to_string(), String::new()),
    ]
}

/// The arguments that pass saaio's status line (and, when `trusted` is set, trust for that
/// folder) for this session only, without changing agy's saved settings.
pub fn settings(flow_exe: &Path, trusted: Option<&Path>) -> Vec<String> {
    let mut settings = json!({ "statusLine": status_line::entry(flow_exe, Adapter::Agy) });
    if let Some(folder) = trusted {
        settings["trustedWorkspaces"] = json!([folder.display().to_string()]);
    }
    vec!["--settings".to_string(), settings.to_string()]
}

/// The flow events one agy hook payload means: first the session it runs in, then what it did.
/// A subagent runs every hook itself; its payloads say nothing about the worker. `last_line`
/// reads the transcript the payload names, which says what the payload lacks.
pub fn translate(payload: &Value, workflow: &Workflow, last_line: &LineReader) -> Vec<EventKind> {
    if of_subagent(payload) {
        return Vec::new();
    }
    let mut kinds: Vec<EventKind> = session(payload).into_iter().collect();
    let tool = payload["toolCall"]["name"].as_str().unwrap_or("");
    let args = &payload["toolCall"]["args"];
    match event(payload) {
        "PreInvocation" if begins_turn(payload) => {
            kinds.push(EventKind::Working);
            if prompted(payload, last_line) {
                kinds.push(EventKind::Prompted);
                let skill = payload["lastUserInput"].as_str().and_then(typed_skill);
                if let Some(phase) = skill.and_then(|skill| workflow.phase_of(skill)) {
                    kinds.push(EventKind::Phase { phase });
                }
            }
        }
        "PreToolUse" => match tool {
            READ => kinds
                .extend(read_skill_phase(args, workflow).map(|phase| EventKind::Phase { phase })),
            ASK => kinds.extend(question(args)),
            SUBAGENT => kinds.push(EventKind::Delegated {
                description: cut(&subagent(args)),
            }),
            _ => {}
        },
        "PostToolUse" if tool == SUBAGENT => {}
        "PostToolUse" => {
            kinds.push(EventKind::Working);
            if tool == SHELL {
                let command = args["CommandLine"].as_str().unwrap_or("");
                let output = payload["result"].as_str().unwrap_or("");
                kinds.extend(
                    created_merge_request(command, output)
                        .map(|url| EventKind::MergeRequest { url }),
                );
            } else if WRITES.contains(&tool)
                && let Some(path) = args["Path"].as_str()
            {
                kinds.push(EventKind::Edited {
                    path: path.to_string(),
                });
            }
        }
        "Stop" => kinds.extend(stop(payload, last_line)),
        _ => {}
    }
    kinds
}

/// The model's first step begins a turn, a Stop ends it unless a subagent it waits for is still
/// out (agy wakes the conversation with its message, and a second Stop follows); a subagent's are
/// not the session's.
pub fn turn(payload: &Value, last_line: &LineReader) -> Option<Turn> {
    if of_subagent(payload) {
        return None;
    }
    match event(payload) {
        "PreInvocation" if begins_turn(payload) => Some(Turn::Began),
        "Stop" if delegated(payload, last_line).is_some() => None,
        "Stop" => Some(Turn::Ended),
        _ => None,
    }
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

/// True for the PreInvocation that begins a turn: the model's first step, `invocationNum` 0. Its
/// later steps count on, also through a Stop hook's `continue`.
fn begins_turn(payload: &Value) -> bool {
    event(payload) == "PreInvocation" && payload["invocationNum"].as_u64() == Some(0)
}

/// True when the turn that begins answers a prompt someone typed, not a wake-up by a subagent's
/// message or a background command's end, which begins a turn with the old `lastUserInput`: the
/// transcript's last prompt or response is then the prompt. A transcript that cannot be read
/// counts as typed.
fn prompted(payload: &Value, last_line: &LineReader) -> bool {
    last_step(payload, last_line, &prompt_or_response).is_none_or(|step| step["type"] == PROMPT)
}

/// A transcript step's type for what the user typed.
const PROMPT: &str = "USER_INPUT";
/// A transcript step's type for what the model said or called.
const RESPONSE: &str = "PLANNER_RESPONSE";

/// The step `line` of a transcript is, when its type is one of `types`.
fn step_of(line: &str, types: &[&str]) -> Option<Value> {
    if !types.iter().any(|kind| line.contains(kind)) {
        return None;
    }
    let step: Value = serde_json::from_str(line).ok()?;
    let kind = step["type"].as_str()?;
    types.contains(&kind).then_some(step)
}

/// True for a transcript line that is a prompt or a response.
fn prompt_or_response(line: &str) -> bool {
    step_of(line, &[PROMPT, RESPONSE]).is_some()
}

/// The last step of the payload's transcript that `matches`; None when there is none, the
/// payload names no transcript or it cannot be read.
fn last_step(
    payload: &Value,
    last_line: &LineReader,
    matches: &'static dyn Fn(&str) -> bool,
) -> Option<Value> {
    let file = payload["transcriptPath"].as_str()?;
    let line = last_line(Path::new(file), matches)?;
    serde_json::from_str(&line).ok()
}

/// A Stop's events: its answer, then that the turn failed, is delegated to a subagent still out,
/// or ended.
fn stop(payload: &Value, last_line: &LineReader) -> Vec<EventKind> {
    let answer = answer(payload, last_line).unwrap_or_default();
    let mut kinds = Vec::new();
    if !answer.is_empty() {
        kinds.push(EventKind::Answer {
            text: answer.clone(),
        });
    }
    kinds.push(if let Some(reason) = failure(payload) {
        EventKind::Blocked { reason }
    } else if let Some(role) = delegated_stop(payload, &answer, last_line) {
        EventKind::Delegated {
            description: cut(&role),
        }
    } else {
        turn_end(&answer)
    });
    kinds
}

/// The subagent a Stop leaves the turn with, when it did not fail.
fn delegated(payload: &Value, last_line: &LineReader) -> Option<String> {
    if failure(payload).is_some() || payload["fullyIdle"] != Value::Bool(false) {
        return None;
    }
    let answer = answer(payload, last_line).unwrap_or_default();
    delegated_stop(payload, &answer, last_line)
}

/// The turn's closing message, which agy's Stop does not carry: the content of the transcript's
/// last prompt or response when it is a response that says something. None for a transcript
/// that cannot be read.
fn answer(payload: &Value, last_line: &LineReader) -> Option<String> {
    let step = last_step(payload, last_line, &prompt_or_response)?;
    let content = step["content"].as_str()?.trim();
    (step["type"] == RESPONSE && !content.is_empty()).then(|| content.to_string())
}

/// The role of the subagent a busy Stop (`fullyIdle` false) waits for, unless its answer asks
/// the person something: the transcript's last word of a subagent is its call, not that it
/// reported, failed or was stopped. A background command leaves a Stop busy too, with no subagent out.
fn delegated_stop(payload: &Value, answer: &str, last_line: &LineReader) -> Option<String> {
    if payload["fullyIdle"] != Value::Bool(false)
        || matches!(turn_end(answer), EventKind::Waiting { .. })
    {
        return None;
    }
    let step = last_step(payload, last_line, &subagent_call_or_end)?;
    subagent_call(&step).map(subagent)
}

/// A transcript step's type for what agy tells the conversation.
const NOTICE: &str = "SYSTEM_MESSAGE";

/// True for a transcript line that calls a subagent, or says that one is no longer out.
fn subagent_call_or_end(line: &str) -> bool {
    step_of(line, &[RESPONSE, NOTICE])
        .is_some_and(|step| subagent_call(&step).is_some() || subagent_ended(&step))
}

/// True for a step that says a subagent is no longer out: its message to the conversation, agy's own
/// about one that failed or went idle without a message, the call that stopped it. A background
/// command's end comes as a message too, its sender `<conversation>/task-<n>`.
fn subagent_ended(step: &Value) -> bool {
    let killed = step["tool_calls"].as_array().is_some_and(|calls| {
        calls
            .iter()
            .any(|call| call["name"] == SUBAGENTS && call["args"]["Action"] == "kill")
    });
    let told = message(step).is_some_and(|(sender, content)| {
        let of_subagent = ["Subagent ", "The subagent "]
            .iter()
            .any(|start| content.starts_with(start));
        let of_command = sender.contains("/task-");
        of_subagent || (sender != "system" && !of_command)
    });
    killed || told
}

/// The arguments of a response's invoke_subagent call.
fn subagent_call(step: &Value) -> Option<&Value> {
    let calls = step["tool_calls"].as_array()?;
    let call = calls.iter().find(|call| call["name"] == SUBAGENT)?;
    (step["type"] == RESPONSE).then_some(&call["args"])
}

/// Who sent the message a system step brings, and what it says ("[Message] timestamp=.. sender=<who>
/// priority=.. content=<what>").
fn message(step: &Value) -> Option<(&str, &str)> {
    if step["type"] != NOTICE {
        return None;
    }
    let (_, message) = step["content"].as_str()?.split_once("[Message] ")?;
    let (_, from) = message.split_once("sender=")?;
    let sender = from.split_whitespace().next()?;
    let content = from
        .split_once("content=")
        .map_or("", |(_, content)| content);
    Some((sender, content))
}

/// What a Stop failed on, when its turn ended on an error: "turn failed: <error>", "unknown"
/// without one, cut to REPORT_TEXT_LIMIT.
fn failure(payload: &Value) -> Option<String> {
    if payload["terminationReason"] != "ERROR" {
        return None;
    }
    let error = payload["error"].as_str().unwrap_or("").trim();
    let error = if error.is_empty() { "unknown" } else { error };
    Some(cut(&format!("turn failed: {error}")))
}

/// The phase a read_file call starts: its Path is a phase skill's SKILL.md.
fn read_skill_phase(args: &Value, workflow: &Workflow) -> Option<Phase> {
    let path = Path::new(args["Path"].as_str()?);
    if path.file_name()? != "SKILL.md" {
        return None;
    }
    let skill = path.parent()?.file_name()?.to_str()?;
    workflow.phase_of(skill)
}

/// The dialog an ask_question call shows: waiting on its first question, with all of them and
/// their options; none when it names no question.
fn question(args: &Value) -> Option<EventKind> {
    let text = |value: &Value| value.as_str().unwrap_or_default().to_string();
    let first = args["questions"][0]["question"].as_str()?;
    let questions = args["questions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|asked| asked["question"].is_string())
        .map(|asked| Question {
            header: String::new(),
            question: text(&asked["question"]),
            options: asked["options"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|option| Choice {
                    label: text(option),
                    description: String::new(),
                })
                .collect(),
            multi_select: asked["is_multi_select"] == Value::Bool(true),
        })
        .collect();
    Some(EventKind::Waiting {
        question: cut(first),
        questions,
        permission: false,
    })
}

/// What a subagent works as: its role, else its type.
fn subagent(args: &Value) -> String {
    ["Role", "TypeName"]
        .iter()
        .find_map(|key| args[*key].as_str().filter(|value| !value.is_empty()))
        .unwrap_or("a subagent")
        .to_string()
}

/// The payload is the hook whose reply can carry the session's instructions: the SessionStart of
/// the conversation itself, not of a subagent it started.
pub fn takes_instructions(payload: &Value) -> bool {
    event(payload) == "SessionStart" && !of_subagent(payload)
}

/// The one JSON line agy reads from a hook's stdout: `{}` for nothing, a Stop's news as the
/// reason to continue, a SessionStart's instructions as a system message step.
pub fn reply(reply: &Reply) -> String {
    let json = match reply {
        Reply::Nothing => json!({}),
        Reply::News(news) => json!({ "decision": "continue", "reason": news }),
        Reply::Instructions(text) => {
            json!({ "injectSteps": [{ "systemMessage": { "systemMessage": text } }] })
        }
    };
    json.to_string()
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

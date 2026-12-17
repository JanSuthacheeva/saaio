//! agy's transcript: where it may be, the peek lines in it

use std::collections::VecDeque;
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::{Lines, PeekLine, inside};

/// The reported transcript's real path when it lies in agy's brain folder, which keeps one folder per
/// conversation.
pub(super) fn transcript(gemini_home: &Path, reported: &str) -> Option<PathBuf> {
    inside(&gemini_home.join("antigravity-cli/brain"), reported)
}

/// The peek lines in a stretch of agy transcript; `cut` when its first line is the end of a longer
/// one. A result names no call: agy writes a response's results in the order of its calls.
pub(super) fn parse(text: &str, cut: bool) -> Vec<PeekLine> {
    let mut lines = text.lines();
    if cut {
        lines.next();
    }
    let mut peek = Lines::default();
    let mut open: VecDeque<String> = VecDeque::new();
    for (at, line) in lines.enumerate() {
        let Ok(step) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        match step["type"].as_str().unwrap_or("") {
            "USER_INPUT" => open.clear(),
            "PLANNER_RESPONSE" => {
                open.clear();
                peek.text(step["content"].as_str().unwrap_or(""));
                let calls = step["tool_calls"].as_array().into_iter().flatten();
                for (n, call) in calls.enumerate() {
                    let id = format!("{at}.{n}");
                    let name = name(call["name"].as_str().unwrap_or("tool"));
                    peek.call(Some(&id), name.to_string(), target(&call["args"]));
                    open.push_back(id);
                }
            }
            "GENERIC" => {
                if let Some(id) = open.pop_front() {
                    peek.answer(&id, result(&step));
                }
            }
            _ => {}
        }
    }
    peek.finish()
}

/// A tool by the name the peek shows in every harness.
fn name(tool: &str) -> &str {
    match tool {
        "run_command" => "Bash",
        "read_file" => "Read",
        "write_file" => "Write",
        "edit_file" => "Edit",
        other => other,
    }
}

/// What a call works on: its command, file, subagent or question, else agy's own summary.
fn target(args: &Value) -> String {
    ["CommandLine", "Path", "Role"]
        .iter()
        .map(|key| &args[*key])
        .chain([&args["questions"][0]["question"], &args["toolSummary"]])
        .find_map(Value::as_str)
        .and_then(|value| value.lines().next())
        .unwrap_or("")
        .to_string()
}

/// The first line of what a tool answered: its error, its output, else how it ended.
fn result(step: &Value) -> Option<String> {
    if step["status"] == "RUNNING" {
        return Some("runs in the background".to_string());
    }
    if let Some(error) = step["error"].as_str().filter(|error| !error.is_empty()) {
        return error.lines().next().map(String::from);
    }
    let content = step["content"].as_str()?;
    let said = content
        .split_once("\nCommand output:\n")
        .map_or(content, |(_, output)| output);
    said.lines()
        .map(str::trim)
        .find(|line| {
            !line.is_empty()
                && !["Created At: ", "Completed At: ", "Duration: "]
                    .iter()
                    .any(|stamp| line.starts_with(stamp))
        })
        .map(String::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recorded(name: &str) -> String {
        let file = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src/adapter/fixtures/agy")
            .join(format!("transcript_{name}.jsonl"));
        std::fs::read_to_string(file).unwrap()
    }

    fn tool(name: &str, target: &str) -> PeekLine {
        PeekLine::Tool {
            name: name.into(),
            target: target.into(),
        }
    }

    fn result(text: &str) -> PeekLine {
        PeekLine::Result(text.into())
    }

    #[test]
    fn puts_each_result_under_its_call_though_three_ran_in_one_response() {
        assert_eq!(
            parse(&recorded("tools"), false),
            [
                tool("Bash", "echo a"),
                result("Step was canceled"),
                tool("Bash", "echo a1"),
                result("a1"),
                tool("Bash", "false"),
                result("Command exited with code 1."),
                tool("Read", "/work/shop/README.txt"),
                result("file does not exist"),
                PeekLine::Text("ok".into()),
            ]
        );
    }

    #[test]
    fn shows_edits_a_subagent_and_what_agy_said() {
        assert_eq!(
            parse(&recorded("subagent_back"), false),
            [
                tool("Write", "/work/shop/a.txt"),
                result("Created file."),
                tool("Edit", "/work/shop/a.txt"),
                result("Made 1 replacement in /work/shop/a.txt starting at line 1 (+1/-1 lines)."),
                tool("Edit", "/work/shop/a.txt"),
                result("Applied 2 edits (2 replacements) in /work/shop/a.txt (+2/-2 lines)."),
                tool("invoke_subagent", "File Reader"),
                result("Created the following subagent:"),
                PeekLine::Text(
                    "I am waiting for the subagent to read `a.txt` and report its contents.".into()
                ),
                PeekLine::Text("FINISHED".into()),
            ]
        );
    }

    #[test]
    fn shows_a_background_command_as_one_and_a_call_without_a_result_as_running() {
        assert_eq!(
            parse(&recorded("background"), false),
            [
                tool("Bash", "sleep 45"),
                result("runs in the background"),
                PeekLine::Text("STARTED".into()),
            ]
        );

        let asks = serde_json::json!({"type": "PLANNER_RESPONSE", "tool_calls": [
            {"name": "ask_question", "args": {"questions": [{"question": "Cats or dogs?"}]}}
        ]});
        assert_eq!(
            parse(&asks.to_string(), false),
            [PeekLine::Now("ask_question(Cats or dogs?)".into())]
        );
    }

    #[test]
    fn leaves_out_a_result_whose_call_was_cut_off() {
        let text = recorded("tools");
        let (_, from_the_calls) = text.split_once("a file README.txt").unwrap();
        let (_, results) = from_the_calls.split_once("\"tool_calls\"").unwrap();

        assert_eq!(parse(results, true), [PeekLine::Text("ok".into())]);
    }

    #[test]
    fn takes_a_transcript_only_from_agys_brain_folder() {
        let home = tempfile::TempDir::new().unwrap();
        let logs = home
            .path()
            .join("antigravity-cli/brain/0a91/.system_generated/logs");
        std::fs::create_dir_all(&logs).unwrap();
        let file = logs.join("transcript_full.jsonl");
        std::fs::write(&file, "").unwrap();
        let outside = home.path().join("antigravity-cli/history.jsonl");
        std::fs::write(&outside, "").unwrap();

        assert_eq!(
            transcript(home.path(), &file.to_string_lossy()),
            Some(std::fs::canonicalize(&file).unwrap())
        );
        assert_eq!(transcript(home.path(), &outside.to_string_lossy()), None);
    }
}

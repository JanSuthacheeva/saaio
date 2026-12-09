//! The peek lines in Claude Code's session JSONL

use serde_json::Value;

use super::{Lines, PeekLine, first_line};

/// The peek lines in a stretch of Claude Code transcript; `cut` when its first line is the end of a
/// longer one. A subagent's lines (isSidechain) are left out.
pub(super) fn parse(text: &str, cut: bool) -> Vec<PeekLine> {
    let mut lines = text.lines();
    if cut {
        lines.next();
    }
    let mut peek = Lines::default();
    for line in lines {
        let Ok(entry) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if entry["isSidechain"] == true {
            continue;
        }
        let Some(blocks) = entry["message"]["content"].as_array() else {
            continue;
        };
        for block in blocks {
            match (entry["type"].as_str(), block["type"].as_str()) {
                (Some("assistant"), Some("text")) => {
                    peek.text(block["text"].as_str().unwrap_or(""));
                }
                (Some("assistant"), Some("tool_use")) => {
                    let name = block["name"].as_str().unwrap_or("Tool").to_string();
                    peek.call(block["id"].as_str(), name, target(&block["input"]));
                }
                (Some("user"), Some("tool_result")) => {
                    if let Some(id) = block["tool_use_id"].as_str() {
                        peek.answer(id, first_line(&block["content"]));
                    }
                }
                _ => {}
            }
        }
    }
    peek.finish()
}

/// The argument that says what a tool works on: a path, a command, a pattern or a description.
fn target(input: &Value) -> String {
    [
        "file_path",
        "path",
        "command",
        "pattern",
        "description",
        "skill",
        "url",
        "query",
        "prompt",
    ]
    .iter()
    .find_map(|key| input[*key].as_str())
    .and_then(|value| value.lines().next())
    .unwrap_or("")
    .to_string()
}

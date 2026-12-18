//! How a turn's closing message reads: waiting on its last question, else idle with a note

use crate::adapter::cut;
use crate::event::EventKind;

/// Waiting with the last sentence that asks (ends in "?", or starts "Let me know" or "Tell me")
/// of the answer's last line with text (not a code fence), or, when that line closes a list, of
/// the line that leads into the list: a question followed by its options. Else idle, with the
/// last line's last sentence: only a question needs the person. A line of code never asks: it is
/// the note as it stands.
pub fn turn_end(answer: &str) -> EventKind {
    let lines = lines(answer);
    let Some(last) = lines.last() else {
        return EventKind::Idle {
            note: "turn ended".to_string(),
        };
    };
    if last.code {
        return EventKind::Idle {
            note: cut(last.text),
        };
    }
    let closing = sentences(&plain(last.text));
    let asked = question(&closing).or_else(|| {
        let lead = lead_in(&lines)?;
        question(&sentences(&plain(lead)))
    });
    match asked {
        Some(question) => EventKind::waiting(cut(&question)),
        None => EventKind::Idle {
            note: cut(closing
                .last()
                .map_or(last.text, |sentence| sentence.as_str())),
        },
    }
}

/// A line of the answer with text.
struct Line<'a> {
    text: &'a str,
    /// Inside a code block.
    code: bool,
    /// Indented, as a line that goes on a list item is.
    indented: bool,
}

/// The answer's lines with text, past code fences.
fn lines(answer: &str) -> Vec<Line<'_>> {
    let mut code = false;
    let mut lines = Vec::new();
    for raw in answer.lines() {
        let text = raw.trim();
        if text.starts_with("```") {
            code = !code;
        } else if !text.is_empty() {
            let indented = raw.starts_with([' ', '\t']);
            lines.push(Line {
                text,
                code,
                indented,
            });
        }
    }
    lines
}

/// The line that leads into the list the answer closes with; None when its last line is not
/// part of a list, or code comes before the list.
fn lead_in<'a>(lines: &[Line<'a>]) -> Option<&'a str> {
    let listed = |line: &Line| !line.code && (line.indented || item(line.text).is_some());
    let (last, rest) = lines.split_last()?;
    if !listed(last) {
        return None;
    }
    let lead = rest.iter().rev().find(|line| !listed(line))?;
    (!lead.code).then_some(lead.text)
}

/// The last sentence that asks the person something.
fn question(sentences: &[String]) -> Option<String> {
    let asks = |sentence: &&String| {
        let lower = sentence.to_lowercase();
        sentence.ends_with('?') || lower.starts_with("let me know") || lower.starts_with("tell me")
    };
    sentences.iter().rev().find(asks).cloned()
}

/// A list item's text past its marker ("- ", "* ", "+ ", "1. "); None for a line that is no item.
fn item(line: &str) -> Option<&str> {
    line.strip_prefix("- ")
        .or_else(|| line.strip_prefix("* "))
        .or_else(|| line.strip_prefix("+ "))
        .or_else(|| {
            let (number, rest) = line.split_once(". ")?;
            (!number.is_empty() && number.chars().all(|c| c.is_ascii_digit())).then_some(rest)
        })
}

/// A Markdown line as plain text: no list marker, no emphasis or code ticks.
fn plain(line: &str) -> String {
    let text = line.trim();
    item(text)
        .unwrap_or(text)
        .chars()
        .filter(|c| !matches!(c, '*' | '_' | '`'))
        .collect::<String>()
        .trim()
        .to_string()
}

/// Sentences split after ".", "!" or "?" followed by whitespace.
fn sentences(text: &str) -> Vec<String> {
    let mut sentences = Vec::new();
    let mut current = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        current.push(c);
        if matches!(c, '.' | '!' | '?') && chars.peek().is_some_and(|next| next.is_whitespace()) {
            sentences.push(current.trim().to_string());
            current.clear();
        }
    }
    if !current.trim().is_empty() {
        sentences.push(current.trim().to_string());
    }
    sentences
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_for_the_person_only_when_the_last_line_asks() {
        let idle = |note: &str| EventKind::Idle { note: note.into() };

        assert_eq!(
            turn_end("Done.\n\n- **Which** approach: `A` or B? I lean A."),
            EventKind::waiting("Which approach: A or B?")
        );
        assert_eq!(
            turn_end("1. Shall I go on?"),
            EventKind::waiting("Shall I go on?")
        );
        assert_eq!(
            turn_end("Tests pass. Tell me which one to keep."),
            EventKind::waiting("Tell me which one to keep.")
        );
        assert_eq!(turn_end("All set. Tests pass."), idle("Tests pass."));
        assert_eq!(
            turn_end("Started the review.\n\nThe review is still running."),
            idle("The review is still running.")
        );
        assert_eq!(turn_end("  \n"), idle("turn ended"));
    }

    #[test]
    fn waits_on_a_question_before_its_options() {
        let question = EventKind::waiting("Which of these would you like me to do?");

        assert_eq!(
            turn_end(
                "Which of these would you like me to do?\n\n\
                 1. Count the fuzz targets in `.fuzz/fuzz_targets`\n\
                 2. Count the files in `src/adapter`"
            ),
            question
        );
        assert_eq!(
            turn_end("Which of these would you like me to do?\n- the fuzz targets\n- the files"),
            question
        );
        assert_eq!(
            turn_end(
                "Found two ways. Which of these would you like me to do?\n\n\
                 1. **Count** the fuzz targets\n   one line per target\n\n\
                 2. Count the files\n   - in src/adapter only"
            ),
            question
        );
        assert_eq!(
            turn_end("Changed three things:\n\n- a\n- b"),
            EventKind::Idle { note: "b".into() },
            "a summary that ends in a list asks nothing"
        );
        assert_eq!(
            turn_end("Is it right?\n\n```\n- a\n```\n\n- b"),
            EventKind::Idle { note: "b".into() },
            "a list stops at code"
        );
    }

    #[test]
    fn reads_past_a_closing_code_fence() {
        assert_eq!(
            turn_end("Wrote `answers.txt`:\n\n```\nColor: Green\n```\n"),
            EventKind::Idle {
                note: "Color: Green".into()
            }
        );
        assert_eq!(
            turn_end("Run this:\n\n```sql\nSELECT * FROM users WHERE id = ?\n```"),
            EventKind::Idle {
                note: "SELECT * FROM users WHERE id = ?".into()
            },
            "a line of code never asks"
        );
        assert_eq!(
            turn_end("```\n```"),
            EventKind::Idle {
                note: "turn ended".into()
            }
        );
    }
}

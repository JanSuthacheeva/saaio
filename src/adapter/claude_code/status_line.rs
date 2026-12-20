//! Claude Code's status line: saaio's entry in `--settings`, the context use its input reports,
//! and the user's own command (pure)

use std::path::Path;

use serde_json::{Value, json};

use crate::live::Context;

/// The statusLine entry of --settings: a command that runs `<flow_exe> statusline`. One in
/// --settings takes the place of the user's own, which `saaio statusline` runs itself.
pub(super) fn entry(flow_exe: &Path) -> Value {
    json!({
        "type": "command",
        "command": format!("{} statusline", shell_quoted(&flow_exe.display().to_string())),
    })
}

/// `text` in single quotes for a shell, a quote inside it closed and escaped.
fn shell_quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// The context use a status line input reports: context_window.used_percentage, which Claude Code
/// counts against the point where it compacts by itself, and total_input_tokens. None while it
/// has no percentage yet, before the session's first response.
pub fn context(input: &Value, now: u64) -> Option<Context> {
    let window = &input["context_window"];
    let percent = window["used_percentage"].as_f64()?;
    if !(0.0..=f64::from(u8::MAX)).contains(&percent) {
        return None;
    }
    Some(Context {
        percent: (percent.round() as u8).min(100),
        tokens: window["total_input_tokens"].as_u64().unwrap_or(0),
        at: now,
        exact: false,
    })
}

/// The command of the user's own status line: of the first of `settings`, nearest first, that
/// sets a statusLine other than saaio's own (`exe statusline`, which would run itself again);
/// None when that one is not of type command or names none.
pub fn users<'a>(settings: &'a [Value], exe: &Path) -> Option<&'a str> {
    let line = settings
        .iter()
        .map(|settings| &settings["statusLine"])
        .find(|line| {
            !line.is_null() && !line["command"].as_str().is_some_and(|line| own(line, exe))
        })?;
    let command = line["command"].as_str()?.trim();
    (line["type"] == "command" && !command.is_empty()).then_some(command)
}

/// Whether a command is `saaio statusline`: of this binary, or of any program called saaio.
fn own(command: &str, exe: &Path) -> bool {
    let Some(program) = command.trim().strip_suffix("statusline") else {
        return false;
    };
    if !program.ends_with(char::is_whitespace) {
        return false;
    }
    let program = Path::new(program.trim().trim_matches(['\'', '"']));
    program == exe || program.file_name().is_some_and(|name| name == "saaio")
}

/// The folder the session was started in (workspace.project_dir), where Claude Code reads the
/// project's settings; None when the input names none or not a whole path.
pub fn project_dir(input: &Value) -> Option<&Path> {
    let dir = Path::new(input["workspace"]["project_dir"].as_str()?);
    dir.is_absolute().then_some(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXE: &str = "/opt/my tools/saaio";

    fn fixture(name: &str) -> Value {
        let path = format!(
            "{}/src/adapter/fixtures/claude-code/{name}.json",
            env!("CARGO_MANIFEST_DIR")
        );
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    #[test]
    fn runs_saaio_statusline_as_the_status_line() {
        assert_eq!(
            entry(Path::new("/opt/my tools/saaio")),
            json!({ "type": "command", "command": "'/opt/my tools/saaio' statusline" })
        );
        assert_eq!(shell_quoted("/it's/saaio"), r"'/it'\''s/saaio'");
    }

    #[test]
    fn reads_the_context_use_claude_code_reports() {
        assert_eq!(
            context(&fixture("status_line"), 9),
            Some(Context {
                percent: 15,
                tokens: 60_970,
                at: 9,
                exact: false,
            })
        );
    }

    #[test]
    fn knows_no_context_use_before_claude_code_has_a_percentage() {
        assert_eq!(context(&fixture("status_line_start"), 9), None);
        assert_eq!(context(&json!({}), 9), None);
        assert_eq!(context(&json!("text"), 9), None);
    }

    #[test]
    fn rounds_a_percentage_and_keeps_it_within_a_hundred() {
        let of = |percent: Value| {
            let input = json!({ "context_window": { "used_percentage": percent } });
            context(&input, 0).map(|context| context.percent)
        };

        assert_eq!(of(json!(41.6)), Some(42));
        assert_eq!(of(json!(100)), Some(100));
        assert_eq!(of(json!(180)), Some(100));
        assert_eq!(of(json!(-3)), None);
        assert_eq!(of(json!(1e300)), None);
        assert_eq!(of(json!("15")), None);
    }

    #[test]
    fn takes_the_users_status_line_from_the_nearest_settings_that_set_one() {
        let near = json!({ "statusLine": { "type": "command", "command": " ./line.sh " } });
        let far = json!({ "statusLine": { "type": "command", "command": "far.sh" } });
        let none = json!({ "model": "opus" });

        assert_eq!(
            users(&[none.clone(), near.clone(), far.clone()], Path::new(EXE)),
            Some("./line.sh")
        );
        assert_eq!(users(&[far, near], Path::new(EXE)), Some("far.sh"));
        assert_eq!(users(&[none], Path::new(EXE)), None);
        assert_eq!(users(&[], Path::new(EXE)), None);
    }

    #[test]
    fn a_nearer_status_line_that_is_no_command_hides_a_farther_one() {
        let off = json!({ "statusLine": { "type": "other" } });
        let empty = json!({ "statusLine": { "type": "command", "command": " " } });
        let far = json!({ "statusLine": { "type": "command", "command": "far.sh" } });

        assert_eq!(users(&[off, far.clone()], Path::new(EXE)), None);
        assert_eq!(users(&[empty, far], Path::new(EXE)), None);
    }

    mod properties {
        use proptest::prelude::*;

        use crate::fuzzing;
        use crate::strategies;

        proptest! {
            #[test]
            fn any_input_reads_as_a_percentage_or_none(
                text in prop_oneof![strategies::hook_payload("claude-code"), strategies::text()],
            ) {
                fuzzing::status_line(&text);
            }
        }
    }

    #[test]
    fn a_status_line_that_is_saaios_own_is_left_out_for_the_next() {
        let line =
            |command: &str| json!({ "statusLine": { "type": "command", "command": command } });
        let far = line("far.sh");

        for own in [
            "saaio statusline",
            " ~/.cargo/bin/saaio  statusline ",
            "'/opt/my tools/saaio' statusline",
            "\"/usr/local/bin/saaio\" statusline",
        ] {
            assert_eq!(
                users(&[line(own), far.clone()], Path::new(EXE)),
                Some("far.sh"),
                "{own}"
            );
            assert_eq!(users(&[line(own)], Path::new(EXE)), None, "{own}");
        }
        for other in [
            "saaio status",
            "my-saaio-line.sh",
            "echo saaio statusline x",
            "statusline",
            "saaiostatusline",
            "~/bin/saaiostatusline",
            "saaio my-statusline",
        ] {
            assert_eq!(
                users(&[line(other), far.clone()], Path::new(EXE)),
                Some(other),
                "{other}"
            );
        }
        assert_eq!(
            users(&[line("statusline"), far], Path::new("")),
            Some("statusline"),
            "with no path of this binary"
        );
    }

    #[test]
    fn reads_the_folder_the_session_started_in() {
        assert_eq!(
            project_dir(&fixture("status_line")),
            Some(Path::new("/repo"))
        );
        assert_eq!(
            project_dir(&json!({ "workspace": { "project_dir": "repo" } })),
            None
        );
        assert_eq!(project_dir(&json!({ "workspace": {} })), None);
        assert_eq!(project_dir(&json!("text")), None);
    }
}

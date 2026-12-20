//! Tests of `saaio statusline`: the context use it keeps, the user's own status line it runs

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tempfile::TempDir;

use crate::support::*;

/// What Claude Code 2.1.348 hands a status line: 60970 tokens, 15 percent.
fn input() -> String {
    let file = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src/adapter/fixtures/claude-code/status_line.json");
    fs::read_to_string(file).unwrap()
}

/// `saaio statusline` in the folder `cwd`, as the session of `flow_id`.
fn command(home: &Path, cwd: &Path, flow_id: Option<&str>) -> Command {
    let mut command = saaio_command(home);
    command
        .arg("statusline")
        .current_dir(cwd)
        .env("CLAUDE_CONFIG_DIR", home.join("claude"));
    if let Some(id) = flow_id {
        command
            .env("SAAIO_FLOW_ID", id)
            .env("SAAIO_PROOF", key(home, id));
    }
    command
}

fn statusline(home: &Path, flow_id: Option<&str>, input: &str) -> Output {
    feed(command(home, home, flow_id), input)
}

/// Makes `line` the user's status line in their Claude home.
fn users_line(home: &Path, line: &str) {
    let claude = home.join("claude");
    fs::create_dir_all(&claude).unwrap();
    let settings = json!({ "statusLine": { "type": "command", "command": line } });
    fs::write(claude.join("settings.json"), settings.to_string()).unwrap();
}

fn context(home: &Path) -> Value {
    let board: Value = serde_json::from_str(&stdout(&saaio(home, &["status", "--json"]))).unwrap();
    board["flows"][0]["context"].clone()
}

#[test]
fn keeps_the_context_use_claude_code_reports_and_prints_nothing_without_a_line_of_the_users() {
    let home = TempDir::new().unwrap();
    let id = new_flow(home.path(), "shop-221");

    let output = statusline(home.path(), Some(&id), &input());

    assert!(output.status.success());
    assert_eq!(stdout(&output), "");
    assert_eq!(
        context(home.path()),
        json!({ "percent": 15, "tokens": 60_970 })
    );
    assert_eq!(server_log(home.path()), "");
}

#[test]
fn runs_the_users_own_status_line_with_the_same_input_and_prints_what_it_prints() {
    let home = TempDir::new().unwrap();
    let id = new_flow(home.path(), "shop-221");
    let script = home.path().join("my line.sh");
    executable(
        &script,
        "#!/bin/sh\nprintf '%s in %s\\nsecond row\\n' \"$(grep -c used_percentage)\" \"$(basename \"$PWD\")\"\n",
    );
    users_line(home.path(), &format!("'{}'", script.display()));

    let output = statusline(home.path(), Some(&id), &input());

    let folder = home.path().file_name().unwrap().to_str().unwrap();
    assert_eq!(stdout(&output), format!("1 in {folder}\nsecond row\n"));
    assert_eq!(context(home.path())["percent"], 15);
}

#[test]
fn a_status_line_of_the_folder_comes_before_the_one_of_the_claude_home() {
    let home = TempDir::new().unwrap();
    users_line(home.path(), "echo far");
    let repo = home.path().join("repo");
    fs::create_dir_all(repo.join(".claude")).unwrap();
    let near = json!({ "statusLine": { "type": "command", "command": "echo near" } });
    fs::write(repo.join(".claude/settings.json"), near.to_string()).unwrap();

    let output = feed(command(home.path(), &repo, None), input());

    assert_eq!(stdout(&output), "near\n");
}

#[test]
fn a_session_that_proves_no_flow_keeps_nothing_but_still_gets_the_users_line() {
    let home = TempDir::new().unwrap();
    let id = new_flow(home.path(), "shop-221");
    users_line(home.path(), "echo mine");
    let mut unproven = command(home.path(), home.path(), None);
    unproven
        .env("SAAIO_FLOW_ID", &id)
        .env("SAAIO_PROOF", "wrong");

    let outputs = [
        feed(unproven, input()),
        statusline(home.path(), None, &input()),
        statusline(home.path(), Some(&id), "not json"),
    ];

    for output in &outputs {
        assert!(output.status.success());
        assert_eq!(stdout(output), "mine\n");
    }
    assert_eq!(context(home.path()), Value::Null);
}

#[test]
fn before_claude_code_has_a_percentage_nothing_is_kept() {
    let home = TempDir::new().unwrap();
    let id = new_flow(home.path(), "shop-221");
    let file = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src/adapter/fixtures/claude-code/status_line_start.json");

    statusline(home.path(), Some(&id), &fs::read_to_string(file).unwrap());

    assert_eq!(context(home.path()), Value::Null);
    assert!(!home.path().join(format!("flows/{id}.context")).exists());
}

#[test]
fn a_status_line_of_the_users_that_fails_prints_nothing_and_says_why_in_the_log() {
    let home = TempDir::new().unwrap();
    let id = new_flow(home.path(), "shop-221");
    users_line(home.path(), "echo half; echo broken >&2; exit 4");

    let output = statusline(home.path(), Some(&id), &input());

    assert!(output.status.success());
    assert_eq!(stdout(&output), "");
    assert_eq!(stderr(&output), "");
    let log = server_log(home.path());
    assert!(log.contains("statusline: the status line"), "{log}");
    assert!(log.contains("broken"), "{log}");
    assert_eq!(context(home.path())["percent"], 15, "kept all the same");
}

#[test]
fn a_status_line_of_the_users_that_hangs_is_let_go() {
    let home = TempDir::new().unwrap();
    users_line(home.path(), "sleep 600");
    let started = Instant::now();

    let output = statusline(home.path(), None, &input());

    assert!(output.status.success());
    assert_eq!(stdout(&output), "");
    assert!(
        started.elapsed() < Duration::from_secs(30),
        "{:?}",
        started.elapsed()
    );
}

#[test]
fn the_settings_of_a_folder_the_agent_moved_into_are_not_used() {
    let home = TempDir::new().unwrap();
    users_line(home.path(), "echo mine");
    let nested = home.path().join("repo/vendor/other");
    fs::create_dir_all(nested.join(".claude")).unwrap();
    let theirs = json!({ "statusLine": { "type": "command", "command": "echo theirs" } });
    fs::write(nested.join(".claude/settings.json"), theirs.to_string()).unwrap();
    let project = home.path().join("repo");
    let mut reported: Value = serde_json::from_str(&input()).unwrap();
    reported["workspace"]["project_dir"] = json!(project);
    reported["workspace"]["current_dir"] = json!(nested);

    let output = feed(command(home.path(), &nested, None), reported.to_string());

    assert_eq!(stdout(&output), "mine\n");
}

#[test]
fn the_users_status_line_runs_in_the_folder_the_session_started_in() {
    let home = TempDir::new().unwrap();
    users_line(home.path(), "basename \"$PWD\"");
    let nested = home.path().join("repo/src");
    fs::create_dir_all(&nested).unwrap();
    let mut reported: Value = serde_json::from_str(&input()).unwrap();
    reported["workspace"]["project_dir"] = json!(home.path().join("repo"));

    let output = feed(command(home.path(), &nested, None), reported.to_string());

    assert_eq!(stdout(&output), "repo\n");
}

#[test]
fn a_status_line_of_the_users_that_is_saaio_statusline_is_not_run_again() {
    let home = TempDir::new().unwrap();
    let saaio = env!("CARGO_BIN_EXE_saaio");
    users_line(home.path(), &format!("'{saaio}' statusline"));
    let started = Instant::now();

    let output = statusline(home.path(), None, &input());

    assert!(output.status.success());
    assert_eq!(stdout(&output), "");
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "{:?}",
        started.elapsed()
    );
}

#[test]
fn a_status_line_of_the_users_that_runs_saaio_statusline_inside_runs_once() {
    let home = TempDir::new().unwrap();
    let (script, runs) = (home.path().join("line.sh"), home.path().join("runs"));
    let saaio = env!("CARGO_BIN_EXE_saaio");
    // Without a guard every run starts the next; the script gives up past 20 so a failure ends.
    let body = format!(
        "#!/bin/sh\necho run >> '{runs}'\n[ \"$(wc -l < '{runs}')\" -gt 20 ] && exit 0\nexec '{saaio}' statusline\n",
        runs = runs.display()
    );
    executable(&script, &body);
    users_line(home.path(), &script.display().to_string());

    let output = statusline(home.path(), None, &input());

    assert_eq!(fs::read_to_string(&runs).unwrap(), "run\n");
    assert!(output.status.success());
    assert_eq!(stdout(&output).trim(), "");
}

#[test]
fn a_status_line_of_the_users_that_prints_nothing_leaves_nothing_printed() {
    let home = TempDir::new().unwrap();
    users_line(home.path(), "true");

    let output = statusline(home.path(), None, &input());

    assert!(output.status.success());
    assert_eq!(stdout(&output), "");
}

#[test]
fn keeps_the_masters_context_use_with_its_proof_and_ignores_a_wrong_one() {
    let home = TempDir::new().unwrap();
    let mut wrong = saaio_command(home.path());
    wrong
        .arg("statusline")
        .current_dir(home.path())
        .env("CLAUDE_CONFIG_DIR", home.path().join("claude"))
        .env("SAAIO_MASTER", "1")
        .env("SAAIO_PROOF", "wrong");
    assert!(feed(wrong, input()).status.success());
    assert!(!home.path().join("waits/master.context").exists());

    let mut master = saaio_command(home.path());
    master
        .arg("statusline")
        .current_dir(home.path())
        .env("CLAUDE_CONFIG_DIR", home.path().join("claude"))
        .env("SAAIO_MASTER", "1")
        .env("SAAIO_PROOF", key(home.path(), "master"));
    let output = feed(master, input());

    assert!(output.status.success());
    let stored: Value =
        serde_json::from_str(&fs::read_to_string(home.path().join("waits/master.context")).unwrap())
            .unwrap();
    assert_eq!(stored["percent"], 15);
    assert_eq!(stored["tokens"], 60_970);
    assert_eq!(stored["exact"], true);
}

#[test]
fn agy_statusline_records_exact_percent_runs_users_line_and_never_keeps_email() {
    let home = TempDir::new().unwrap();
    let id = new_flow(home.path(), "shop-221");
    let settings = json!({
        "statusLine": { "type": "command", "command": "echo agy-user", "enabled": true }
    });

    let startup = json!({
        "product": "antigravity",
        "email": "secret@example.com",
        "context_window": {
            "total_input_tokens": 0,
            "context_window_size": 1_048_576,
            "used_percentage": 0,
            "current_usage": null,
        }
    });
    let reply = json!({
        "product": "antigravity",
        "email": "secret@example.com",
        "context_window": {
            "total_input_tokens": 42_000,
            "context_window_size": 1_048_576,
            "used_percentage": 37.4,
            "current_usage": { "input_tokens": 42_000 },
        }
    });
    let dot_gemini = home.path().join(".gemini/antigravity-cli");
    fs::create_dir_all(&dot_gemini).unwrap();
    fs::write(dot_gemini.join("settings.json"), settings.to_string()).unwrap();
    let run_agy = |payload: &Value| {
        let mut cmd = saaio_command(home.path());
        cmd.args(["statusline", "agy"])
            .current_dir(home.path())
            .env("HOME", home.path())
            .env("SAAIO_FLOW_ID", &id)
            .env("SAAIO_PROOF", key(home.path(), &id))
            .env_remove("CLAUDE_CONFIG_DIR");
        feed(cmd, payload.to_string())
    };

    let first = run_agy(&startup);
    assert!(first.status.success());
    assert_eq!(stdout(&first), "agy-user\n");
    assert!(!home.path().join(format!("flows/{id}.context")).exists());

    let second = run_agy(&reply);
    assert!(second.status.success());
    assert_eq!(stdout(&second), "agy-user\n");
    let raw = fs::read_to_string(home.path().join(format!("flows/{id}.context"))).unwrap();
    assert!(!raw.contains("secret@example.com"), "{raw}");
    assert!(!server_log(home.path()).contains("secret@example.com"));
    let stored: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(stored["percent"], 37);
    assert_eq!(stored["tokens"], 42_000);
    assert_eq!(stored["exact"], true);

    // Disabled user status line prints nothing but still records.
    let disabled = json!({
        "statusLine": { "type": "command", "command": "echo should-not-run", "enabled": false }
    });
    fs::write(
        home.path().join(".gemini/antigravity-cli/settings.json"),
        disabled.to_string(),
    )
    .unwrap();
    let mut updated = reply;
    updated["context_window"]["used_percentage"] = json!(55);
    let third = run_agy(&updated);
    assert!(third.status.success());
    assert_eq!(stdout(&third), "");
    let stored: Value =
        serde_json::from_str(&fs::read_to_string(home.path().join(format!("flows/{id}.context"))).unwrap())
            .unwrap();
    assert_eq!(stored["percent"], 55);
}

#[test]
fn an_unknown_statusline_adapter_is_silent_and_logged() {
    let home = TempDir::new().unwrap();
    let mut cmd = saaio_command(home.path());
    cmd.args(["statusline", "pi"]).current_dir(home.path());

    let output = feed(cmd, input());

    assert!(output.status.success());
    assert_eq!(stdout(&output), "");
    assert!(server_log(home.path()).contains("no status line adapter named pi"));
}

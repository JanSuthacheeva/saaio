//! `saaio statusline`: what Claude Code or agy runs as a session's status line: keeps the context
//! use it reports, then prints what the user's own status line prints

use std::io::Read;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context as _, Result};
use serde_json::Value;

use super::hook::MAX_EVENT;
use crate::adapter::{Adapter, Homes, status_line};
use crate::cli::context::Context;
use crate::cli::output::Document;
use crate::id::FlowId;
use crate::identity;
use crate::server_log;
use crate::store::{Store, Waiter};
use crate::workspace::process;

/// How long the user's own status line may take. Harnesses draw a status line anew after every
/// reply, so a slow one is let go.
const LIMIT: Duration = Duration::from_secs(5);

/// Set to 1 for the user's status line. A `saaio statusline` below it does nothing: it would run
/// the user's again, in a process group the limit of the one above never reaches, without end.
const INSIDE_ENV: &str = "SAAIO_STATUSLINE";

#[derive(Debug, clap::Args)]
pub struct Args {
    /// The harness: claude-code (the default) or agy
    adapter: Option<String>,
}

/// `saaio statusline`: records the context use the input on stdin reports for the master or the
/// flow this session proves to be, then runs the user's own status line with the same input, in the
/// folder the session started in (the input's workspace.project_dir, else this process's when it
/// names none that exists), and prints its output. Each step fails apart from the other: nothing
/// recorded still prints the user's line, and without one, or when it fails or passes LIMIT, it
/// prints nothing. Run by the user's status line itself it does nothing. Errors go to server.log,
/// never with the input payload.
pub fn run(args: &Args, ctx: &Context) -> Document {
    if ctx.env.saaio_statusline {
        return Document::Silent;
    }
    let cwd = std::env::current_dir().ok();
    let store = ctx.env.store(cwd.as_deref()).ok().flatten();
    let log = |text: &str| {
        if let Some(store) = &store {
            let line = format!("statusline: {text}");
            let _ = server_log::append(&ctx.env.server_log(store), ctx.now(), &line);
        }
    };
    let adapter = match args.adapter.as_deref() {
        None | Some("claude-code") => Adapter::ClaudeCode,
        Some("agy") => Adapter::Agy,
        Some(other) => {
            log(&format!("no status line adapter named {other}"));
            return Document::Silent;
        }
    };
    let mut input = Vec::new();
    if let Err(error) = std::io::stdin()
        .lock()
        .take(MAX_EVENT)
        .read_to_end(&mut input)
    {
        log(&format!("could not read the input: {error}"));
    }
    let reported = serde_json::from_slice::<Value>(&input).ok();
    let waiter = if ctx.env.is_master() {
        Some(Waiter::Master)
    } else {
        ctx.env
            .flow_id()
            .and_then(|id| FlowId::parse(id).ok())
            .map(Waiter::Flow)
    };
    if let (Some(store), Some(waiter), Some(reported)) = (&store, &waiter, &reported)
        && identity::proves(store, waiter, ctx.env.key())
        && let Err(error) = record(store, waiter, reported, ctx.now())
    {
        log(&format!("{error:#}"));
    }
    // Where the harness reads the project's settings: never a folder the agent moved into.
    let project = reported
        .as_ref()
        .and_then(status_line::project_dir)
        .filter(|dir| dir.is_dir());
    let Some(dir) = project.or(cwd.as_deref()) else {
        return Document::Silent;
    };
    let settings = settings_for(adapter, dir, &ctx.env.homes());
    let exe = std::env::current_exe().unwrap_or_default();
    let Some(command) = status_line::users(&settings, &exe) else {
        return Document::Silent;
    };
    match process::output_with_input(command, dir, INSIDE_ENV, &input, LIMIT) {
        Ok(printed) => match printed.trim_end_matches('\n') {
            "" => Document::Silent,
            line => Document::Text(line.to_string()),
        },
        Err(error) => {
            log(&format!("the status line `{command}`: {error:#}"));
            Document::Silent
        }
    }
}

/// Keeps the context use `input` reports as the master's or flow's; nothing while it reports none.
fn record(store: &Store, waiter: &Waiter, input: &Value, now: u64) -> Result<()> {
    let Some(context) = status_line::context(input, now) else {
        return Ok(());
    };
    match waiter {
        Waiter::Master => store
            .set_master_context(&context)
            .context("could not keep the master's context use"),
        Waiter::Flow(id) => store
            .set_context(*id, &context)
            .context("could not keep the context use"),
    }
}

/// The settings a status line may come from, nearest first. Claude Code: the project folder's
/// .claude/settings.local.json and .claude/settings.json, then the Claude home's settings.json.
/// agy: the Gemini home's antigravity-cli/settings.json. A file that is missing or not JSON is
/// left out.
fn settings_for(adapter: Adapter, cwd: &Path, homes: &Homes) -> Vec<Value> {
    let files = match adapter {
        Adapter::ClaudeCode => vec![
            cwd.join(".claude/settings.local.json"),
            cwd.join(".claude/settings.json"),
            homes.claude.join("settings.json"),
        ],
        Adapter::Agy => vec![homes.gemini.join("antigravity-cli/settings.json")],
        Adapter::Codex => Vec::new(),
    };
    files
        .iter()
        .filter_map(|file| serde_json::from_str(&std::fs::read_to_string(file).ok()?).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use std::fs;

    use serde_json::json;
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn reads_claude_settings_nearest_first_and_skips_what_does_not_read() {
        let dir = TempDir::new().unwrap();
        let (cwd, claude, gemini) = (
            dir.path().join("repo"),
            dir.path().join("claude"),
            dir.path().join("gemini"),
        );
        fs::create_dir_all(cwd.join(".claude")).unwrap();
        fs::create_dir_all(&claude).unwrap();
        fs::write(cwd.join(".claude/settings.local.json"), "{ not json").unwrap();
        fs::write(cwd.join(".claude/settings.json"), r#"{"a":1}"#).unwrap();
        fs::write(claude.join("settings.json"), r#"{"b":2}"#).unwrap();
        let homes = Homes { claude, gemini };

        assert_eq!(
            settings_for(Adapter::ClaudeCode, &cwd, &homes),
            [json!({"a": 1}), json!({"b": 2})]
        );
        assert_eq!(
            settings_for(
                Adapter::ClaudeCode,
                &dir.path().join("none"),
                &Homes {
                    claude: dir.path().join("no"),
                    gemini: dir.path().join("no"),
                }
            ),
            [] as [Value; 0]
        );
    }

    #[test]
    fn reads_agy_settings_from_gemini_home_only() {
        let dir = TempDir::new().unwrap();
        let (cwd, claude, gemini) = (
            dir.path().join("repo"),
            dir.path().join("claude"),
            dir.path().join("gemini"),
        );
        fs::create_dir_all(cwd.join(".claude")).unwrap();
        fs::create_dir_all(gemini.join("antigravity-cli")).unwrap();
        fs::write(cwd.join(".claude/settings.json"), r#"{"a":1}"#).unwrap();
        fs::write(
            gemini.join("antigravity-cli/settings.json"),
            r#"{"statusLine":{"type":"command","command":"agy.sh","enabled":true}}"#,
        )
        .unwrap();
        let homes = Homes { claude, gemini };

        assert_eq!(
            settings_for(Adapter::Agy, &cwd, &homes),
            [json!({"statusLine": {"type": "command", "command": "agy.sh", "enabled": true}})]
        );
    }
}

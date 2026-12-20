//! `saaio statusline`: what Claude Code runs as a worker's status line: keeps the context use it
//! reports, then prints what the user's own status line prints

use std::io::Read;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context as _, Result};
use serde_json::Value;

use super::hook::MAX_EVENT;
use crate::adapter::claude_code::status_line;
use crate::cli::context::Context;
use crate::cli::output::Document;
use crate::id::FlowId;
use crate::identity;
use crate::server_log;
use crate::store::{Store, Waiter};
use crate::workspace::process;

/// How long the user's own status line may take. Claude Code draws a status line anew after
/// every reply, so a slow one is let go.
const LIMIT: Duration = Duration::from_secs(5);

/// Set to 1 for the user's status line. A `saaio statusline` below it does nothing: it would run
/// the user's again, in a process group the limit of the one above never reaches, without end.
const INSIDE_ENV: &str = "SAAIO_STATUSLINE";

#[derive(Debug, clap::Args)]
pub struct Args {}

/// `saaio statusline`: records the context use the input on stdin reports for the flow this
/// session proves to be, then runs the user's own status line with the same input, in the folder
/// the session started in (the input's workspace.project_dir, else this process's when it names
/// none that exists), and prints its output. Each step fails apart from the other: nothing
/// recorded still prints the user's line, and without one, or when it fails or passes LIMIT, it
/// prints nothing. Run by the user's status line itself it does nothing. Errors go to server.log.
pub fn run(_args: &Args, ctx: &Context) -> Document {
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
    let mut input = Vec::new();
    if let Err(error) = std::io::stdin()
        .lock()
        .take(MAX_EVENT)
        .read_to_end(&mut input)
    {
        log(&format!("could not read the input: {error}"));
    }
    let reported = serde_json::from_slice::<Value>(&input).ok();
    let flow = ctx.env.flow_id().and_then(|id| FlowId::parse(id).ok());
    if let (Some(store), Some(id), Some(reported)) = (&store, flow, &reported)
        && identity::proves(store, &Waiter::Flow(id), ctx.env.key())
        && let Err(error) = record(store, id, reported, ctx.now())
    {
        log(&format!("{error:#}"));
    }
    // Where Claude Code reads the project's settings: never a folder the agent moved into.
    let project = reported
        .as_ref()
        .and_then(status_line::project_dir)
        .filter(|dir| dir.is_dir());
    let Some(dir) = project.or(cwd.as_deref()) else {
        return Document::Silent;
    };
    let settings = settings(dir, &ctx.env.claude_home());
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

/// Keeps the context use `input` reports as the flow's; nothing while it reports none.
fn record(store: &Store, id: FlowId, input: &Value, now: u64) -> Result<()> {
    match status_line::context(input, now) {
        Some(context) => store
            .set_context(id, &context)
            .context("could not keep the context use"),
        None => Ok(()),
    }
}

/// The settings a status line may come from, nearest first: the project folder's
/// .claude/settings.local.json and .claude/settings.json, then the Claude home's settings.json; a
/// file that is missing or not JSON is left out.
fn settings(cwd: &Path, claude_home: &Path) -> Vec<Value> {
    [
        cwd.join(".claude/settings.local.json"),
        cwd.join(".claude/settings.json"),
        claude_home.join("settings.json"),
    ]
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
    fn reads_the_settings_nearest_first_and_skips_what_does_not_read() {
        let dir = TempDir::new().unwrap();
        let (cwd, home) = (dir.path().join("repo"), dir.path().join("claude"));
        fs::create_dir_all(cwd.join(".claude")).unwrap();
        fs::create_dir_all(&home).unwrap();
        fs::write(cwd.join(".claude/settings.local.json"), "{ not json").unwrap();
        fs::write(cwd.join(".claude/settings.json"), r#"{"a":1}"#).unwrap();
        fs::write(home.join("settings.json"), r#"{"b":2}"#).unwrap();

        assert_eq!(settings(&cwd, &home), [json!({"a": 1}), json!({"b": 2})]);
        assert_eq!(
            settings(&dir.path().join("none"), &dir.path().join("no")),
            [] as [Value; 0]
        );
    }
}

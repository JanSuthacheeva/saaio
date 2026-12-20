//! Tests of `saaio hook agy`: one JSON line on stdout from every hook, a turn, news, instructions

use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::Output;

use serde_json::{Value, json};
use tempfile::TempDir;

use crate::support::*;

/// A recorded agy payload whose transcript is the recorded one `transcript`, copied into `home`.
fn recorded(home: &Path, name: &str, transcript: Option<&str>) -> String {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/adapter/fixtures/agy");
    let text = fs::read_to_string(fixtures.join(format!("{name}.json"))).unwrap();
    let mut payload: Value = serde_json::from_str(&text).unwrap();
    let file = home.join("transcript_full.jsonl");
    match transcript {
        Some(transcript) => {
            fs::copy(fixtures.join(format!("{transcript}.jsonl")), &file).unwrap();
        }
        None => {
            let _ = fs::remove_file(&file);
        }
    }
    payload["transcriptPath"] = file.to_str().unwrap().into();
    payload.to_string()
}

fn agy(home: &Path, flow_id: Option<&str>, payload: &str) -> Output {
    hook_with(home, &["agy"], flow_id, payload)
}

/// The one JSON object a hook printed: exit 0, nothing on stderr, one line on stdout.
fn reply(output: &Output) -> Value {
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{}", stderr(output));
    let text = stdout(output);
    assert_eq!(text.lines().count(), 1, "{text:?}");
    serde_json::from_str(&text).unwrap()
}

/// The instructions a SessionStart's reply carries.
fn instructions(reply: &Value) -> &str {
    reply["injectSteps"][0]["systemMessage"]["systemMessage"]
        .as_str()
        .unwrap_or_else(|| panic!("{reply}"))
}

fn message_for(home: &Path, id: &str, text: &str) {
    let line = format!("{{\"v\":1,\"at\":5,\"kind\":\"message\",\"text\":\"{text}\"}}\n");
    let mut log = fs::OpenOptions::new()
        .append(true)
        .open(home.join(format!("flows/{id}.jsonl")))
        .unwrap();
    log.write_all(line.as_bytes()).unwrap();
}

#[test]
fn a_turn_of_a_flow_is_recorded_and_every_hook_answers_an_empty_object() {
    let home = TempDir::new().unwrap();
    let id = new_flow(home.path(), "shop-221");
    let busy = home.path().join(format!("waits/{id}.busy"));
    let status = || stdout(&saaio(home.path(), &["status", "shop-221", "--json"]));

    let began = agy(
        home.path(),
        Some(&id),
        &recorded(home.path(), "pre_invocation", Some("transcript_typed")),
    );
    assert_eq!(reply(&began), json!({}));
    assert_eq!(fs::read_to_string(&busy).unwrap(), "turn");
    let working = status();
    assert!(working.contains(r#""state": "working""#), "{working}");
    assert!(
        working.contains(r#""id": "0a910000-0000-4000-8000-000000000006""#),
        "the session agy picked: {working}"
    );

    let wrote = agy(
        home.path(),
        Some(&id),
        &recorded(home.path(), "post_write_file", None),
    );
    assert_eq!(reply(&wrote), json!({}));

    let stopped = agy(
        home.path(),
        Some(&id),
        &recorded(home.path(), "stop", Some("transcript_answer")),
    );
    assert_eq!(reply(&stopped), json!({}));
    assert!(!busy.exists(), "idle after its Stop");
    let idle = status();
    assert!(idle.contains(r#""state": "idle""#), "{idle}");
    assert!(idle.contains(r#""answer": "A""#), "{idle}");
}

#[test]
fn a_stop_with_news_tells_agy_to_continue_with_it() {
    let home = TempDir::new().unwrap();
    let id = new_flow(home.path(), "shop-221");
    let busy = home.path().join(format!("waits/{id}.busy"));
    let begin = recorded(home.path(), "pre_invocation", Some("transcript_typed"));
    assert_eq!(reply(&agy(home.path(), Some(&id), &begin)), json!({}));
    let stop = recorded(home.path(), "stop", Some("transcript_answer"));
    message_for(home.path(), &id, "Tabs.");

    let handed = reply(&agy(home.path(), Some(&id), &stop));

    assert_eq!(handed["decision"], "continue");
    let news = handed["reason"].as_str().unwrap();
    assert!(news.contains("message from the saaio master:"), "{news}");
    assert!(news.contains("Tabs."), "{news}");
    assert!(busy.exists(), "it goes on with the news");
    let detail = stdout(&saaio(home.path(), &["status", "shop-221", "--json"]));
    assert!(detail.contains(r#""state": "working""#), "{detail}");

    let continued = recorded(home.path(), "stop_continued", Some("transcript_answer"));
    assert_eq!(
        reply(&agy(home.path(), Some(&id), &continued)),
        json!({}),
        "delivered once"
    );
    assert!(!busy.exists());
}

#[test]
fn a_busy_stop_with_a_subagent_out_hands_no_news_over_yet() {
    let home = TempDir::new().unwrap();
    let id = new_flow(home.path(), "shop-221");
    let begin = recorded(home.path(), "pre_invocation", Some("transcript_typed"));
    assert_eq!(reply(&agy(home.path(), Some(&id), &begin)), json!({}));
    message_for(home.path(), &id, "Tabs.");

    let out = recorded(
        home.path(),
        "stop_subagent_out",
        Some("transcript_subagent_out"),
    );
    assert_eq!(reply(&agy(home.path(), Some(&id), &out)), json!({}));
    let detail = stdout(&saaio(home.path(), &["status", "shop-221", "--json"]));
    assert!(detail.contains(r#""state": "delegated""#), "{detail}");
    assert!(
        home.path().join(format!("waits/{id}.busy")).exists(),
        "the turn goes on"
    );

    let back = recorded(
        home.path(),
        "stop_subagent_back",
        Some("transcript_subagent_back"),
    );
    assert_eq!(
        reply(&agy(home.path(), Some(&id), &back))["decision"],
        "continue"
    );
}

#[test]
fn a_workers_session_start_gets_its_instructions() {
    let home = TempDir::new().unwrap();
    let id = new_flow(home.path(), "shop-221");
    let start = recorded(home.path(), "session_start", None);

    let plain_base = reply(&agy(home.path(), Some(&id), &start));

    let text = instructions(&plain_base);
    assert!(text.starts_with("You run as a worker of saaio"), "{text}");
    assert!(
        text.contains("read its SKILL.md only when you begin"),
        "{text}"
    );
    assert!(!text.contains("Your branch stands on"), "{text}");

    let stacked = "eeee0000-0000-4000-8000-000000000000";
    seed(
        home.path(),
        stacked,
        &[
            r#"{"v":1,"at":1000,"kind":"started","name":"shop-222","request":"x","mode":"auto"}"#,
            r#"{"v":1,"at":1500,"kind":"workspace","path":"/repo/.saaio/worktrees/shop-222","branch":"flow/shop-222","slot":1,"window":"saaio-ui","agent":"agy","base":"flow/shop-221"}"#,
        ],
    );
    let on_base = reply(&agy(home.path(), Some(stacked), &start));
    let text = instructions(&on_base);
    assert!(
        text.contains("open your merge request against flow/shop-221"),
        "{text}"
    );

    let subagent = recorded(home.path(), "subagent_session_start", None);
    assert_eq!(
        reply(&agy(home.path(), Some(&id), &subagent)),
        json!({}),
        "a subagent is no worker"
    );
}

#[test]
fn a_plain_sessions_start_gets_no_instructions() {
    let home = TempDir::new().unwrap();
    let id = "dddd0000-0000-4000-8000-000000000000";
    seed(
        home.path(),
        id,
        &[
            r#"{"v":1,"at":1000,"kind":"started","name":"scratch","request":"","mode":"plain"}"#,
            r#"{"v":1,"at":1500,"kind":"workspace","path":"/tmp","branch":null,"slot":null,"window":"saaio-ui","agent":"agy"}"#,
        ],
    );
    let start = recorded(home.path(), "session_start", None);

    assert_eq!(reply(&agy(home.path(), Some(id), &start)), json!({}));
    let detail = stdout(&saaio(home.path(), &["status", "scratch", "--json"]));
    assert!(
        detail.contains(r#""id": "0a910000-0000-4000-8000-000000000006""#),
        "its session is still recorded: {detail}"
    );
}

#[test]
fn the_masters_session_start_gets_master_md_or_saaios_own_text() {
    let home = TempDir::new().unwrap();
    let start = recorded(home.path(), "session_start", None);
    let as_master = || {
        let mut command = hook_command(home.path(), &["agy"], None);
        command
            .env("SAAIO_MASTER", "1")
            .env("SAAIO_PROOF", key(home.path(), "master"));
        reply(&feed(command, &start))
    };

    let built_in = as_master();
    assert_eq!(
        instructions(&built_in),
        include_str!("../../src/server/master.md")
    );
    assert_eq!(
        fs::read_to_string(home.path().join("waits/master.session")).unwrap(),
        "0a910000-0000-4000-8000-000000000006"
    );

    // SAAIO_CONFIG names a file in the store's folder, so master.md lives beside it.
    fs::write(home.path().join("master.md"), "Be the master.\n").unwrap();
    assert_eq!(instructions(&as_master()), "Be the master.\n");
}

#[test]
fn whatever_goes_wrong_agy_still_reads_an_empty_object() {
    let home = TempDir::new().unwrap();
    let id = new_flow(home.path(), "shop-221");
    let stop = recorded(home.path(), "stop", Some("transcript_answer"));
    message_for(home.path(), &id, "Tabs.");

    assert_eq!(
        reply(&agy(home.path(), Some(&id), "not json")),
        json!({}),
        "garbage on stdin"
    );
    assert_eq!(
        reply(&agy(home.path(), Some(&id), "")),
        json!({}),
        "nothing on stdin"
    );
    assert_eq!(
        reply(&agy(home.path(), None, &stop)),
        json!({}),
        "nobody's session"
    );
    let mut forged = hook_command(home.path(), &["agy"], None);
    forged
        .env("SAAIO_FLOW_ID", &id)
        .env("SAAIO_PROOF", "not-the-key");
    assert_eq!(reply(&feed(forged, &stop)), json!({}), "a wrong proof");
    let mut no_id = hook_command(home.path(), &["agy"], None);
    no_id.env("SAAIO_FLOW_ID", "../../escaped");
    assert_eq!(reply(&feed(no_id, &stop)), json!({}), "no flow id");
    let missing = "0b5e4000-0000-4000-8000-000000000000";
    assert_eq!(
        reply(&agy(home.path(), Some(missing), &stop)),
        json!({}),
        "no such flow"
    );

    let log = server_log(home.path());
    assert!(log.contains("the event is not JSON"), "{log}");
    assert!(log.contains("SAAIO_PROOF does not prove"), "{log}");
    let flow = fs::read_to_string(home.path().join(format!("flows/{id}.jsonl"))).unwrap();
    assert!(
        !flow.contains(r#""kind":"answer""#),
        "nothing was recorded: {flow}"
    );
}

#[test]
fn a_stop_whose_transcript_is_gone_still_ends_the_turn() {
    let home = TempDir::new().unwrap();
    let id = new_flow(home.path(), "shop-221");
    let begin = recorded(home.path(), "pre_invocation", Some("transcript_typed"));
    assert_eq!(reply(&agy(home.path(), Some(&id), &begin)), json!({}));

    let stop = recorded(home.path(), "stop", None);
    assert_eq!(reply(&agy(home.path(), Some(&id), &stop)), json!({}));

    let detail = stdout(&saaio(home.path(), &["status", "shop-221", "--json"]));
    assert!(detail.contains(r#""state": "idle""#), "{detail}");
    let log = server_log(home.path());
    assert!(log.contains("could not read the transcript"), "{log}");
}

#[test]
fn an_adapter_saaio_does_not_know_prints_nothing() {
    let home = TempDir::new().unwrap();
    let id = new_flow(home.path(), "shop-221");

    let output = hook_with(home.path(), &["pi"], Some(&id), "{}");

    assert!(output.status.success());
    assert!(output.stdout.is_empty() && output.stderr.is_empty());
}

#[test]
fn a_tool_call_shows_with_the_context_use_the_transcript_records() {
    let home = TempDir::new().unwrap();
    let id = new_flow(home.path(), "shop-221");
    let flow = || -> Value {
        let board: Value =
            serde_json::from_str(&stdout(&saaio(home.path(), &["status", "--json"]))).unwrap();
        board["flows"][0].clone()
    };

    let pre = recorded(home.path(), "pre_run_command", Some("transcript_tools"));
    reply(&agy(home.path(), Some(&id), &pre));

    assert_eq!(flow()["call"], "running echo exit1");
    assert_eq!(flow()["context"], json!({ "percent": 4, "tokens": 12_339 }));

    let post = recorded(home.path(), "post_run_command", Some("transcript_tools"));
    reply(&agy(home.path(), Some(&id), &post));

    assert_eq!(flow()["call"], Value::Null);
    assert_eq!(flow()["context"]["percent"], 4);
}

#[test]
fn transcript_fallback_does_not_overwrite_an_exact_context_reading() {
    let home = TempDir::new().unwrap();
    let id = new_flow(home.path(), "shop-221");
    let exact = json!({
        "percent": 63,
        "tokens": 110_000,
        "at": 10,
        "exact": true,
    });
    fs::write(
        home.path().join(format!("flows/{id}.context")),
        exact.to_string(),
    )
    .unwrap();

    let post = recorded(home.path(), "post_run_command", Some("transcript_tools"));
    reply(&agy(home.path(), Some(&id), &post));

    let stored: Value = serde_json::from_str(
        &fs::read_to_string(home.path().join(format!("flows/{id}.context"))).unwrap(),
    )
    .unwrap();
    assert_eq!(stored, exact);
}

#[test]
fn an_agy_masters_transcript_context_is_kept_unless_exact() {
    let home = TempDir::new().unwrap();
    let post = recorded(home.path(), "post_run_command", Some("transcript_tools"));
    let master_hook = |home: &Path, payload: &str| {
        let mut command = saaio_command(home);
        command
            .args(["hook", "agy"])
            .current_dir(home)
            .env("SAAIO_MASTER", "1")
            .env("SAAIO_PROOF", key(home, "master"));
        feed(command, payload)
    };

    reply(&master_hook(home.path(), &post));
    let stored: Value = serde_json::from_str(
        &fs::read_to_string(home.path().join("waits/master.context")).unwrap(),
    )
    .unwrap();
    assert_eq!(stored["percent"], 4);
    assert_eq!(stored["tokens"], 12_339);
    assert_eq!(stored["exact"], false);

    let exact = json!({
        "percent": 71,
        "tokens": 140_000,
        "at": 20,
        "exact": true,
    });
    fs::write(home.path().join("waits/master.context"), exact.to_string()).unwrap();
    reply(&master_hook(home.path(), &post));
    let after: Value = serde_json::from_str(
        &fs::read_to_string(home.path().join("waits/master.context")).unwrap(),
    )
    .unwrap();
    assert_eq!(after, exact);
}

# Fix: Claude Code sessions stop waking for news, and keep stale instructions on resume

Report: harness-news report (https://claude.ai/artifact/ACZMGkaVnCAamQeuT1DoaF), items 3.3 and
3.7.

## Report

3.3. Expected: a Claude Code worker or master keeps waking for every news item `saaio wait` hands
it, however it answers. Actual: since Claude Code 2.1.333 an asyncRewake hook stops waking Claude
after 8 wakes in a row; the count resets when Claude calls a tool (CHANGELOG 2.1.333: "wakes now
stop after 8 in a row (`CLAUDE_CODE_STOP_HOOK_BLOCK_CAP` changes it)"). A session that answers
news without a tool call, such as a master saying "noted" for each stopped flow, is cut off.

3.7. Expected: a resumed worker or master runs with the instructions saaio passes at that launch.
Actual: Claude Code records the system prompt, `--append-system-prompt` included, on the
conversation's first request and reuses it on `--resume` until compaction (CLI reference, "System
prompt flags in resumed conversations"). `--system-prompt-snapshot off` (since 2.1.257) turns
that off. Before 2.1.265 any system prompt flag turned recording off by itself.

Environment: Claude Code 2.1.340 (installed; 2.1.336 also installed), macOS.

## Reproduction

All scratch files are in the session scratchpad (`rewake/`, `snap/`), outside the project.

3.3. An interactive `claude --model haiku` in a PTY, a fresh folder, `--settings` with one Stop
hook `{"type":"command","command":"hook.sh","asyncRewake":true,"timeout":600}`; `hook.sh` counts
its runs, sleeps 1 s and exits 2 with "news N: reply with only the word ok, call no tool" on
stderr. First prompt "say hi, call no tool", run for 120 s:

    count=10
    ... Stop hook feedback / ok (8 times) ...
    ⚠ background hooks hit their wake limit · their output waits for your next message · see /hooks

The session then sat idle. Same run with `CLAUDE_CODE_STOP_HOOK_BLOCK_CAP=1000000` in the
environment, 100 s: `count=28`, no wake-limit notice. Deterministic. The binary's own text: "A
background hook woke Claude N consecutive times, holding its output for the next turn ... Set
CLAUDE_CODE_STOP_HOOK_BLOCK_CAP to raise this limit." Whether wakes 15 s apart count the same was
not settled (the run stalled on a slow first API turn); the cap covers both.

3.7. `claude -p --model haiku --session-id $id --append-system-prompt "The codeword is ALPHA."
"Reply ok."`, then `claude -p --resume $id --append-system-prompt "The codeword is BETA." <flags>
"What is the codeword? Answer with the one word only."`:

| flags on the resume | answer |
| --- | --- |
| none | `ALPHA` |
| `--system-prompt-snapshot off` | `BETA` |
| `--settings '{"systemPromptSnapshot":false}'` | `ALPHA` (no such setting) |

Deterministic. Prompt caching survives `off`: the first resumed turn read 15304 and created 17503
cache tokens (the new prompt), the next read 32488 and created 594.

An unknown flag is fatal: `claude --bogus-flag-xyz -p "Reply ok."` prints `error: unknown option
'--bogus-flag-xyz'` and exits 1. A Claude Code older than 2.1.257 given `--system-prompt-snapshot`
would fail at once, and the server would then start the flow fresh instead of resuming it.

## Root cause

3.3. `src/launch/pane.rs:171` `worker_env` and the master's env in `src/server/master.rs:135` set
no `CLAUDE_CODE_STOP_HOOK_BLOCK_CAP`, so the waiter `claude_code::waiter`
(`src/adapter/claude_code.rs:101`) armed on every Stop runs under Claude Code's default cap of 8.
`saaio wait` exits 2 once per news item, so 8 news items answered without a tool call exhaust it.
Not a saaio regression: Claude Code 2.1.333 added the cap after asyncRewake was wired in.

3.7. `Adapter::wiring` (`src/adapter.rs:105`) and `Adapter::wire_master` (`src/adapter.rs:195`)
pass `--append-system-prompt` on fresh and resumed launches alike, and nothing turns Claude Code's
recording off on resume, so a resumed session keeps the text of its first launch. What that text
carries that can change:

- a worker's base (`adapter::worker_prompt`): `BaseMerged` sets `space.base` to `onto`
  (`src/fold.rs:418`), and the worker gets a `BaseMerged` note, but a resumed worker's system
  prompt still says "open your merge request against <old base>", contradicting the note;
- `WORKER_PROMPT` itself, which a saaio upgrade can change;
- the master's instructions, `master.md`: the person edits it, and `DefaultFile` replaces an
  untouched one with a new release's text. A resumed master never sees either.

Proven by the codeword runs above.

## Fix

3.3. Every Claude Code session with a waiter (workers and the master, not plain sessions) runs
with `CLAUDE_CODE_STOP_HOOK_BLOCK_CAP` set to `claude_code::WAKE_CAP`. It stays finite: `saaio
wait` exits 2 on a usage error too (`src/main.rs:27`, `Failure::usage`), so a binary that no longer
knows `wait --master` (a downgrade, `docs/HANDOVER.md` on mismatched binaries) would otherwise wake
the session forever. Older Claude Code ignores the variable.

- `src/adapter/claude_code.rs`: `pub const WAKE_CAP: u32 = 100` and
  `pub const WAKE_CAP_ENV: &str = "CLAUDE_CODE_STOP_HOOK_BLOCK_CAP"`.
- `src/adapter.rs`: `pub fn waiter_env(self) -> Vec<(String, String)>`: Claude Code
  `[(WAKE_CAP_ENV, WAKE_CAP)]`, Codex empty (it wakes through typing, no asyncRewake).
- `src/launch/pane.rs` `worker_spec`: a non-plain worker's env gets `adapter.waiter_env()`.
- `src/server/master.rs` `MasterRecord::spec`: the master's env gets `adapter.waiter_env()`.

3.7. A resumed Claude Code session gets `--system-prompt-snapshot off` when its Claude Code knows
the flag, so the instructions of this launch apply from its first request. Fresh launches keep
the default: their record is this launch's text anyway. No note is needed: the flag covers the
base, upgrades and master.md at once, and a base change already arrives as a `BaseMerged` note.

- `src/adapter/claude_code.rs`: `const SNAPSHOT_SINCE: Version` (2.1.257) and
  `pub fn resume_args(version: Option<&Version>) -> Vec<String>`:
  `["--system-prompt-snapshot", "off"]` for a known version at or past it, else empty.
- `src/adapter.rs`: `pub fn resume_wiring(self, version: Option<&Version>) -> Vec<String>`:
  Claude Code `claude_code::resume_args(version)`, Codex empty.
- `src/launch/pane.rs`: `worker_spec(flow, agent, env, trusted, conversation, version:
  Option<&Version>)`; when `resumes` and the flow is not plain, `resume_wiring(version)` follows
  `wiring` in the spliced arguments.
- `src/server/master.rs`: `MasterRecord::spec(start, agent, env, instructions, harness:
  Harness<'_>)`, `pub struct Harness<'a> { session, conversation, version: Option<&'a Version> }`
  (the session, conversation and version in one, since eight arguments fail
  `clippy::too_many_arguments`), and `Adapter::wire_master(argv, flow_exe, instructions, fresh,
  version: Option<&Version>)`, adding `resume_wiring(version)` when not `fresh`.
- `src/server/reconcile.rs`: `reconcile(flows, open, known, config, env, facts: &Facts)`,
  `pub struct Facts<'a> { trusted, conversation, version: &'a dyn Fn(&Agent) -> Option<Version> }`
  (the server's three closures in one, for the same lint); `version` is asked only for a flow
  with a window, one that may resume.
- `src/server/panes.rs`: `fn agent_version(&self, agent: &Agent) -> Option<Version>`, asked only
  when the pane may resume and its adapter is Claude Code. `Server::versions:
  RefCell<HashMap<String, Option<Version>>>` (a `RefCell`, since reconcile's closures borrow the
  server shared) starts from the server's start probe (`System`, which already asks `claude
  --version`); a program not in it is probed (`system::version(program, now + 1 s)`) only when its
  file is named `claude`, and kept for the server's life. A wrapper of another name is never run
  with `--version` (the test suite's stand-in scripts showed what running any agent program does:
  files written in the server's folder) and resumes without the flag, as today. A probe that fails
  or does not parse is `None`, logged once to server.log, and the resume goes on without the flag.
- `src/system.rs`: `pub(crate) fn semver(probe: &Probe) -> Option<Version>`.

## Also affected

- Codex resumes get `-c developer_instructions` again; whether Codex reuses the old text on
  resume was not checked (Codex budget) and is left alone.
- No data is damaged. Sessions running now keep their recorded prompt until their next resume.

## Assumptions

- The version is probed in the server and a version it read is kept per program for its life
  (`server/versions.rs`); one it could not read is asked again on the next resume. A Claude Code
  upgraded under a running server keeps its earlier answer, which errs only toward leaving the flag out;
  `saaio --stop` and a new UI pick up the new version.
- The gate is 2.1.257, where the flag first exists; between 2.1.257 and 2.1.265 the flag is
  harmless, since recording was off with `--append-system-prompt` anyway.
- Plain sessions get neither change: they have no waiter and no saaio instructions.
- docs: `docs/agents.md` names both, `docs/HANDOVER.md` records the verified facts, CHANGELOG gets
  one Fixed line per issue.

## Decisions

1. What cap? - decided (approved 2026-12-09): 100. It is far past any real run of news answered without a tool call
   or a typed prompt, and a broken `saaio wait` looping on exit 2 stops after 100 wakes instead of
   never. When it is reached, Claude Code keeps the news for the next prompt; nothing is lost.

## Tasks

- [x] Add `waiter_env` tests in `src/adapter.rs` and a worker and master env test in
  `src/launch/pane.rs` and `src/server/master.rs` (fail today: no `CLAUDE_CODE_STOP_HOOK_BLOCK_CAP`
  in the spec's env), then add `WAKE_CAP`, `Adapter::waiter_env` and wire it into `worker_spec` and
  `MasterRecord::spec`
- [x] Add `resume_args` tests (2.1.257 and later: the flag; 2.1.256 and `None`: nothing) and a
  resumed worker and resumed master argv test (fail today: no `--system-prompt-snapshot` in the
  argv), then add `resume_args`, `Adapter::resume_wiring`, the `version` parameters and
  `Server::agent_version` with its cache and `system::semver`
- [x] Docs: `docs/agents.md`, `docs/HANDOVER.md` (the cap, the snapshot, the unknown-flag exit),
  CHANGELOG Fixed lines
- [x] End-to-end: in a scratch store (`SAAIO_HOME=$(mktemp -d)`, `XDG_STATE_HOME` inside), start a
  Claude Code flow, let it take a turn, `saaio --stop`, open the UI again so it resumes; `ps -E`
  (or `ps eww`) on the resumed `claude` shows `--system-prompt-snapshot off` in its argv and
  `CLAUDE_CODE_STOP_HOOK_BLOCK_CAP=100` in its env; the rewake reproduction with
  `CLAUDE_CODE_STOP_HOOK_BLOCK_CAP=100` wakes past 8 with no wake-limit notice; end with
  `SAAIO_HOME=<store> saaio --stop`
- [x] Review item 2, decided 2026-12-10: a version that could not be read is not kept, so the next
  resume asks again (`Versions`, its tests in `server/versions.rs`)

## Review

Isolated review of `main...HEAD` at 9a85dae against this plan.

- **Fixed** - The plan promises a Claude Code program not named `claude` is never run with
  `--version`; no test checked it. Added `a_claude_code_wrapper_of_another_name_resumes_unasked`
  (and the versioned test now also asserts `claude` was asked) - 9670367. Test-only; no
  production code changed.
- **Open**
  - Left as is (decided 2026-12-10): The pane env always sets `CLAUDE_CODE_STOP_HOOK_BLOCK_CAP=100` (`host.rs` applies the spec's
    env over the inherited one), so a person who exported their own value in the shell that
    starts saaio loses it. Claude Code's `settings.json` `env` should still win. Recommendation:
    leave it; 100 is a sane ceiling and the docs name it.
  - Fixed after the review (decided 2026-12-10: not kept, the next resume asks again): A start probe of `claude` that fails (1 s, at server start) is cached as `None` for the
    server's life, so resumes go without the flag until the next server; it shows only in the
    server's start line, not in the "could not read" line. `claude --version` takes ~10 ms here.
    Recommendation: leave it.
  - Left as is (decided 2026-12-10): The first lazy probe of an absolute `.../claude` blocks the server thread up to 1 s, once per
    program. Recommendation: leave it.
- **Where to look**
  1. `src/server/panes.rs` `agent_version`: the cache seeded from `System`, the `claude` name
     gate, and its three callers (`open_master_as`, reconcile's `Facts`, `open_resumed`).
  2. `src/launch/pane.rs` `worker_spec` and `src/adapter.rs` `wire_master`: the flag only on a
     real resume of a non-plain session, the cap env only with a waiter.
  3. `src/adapter/claude_code.rs` `resume_args` / `SNAPSHOT_SINCE`: an unknown flag ends Claude
     Code, so the gate must hold.
  Routine, skim: the `Harness`/`Facts` parameter structs, test call-site churn, docs and
  CHANGELOG.
- **Checks** - tests, clippy and fmt passed at 9a85dae; after 9670367 the server tests, clippy
  and fmt pass. `/security-review` ran on `main...HEAD`: no findings.

# Fix: a turn that ends beside running background subagents shows done or idle

Review page: https://claude.ai/artifact/7W2xhmYXAZ27i5XSsNXdFN

Report: "A Claude Code worker whose turn ends while background subagents still run is shown as done
(research, no merge) or idle, instead of delegated."

## Report

Expected: while a worker's background subagents run, the flow is `delegated`, naming them; it turns
idle or done only when a turn ends with none left running, and the master is not woken for the
early stop.
Actual: research flow harness-news (store `projects/saaio`, flow 28836697) turned `done` 48 s after
it started, its answer "Both research agents are still running. I'll write the report when they
finish."; the master was woken.
Steps and environment: a Claude Code worker starts two research subagents with the Agent tool and
ends its turn while they run. Claude Code 2.1.339, saaio main at 441e85d.

## Reproduction

The live log of harness-news:

    delegated  Research Claude Code changelog
    delegated  Research Codex CLI changelog
    working
    working
    answer     Both research agents are still running. I'll write the report when they finish.
    idle       I'll write the report when they finish.

Claude Code 2.1.339 in a PTY (scratch folder, a hook logging every payload, the OSC 7501 query
answered as saaio does), prompt: start two background subagents, "sleeper A" (`sleep 20`) and
"sleeper B" (`sleep 40`), end the turn, reply "all done" when both finished. Main-agent hooks:

    PreToolUse Agent x2          (no run_in_background in tool_input)
    PostToolUse Agent x2         tool_response {"isAsync": true, "status": "async_launched", ...}
    Stop  background_tasks [sleeper A: subagent running, sleeper B: subagent running]
          "Both sleeper agents are running in the background, ..."
    UserPromptSubmit  "<task-notification>..." / "<agent-message from=...>" (the hand-back)
    Stop  [sleeper A: subagent running, "Sleep for 40 seconds": shell running]
    UserPromptSubmit
    Stop  ["Sleep for 40 seconds": shell running]        (sleeper B waits on its own shell)
    UserPromptSubmit
    Stop  []  "all done"

Its OSC 7501 reports stay `state=working` from the first Stop until every background task ended,
then `state=done`; each task gets its own `id=...:title=...` report and a `state=clear` at its end.
No `idle` report comes while background work runs.

Replaying those recorded payloads through `saaio hook claude-code` in a scratch store (a temporary
test, removed), the flow's state after each event:

    research  PreToolUse Agent   delegated "sleeper A", then "sleeper B"
    research  PostToolUse Agent  working
    research  Stop               done   (busy mark removed)
    feature   Stop               idle   (busy mark removed)

Fails every run.

## Root cause

`src/adapter/claude_code.rs:193` `translate`, arm "Stop", ignores `background_tasks`: a Stop whose
list holds running subagents records the answer and `turn_end(answer)` (Idle), which
`src/fold.rs:319` folds into `done` for a flow that merges nothing and `idle` otherwise; `turn`
(`:244`) returns `Turn::Ended`, so `saaio hook` marks the session idle, and `wake::needs_master`
wakes the master for Done/Idle. The replay above proves it: the Stop's payload lists both subagents
running and the flow ends up done.

It came in with a9c1c8d "a stop ends the turn whatever runs in the background" (2026-10-20,
`plan-background-task-stop.md`), which dropped reading `background_tasks` because long-lived tasks
(a dev server, an Artifact watch) never finish. At the time the Agent tool ran in the foreground
unless told otherwise, so `PreToolUse Agent` -> `delegated` covered the common case. Claude Code
now runs every subagent in the background (no `run_in_background` in the input, the call returns
`async_launched` at once), so `delegated` is overwritten by the PostToolUse's `working` within a
second and the Stop ends the turn.

## Fix

Read `background_tasks` again, but only its subagents: a subagent finishes, a shell or monitor may
not. A Stop with a running or pending `type: "subagent"` task keeps the turn open:

`src/adapter/claude_code.rs`

```rust
/// How a Stop's background_tasks name a subagent: it finishes, unlike a shell or a monitor.
const SUBAGENT_TASK: &str = "subagent";

/// The flow events one Claude Code hook payload means. ...
pub fn translate(payload: &Value, workflow: &Workflow) -> Vec<EventKind>;
//   "Stop": [Answer { text }] when the message has text, then
//     turn_end(answer) when it is Waiting (a question waits for the person whatever runs),
//     else Delegated { description: cut(names) } when running_subagents gives some,
//     else turn_end(answer) (Idle).

/// A prompt or a compaction begins a turn, a Stop ends it unless background subagents still run
/// and it asks nothing (Claude Code resumes it with a hand-back prompt when one finishes), ...
pub fn turn(payload: &Value) -> Option<Turn>;
//   "Stop" if delegated_stop(payload) => None, else Some(Turn::Ended).

/// The descriptions of the Stop's running or pending subagents, joined with ", "; None when none
/// runs. Shells and monitors are left out: a dev server or an Artifact watch never finishes.
fn running_subagents(tasks: &Value) -> Option<String>;
```

`translate` and `turn` must agree on when a Stop is delegated, so both go through one predicate
(e.g. `fn delegated_stop(payload: &Value) -> Option<String>`: the names when subagents run and
`turn_end` of the message is not Waiting).

Why there: the adapter is where a hook payload becomes flow events; fold, wake and the server
already treat `Delegated` right (not news for the master, `◐ delegated <names>` in the sidebar, the
session left busy). Each hand-back turn starts with `UserPromptSubmit` (`working`) and ends with a
Stop that reads the list again, so the last Stop, with no subagent left, records idle or done and
wakes the master.

Safe with the server's interrupt rule (`server/program_status.rs` `interrupted`, idle right after
working while the session is busy): Claude Code reports `working` while background tasks run and
`done`, not `idle`, at the end, as recorded above.

The master gets the same: `fold::master_state([Answer, Delegated])` is Delegated, and `turn` None
keeps it busy.

## Also affected

- Codex: its Stop carries no list of running agents (fixture `codex/stop.json`); `spawn_agent`
  returns at once and `wait_agent` waits. Whether a Codex turn can end beside running agents and
  resume on its own is not verified (Codex budget). Not changed here (open question 3).
- `PreToolUse Agent` still records `delegated` for a call without `run_in_background`, which is
  now a background one; its PostToolUse's `working` follows within a second. Harmless, left.
- A subagent that waits on its own background shell is listed as the shell, not as a subagent
  (third Stop above): that Stop records idle or done and wakes the master; the hand-back turn after
  it records `working` again. Left, as the payload does not say who started a shell.
- Data: flows already logged `done`/`idle` early recover on their own with the next turn's events;
  no repair.
- Docs that say background work is ignored: `docs/flows.md` (rows "the Agent tool, not in the
  background" and "the end of a turn", the paragraph after the table), `docs/HANDOVER.md` (the
  `background_tasks` fact, the "resumes on its own" fact, "Subagents in the sidebar"), ROADMAP
  "Every subagent in the sidebar" (its Today column).

## Assumptions

- The delegate names every running subagent, joined with ", " and cut like any description
  (`sleeper A, sleeper B`); no count glyph (that stays the ROADMAP item).
- The early Stop still records its answer, so the board shows the latest word; the final Stop
  replaces it.
- Pending subagents count as running, as the earlier `running_background_task` did.
- New fixture `stop_subagents.json`: the recorded two-subagent Stop above, paths made generic;
  `stop_background.json` (one subagent) and `stop_artifact_watch.json` stay. A shell-only Stop is
  built in the test from `stop_background.json`.
- The existing CLI test `a_claude_code_master_turn_ends_beside_a_background_task` (a subagent
  running) becomes "stays delegated"; `a_claude_code_turn_that_asks_beside_a_background_task_...`
  (a shell) stays as it is.
- CHANGELOG: one line under Unreleased, Fixed.

## Decisions

Approved 2026-12-08, with the recommended answer to each open question:

1. Shells and monitors (dev servers, Artifact watches) keep ending the turn, as decided on
   2026-10-20: only subagents finish reliably.
2. A turn that asks a question while subagents run records waiting (the person is asked, the master
   woken), not delegated.
3. Codex is left as is; HANDOVER notes that its Stop names no running agents. A small Codex probe
   comes later.
4. The master gets the same: `master.turn` is delegated while its background subagents run.

## Tasks

- [x] Add unit tests in `src/adapter/claude_code/tests.rs` replacing
  `a_turn_ends_whatever_runs_in_the_background`: `stop_subagents` -> `[Answer, Delegated {
  "sleeper A, sleeper B" }]` (fails today with `left: [Answer, Idle { .. }]`), a shell-only and the
  artifact-watch Stop -> `[Answer, Idle]`, a subagent Stop that asks -> `[Answer, Waiting]`; the turn
  test expects `None` for `stop_subagents` and `Some(Turn::Ended)` for the asking one; record
  `stop_subagents.json`; then fix `translate` and `turn` through `running_subagents` (the master
  CLI test moved here from the next task, since the fix breaks its old expectation)
- [x] `tests/cli/hooks.rs`: a worker Stop beside two running subagents leaves the flow `delegated`
  naming them and the session busy, and its later Stop with `[]` leaves it done (research kind) with
  the busy mark gone
- [x] Docs: `docs/flows.md` rows and paragraph, `docs/HANDOVER.md` facts (Stop's subagents read,
  the hand-back `UserPromptSubmit`, OSC 7501 working until background work ends, Codex's Stop
  names no agents), ROADMAP "Every subagent in the sidebar" Today column, CHANGELOG Fixed line
- [x] End-to-end: in a scratch store (`SAAIO_HOME=$(mktemp -d)`, UI in a PTY), start a research
  flow whose Claude Code worker starts two background subagents (`sleep 20`, `sleep 40`) and ends
  its turn; `saaio status --json` shows `"state": "delegated"` with both descriptions in
  `delegate` until both finish, then `"state": "done"` with the final answer; end with
  `SAAIO_HOME=<store> saaio --stop`

## End-to-end result

Scratch store, UI in a PTY, Claude Code 2.1.339 (Haiku) as a research worker, `saaio status --json`
polled each second after ce63657:

    + 1.1s  working
    +40.4s  delegated  sleeper A, sleeper B   "Both sleeper subagents are started in the background ..."
    +48.8s  working                           (hand-back: sleeper B's agent stopped beside its shell)
    +49.8s  delegated  sleeper A
    +62.2s  working                           (hand-back: sleeper A done)
    +63.2s  done                              "Sleeper A reported done. Sleeper B has not reported yet ..."
    +87.0s  done       "all done"

Before the fix the flow read `done` at the first Stop. The `done` at +63.2s is the known edge (Also
affected): sleeper B waited on its own `sleep 40` shell, so that Stop listed only a shell. The
hand-back after it ended the flow `done` with the final answer. `saaio --stop` ended the server.

## Review

Isolated review of `main...HEAD` (2026-12-08), against this plan.

**Fixed**

- A worker whose pane exited while its flow was `delegated` stayed `delegated` for good (no
  blocker, no wake for the master, services never paused): `server/startup.rs`
  `exited_while_working` checked `Working` only. Rare before, when `delegated` lasted a second; now
  a turn rests there while subagents run. Shown by a unit test that failed; fixed in a08238f, with
  `docs/flows.md` and `CLAUDE.md`. Also reflowed an over-long line in `docs/HANDOVER.md`.
- A flow blocked or waiting after `delegated` kept the subagents' names in `delegate`, which
  `saaio status` and `--json` printed beside the blocker (reachable through the fix above): `fold`
  `stop_for` did not clear it. Shown by a fold test that failed; fixed in cfa38c0.

**Open**

- `saaio send --typed` to a worker whose turn is delegated now waits until no subagent runs (the
  busy mark stays `turn`), where before the early Stop let it type at once. Recommendation: keep;
  typing beside running subagents was the old misread, and plain `saaio send` messages still wake
  the worker through `saaio wait`.
- An Esc at the prompt while background subagents run: the plan's argument rests on Claude Code
  reporting `working`, never `idle`, until they end; an Esc in that window is not recorded.
  Settled by `plan-cc-interrupt-stopfailure.md` (2026-12-09): an Esc mid-turn runs Claude Code's
  Interrupt hook (2.1.335), recorded `idle interrupted`; an Esc after a delegated Stop runs no hook
  and stops nothing, so the flow rightly stays `delegated`.
- The known edge stays: a subagent waiting on its own shell is listed as a shell, so that Stop
  records `idle`/`done` and wakes the master early (the end-to-end run shows it at +63.2s).
  Recommendation: leave as planned; the ROADMAP subagent-hooks item is the real fix.

**Decided** (2026-12-08): all three open items stay as recommended; nothing more to build.

**Where to look**

1. `src/adapter/claude_code.rs` `delegated_stop` and `running_subagents`, then `translate`'s Stop
   arm and `turn`: the one predicate both use, and that a question still wins.
2. `src/server/startup.rs` `exited_while_working`: the fix above.
3. `tests/cli/hooks.rs` `a_claude_code_turn_beside_running_subagents_stays_delegated_until_none_runs`:
   the busy mark across the early and the last Stop.

Routine, can be skimmed: the fixture, the unit test renames, CHANGELOG, ROADMAP, the docs rows.

**Checks**

`cargo test --all-features`, `cargo clippy --all-targets --all-features -- -D warnings` and
`cargo fmt --check` pass at cfa38c0. `/security-review` ran on `main...HEAD`: no findings. A
separate agent reviewed a08238f and found the stale delegate; cfa38c0, its fix, was not reviewed
again (one round).

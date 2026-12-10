# Claude Code's Interrupt and StopFailure hooks

Implementation page: https://claude.ai/artifact/HiaqRbQe3jMLACq3rjH8xG
Approaches page: https://claude.ai/artifact/HMssvdzBZkwbu9GJ1mzVxh

## Decision

Approach B: Claude Code's `Interrupt` (2.1.335+) and `StopFailure` (2.1.78+) hooks become the
only record of an Esc and a failed turn in a Claude Code session. The server's OSC 7501 Esc rule
is deleted (Codex already hooks its interrupts, so it has no user left); its failed-turn rule stays
for Codex only. Claude Code 2.1.295 to 2.1.334 stop recording an Esc (the flow corrects at its next
prompt) and log one warning that `Interrupt` is an unknown hook event (they ignore the entry and
load the other hooks; read from the 2.1.334 bundle). StopFailure also arms the `saaio wait`
waiter, as Stop does; Interrupt does not (see Built).

## Recorded facts (Claude Code 2.1.339, 2026-12-08)

- Esc mid-answer: `Interrupt` with `source: "user"`, `reason: "stop"`, `via: "terminal"`; no Stop.
- Esc on a permission dialog or an AskUserQuestion dialog: `Interrupt` with
  `reason: "permission_denied"`.
- Esc mid-turn with a background agent running: `Interrupt` (no `background_tasks` field); the
  agent's hand-back later runs as `UserPromptSubmit`, then `Stop`.
- Esc after a delegated Stop ("Waiting for 1 background agent"): no hook; the Esc stops nothing,
  the agent finishes and hands back. The flow rightly stays delegated.
- API errors: `StopFailure` with `error` (`rate_limit` for a 429, `server_error` for a 529,
  `model_not_found`) and the rendered error as `last_assistant_message`; `error_details` may be
  null; no Stop follows.
- Common fields of both: `session_id`, `transcript_path`, `cwd`, `prompt_id`, `effort`,
  `hook_event_name`; Interrupt also `scratchpad_dir`, `permission_mode`.

## Units

### `src/adapter.rs` (modified)

```rust
/// The note an interrupted turn's Idle carries, in every harness.
pub const INTERRUPTED: &str = "interrupted";

impl Adapter {
    /// True when the harness runs a hook on a turn that failed (Claude Code's StopFailure);
    /// false when only its status report says so (Codex).
    pub fn hooks_failed_turn(self) -> bool;
}
```

- Removed: `hooks_interrupt`.
- `turn_error` unchanged; its doc says the server asks it only for a harness that does not hook
  failed turns.

### `src/adapter/claude_code.rs` (modified)

```rust
const EVENTS: [&str; 10] = [
    "UserPromptSubmit", "PreToolUse", "PostToolUse", "PermissionRequest",
    "Stop", "StopFailure", "Interrupt", "SessionEnd", "PreCompact", "PostCompact",
];

/// The events that arm a session's waiter: its start (the master starts without a prompt) and
/// the end of a turn, a Stop or a failure. Never Interrupt (see Built).
const WAIT_EVENTS: [&str; 3] = ["SessionStart", "Stop", "StopFailure"];

// translate, main agent only (agent_id payloads still mean nothing):
"Interrupt" => vec![EventKind::Idle { note: INTERRUPTED.to_string() }],
"StopFailure" => vec![EventKind::Blocked { reason: failure(payload) }],

// turn:
"Interrupt" => Some(Turn::Idle),
"StopFailure" => Some(Turn::Ended),

/// What a StopFailure failed on: "turn failed: rate_limit: API Error: Rate limit reached",
/// "turn failed: rate_limit" without a message, "unknown" without an error, cut to
/// REPORT_TEXT_LIMIT.
fn failure(payload: &Value) -> String;
```

- `turn`'s doc drops "Claude Code runs no hook on an Esc".
- Built: `fn stop(payload: &Value) -> Vec<EventKind>`, the Stop arm moved out of `translate`, which
  the two new arms took past clippy's 100 lines.
- Both new events get HOOK_TIMEOUT_SECS and no matcher.

### `src/adapter/codex.rs` (modified)

- Its `"Interrupt"` arm uses `INTERRUPTED` instead of the literal.

### `src/server/program_status.rs` (modified)

```rust
impl Server {
    /// Keeps the pane's last report and acts on the change from the one before: a failed turn
    /// in a harness that does not hook it, a dialog before a worker's first turn.
    pub(super) fn program_status(&mut self, key: &PaneKey, status: Option<Report>);
}

/// True when `after` ends a turn the hooks say still runs on an error: error right after
/// working or blocked, in a harness that runs no hook on a failed turn (a plain session never).
fn failed_turn(
    before: Option<&Report>,
    after: Option<&Report>,
    adapter: Option<Adapter>,
    busy: Busy,
) -> bool;
```

- Removed: `INTERRUPTED`, `interrupted`, `Server::interrupt`, the idle branch of
  `program_status`, and their unit tests.
- `failed_turn` gates on `adapter.is_some_and(|adapter| !adapter.hooks_failed_turn())`.
  `fail_turn`, `FAILED`, `flow_now`, `blocked_at_start` unchanged.
- Module doc: no longer "a turn an Esc ended".

### Fixtures (new), `src/adapter/fixtures/claude-code/`

Recorded payloads, paths and ids made neutral as in the existing fixtures (`/repo`,
`/home/dev/...`, `7f3c0000-...`):

- `interrupt.json`: Esc mid-answer, `source: user, reason: stop, via: terminal`
- `interrupt_dialog.json`: Esc on a question dialog, `reason: permission_denied`
- `stop_failure_rate_limit.json`: `error: rate_limit`,
  `last_assistant_message: "API Error: Server is temporarily limiting requests (not your usage limit) · <message>"`
- `stop_failure_server_error.json`: `error: server_error`, the 529 message

## Data

No new types.

| Hook | Flow event | Turn | Shows as |
|---|---|---|---|
| Interrupt | `Idle { note: "interrupted" }` | Idle | idle interrupted |
| StopFailure | `Blocked { reason: "turn failed: <error>: <message>" }` | Ended | blocked turn failed: ... |

The master keeps `master.turn` from the same kinds through `fold::master_state`: Idle after an Esc,
Blocked after a failure.

## Call chains

1. Esc in a worker (alone or beside a running background agent)
   1. Claude Code -> `saaio hook claude-code` (stdin: Interrupt payload)
   2. hook -> `Adapter::translate(payload, workflow, Approver::User)`: `[Idle { note: "interrupted" }]`
   3. hook -> `report(store, id, kinds, log, now)` -> `fold::changes` -> `Store::append`
   4. hook -> `Adapter::turn(payload)`: `Some(Turn::Idle)` -> `mark_busy(store, waiter, log, Busy::Idle)`
   5. server refolds: idle interrupted; `typing` may type queued lines now.
   - Error: not JSON or an unwritable store -> server.log (`Log::error`), silent, flow unchanged.
   - Beside background agents: their hand-back arrives later as `UserPromptSubmit` (Working),
     then Stop.
   - Esc after a delegated Stop: no hook, flow stays delegated.
2. A worker's turn fails on an API error
   1. Claude Code -> `saaio hook claude-code` (stdin: StopFailure)
   2. hook -> `claude_code::translate` -> `failure(payload)`: `"turn failed: rate_limit: API Error: ..."`
   3. hook -> `report`: appends `Blocked { reason }`
   4. hook -> `Adapter::turn`: `Some(Turn::Ended)`; wakes itself -> `mark_busy(.., Busy::Idle)`
   5. master's `saaio wait --master`: the flow stopped, blocked with its reason.
   6. server: the pane's `error` report -> `failed_turn(.., Some(ClaudeCode), ..)`: false.
   - No `error`: `turn failed: unknown`; no message: the error type alone; over 200 chars: cut.
3. The master's turn fails or is interrupted
   1. Claude Code (master pane) -> `saaio hook claude-code`
   2. hook -> `translate`: `[Blocked]` / `[Idle]` -> `record_master_turn` -> `fold::master_state`
      -> `Store::set_master_turn`
   3. hook -> `turn` -> `mark_busy(Waiter::Master, Busy::Idle)`
   4. server sends the master's turn to the UI.
4. The waiter after a failed turn
   1. Claude Code -> `saaio wait` (asyncRewake, armed on StopFailure)
   2. `wait` takes over from any earlier waiter and sleeps until news -> exit 2 wakes the session.
   - Before: a turn the waiter woke that ended on an error left no waiter until the next Stop.
   - An Esc arms none: the earlier waiter, still running, wakes the session. A turn the waiter
     woke that ends on an Esc still leaves no waiter until the next Stop.

## Test seams

- `claude_code` (unit, fixtures): Interrupt (both reasons) -> Idle interrupted, Turn::Idle;
  StopFailure -> Blocked with its reason, Turn::Ended; agent_id payloads -> nothing; `failure`
  without message or error, and cut; settings wire 10 events, waiter on 4 events.
- `Adapter` (unit): `hooks_failed_turn` per harness; Claude Code's turn for Interrupt and
  StopFailure.
- `program_status` (unit): `failed_turn` false for Claude Code, true for Codex as before.
- server (real socket, `src/server/tests/program_status.rs`): the three Esc tests go; the master
  failed-turn test moves to a Codex stand-in; new: a Claude Code error report after working
  blocks nothing.
- `saaio hook` (CLI, `tests/cli/hooks.rs`): recorded Interrupt -> working flow idle interrupted,
  session idle; Interrupt mid-turn beside a running subagent, its hand-back, Stop -> idle,
  working, idle; StopFailure -> blocked with its reason; master StopFailure -> master.turn blocked.

## Assumptions

1. Every Interrupt reads `idle interrupted`, whoever stopped it and however, as Codex's does.
2. Reason `turn failed: <error>: <message>`: the error type first, then Claude Code's text.
3. A StopFailure adds no `answer`: its message is the error, not Claude's reply.
4. A failed turn is blocked even while background agents run; never delegated.
5. The master's failed turn shows blocked (the server made it idle until now).
6. Docs: flows.md's Claude Code table and paragraph, troubleshooting's Esc and "turn failed" rows,
   cli.md's typing note, repository.md if it names the Esc rule, HANDOVER's verified facts,
   CLAUDE.md's `program_status.rs` line and plan list, CHANGELOG under Unreleased, the
   background-agents plan's open note on Esc.

## Built

- `WAIT_EVENTS` leaves Interrupt out. The end-to-end run showed a master message delivered after an
  Esc but the worker never woken, its busy mark stuck at `turn`. Checked on plain Claude Code
  2.1.340: an asyncRewake hook on Interrupt runs and exits 2, and nothing wakes; one on
  SessionStart still wakes the session after an Esc; one on StopFailure wakes it. An Interrupt
  waiter took over from the SessionStart or Stop one, so it broke waking.

## Tasks

- [x] Add the four recorded fixtures under `src/adapter/fixtures/claude-code/`
- [x] Add `adapter::INTERRUPTED` and use it in `codex::translate`
- [x] Claude Code: `Interrupt` in EVENTS, `translate` -> Idle interrupted, `turn` -> Turn::Idle, with fixture tests (both reasons, a subagent's payload)
- [x] Claude Code: `StopFailure` in EVENTS, `failure(payload)`, `translate` -> Blocked, `turn` -> Turn::Ended, with fixture tests (rate limit, server error, no message, no error, long message)
- [x] Claude Code: arm the waiter on StopFailure (`WAIT_EVENTS`; not Interrupt, see Built), settings tests for 10 events and 3 waiter events
- [x] `Adapter::hooks_failed_turn` replaces `hooks_interrupt`; `failed_turn` gates on it; remove `interrupted`, `Server::interrupt` and the idle branch with their unit tests
- [x] Server tests: drop the three Esc tests, move the master failed-turn test to a Codex stand-in, add a Claude Code error report that blocks nothing
- [x] CLI tests in `tests/cli/hooks.rs`: Interrupt idle and session idle; Interrupt beside a running subagent then hand-back and Stop; StopFailure blocked with its reason; master StopFailure blocked
- [x] Docs, CLAUDE.md, HANDOVER, CHANGELOG (Unreleased) and the background-agents plan's Esc note
- [x] End-to-end: scratch store, `saaio start` a Claude Code worker; Esc mid-turn alone and beside a background agent; a failed turn against a local server answering 429; check the board, `saaio status`, and that a master message still wakes the worker after each; `saaio --stop`
- [x] After review: the missing wake after an Esc in a woken turn goes to ROADMAP.md (Planned soon); older Claude Code without an Esc and the negative-only server test stay as they are

## Review

Reviewed 2026-12-09 in a fresh context against `a8f07ac..HEAD`.

### Fixed

- `claude_code::turn`'s doc had a 140-column line, and HANDOVER's Esc note ran past the wrap;
  both wrapped (b0ce8a7, comments and docs only).

### Open

Decided 2026-12-10: the first goes to ROADMAP.md (Planned soon), the other two stay.


- A turn the waiter woke that ends on an Esc leaves no waiter until the next Stop, so a master
  message sent after that Esc does not wake the worker (Call chains 4, as built). Recommendation:
  add it to ROADMAP.md (Planned soon) or find an event after an Esc whose waiter Claude Code
  honours; not a blocker, since the person at the pane just pressed Esc.
- Claude Code 2.1.295 to 2.1.334 no longer record an Esc (accepted in Decision; documented in
  flows.md and troubleshooting.md). Recommendation: keep.
- `a_failed_claude_code_turn_is_left_to_its_stop_failure_hook` asserts nothing happened after a
  fixed sleep; it would also pass if the server never read the report. Recommendation: keep; the
  Codex test beside it, with the same stand-in, proves the report is read.

### Where to look

1. `src/adapter/claude_code.rs` `translate` and `turn`: the two new arms and `failure`, then
   `WAIT_EVENTS` and its comment on why Interrupt arms no waiter.
2. `src/server/program_status.rs` `failed_turn`: the gate on `hooks_failed_turn`, and that
   removing the Esc rule leaves Codex untouched (it has its own Interrupt hook).
3. `tests/cli/hooks.rs`: the four new end-to-end hook tests, the Esc beside a subagent one first.

Routine, skim: fixtures, `adapter.rs` rename, `codex.rs` constant, docs, CHANGELOG, `system.rs`
test deadline.

### Checks

fmt, clippy and tests passed at 9f9bc21; after b0ce8a7 (comments only) fmt and clippy pass. The
security review ran on `a8f07ac..HEAD` and found nothing; it reviewed by hand rather than through
the command's own steps.

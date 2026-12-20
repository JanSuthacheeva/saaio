# Plan: sidebar-details - context line, running call and phase time per worker row

- Implementation page: https://claude.ai/artifact/8SLLtwpu1FK5aUP3gAaRcM
- Approaches page: https://claude.ai/artifact/3N1Qwiuktpw6fj3WfK6LDa

## Decision

- Approach B. `saaio hook` records the running tool call (all harnesses) and the context use
  (Codex from its rollout, agy from its transcript) in two files beside the flow's log. A hidden
  `saaio statusline` records Claude Code's context from the status line input, then runs the
  user's own status line and prints its output (approved 2026-12-16: saaio wraps it).
- The server folds both files into `FlowView` (`call`, `context`), so the sidebar, the rail and
  `saaio status` show them. Nothing is added to the flow log.
- Layout 3: a running worker's block is name/agent/age; the context line with its percent; step
  dots, phase and time worked in the phase; the running call or today's note. No task count in
  the row. The rail shows one tile per worker in its level's color.
- agy's 100% is the constant 256000 tokens (agy 1.6.0's checkpointer `max_token_limit`, found in
  its binary; approved 2026-12-18). Codex's 100% is `model_context_window` (approved).

```
 1 ⠋ sidebar-details        claude 2m
     ━━━━━━━━━━━━───────────────── 41%
     ●───●───●───○ implement 12m
     running cargo test
```

## Verified facts

- Claude Code 2.1.348: hook payloads carry no tokens. A `statusLine` in `--settings` replaces the
  user's. Its stdin JSON has `context_window.used_percentage` (of the auto-compact window; may be
  null early), `context_window.total_input_tokens`, `context_window_size`, `session_id`.
- Codex 0.172: the rollout has `{"type":"event_msg","payload":{"type":"token_count","info":
  {"last_token_usage":{"total_tokens":N,..},"model_context_window":258400}}}` after each response.
  Hook payloads name it as `transcript_path` and a call as `tool_use_id`.
- agy 1.6.0: transcript `PLANNER_RESPONSE` lines carry `input_tokens`, `cache_read_tokens`,
  `output_tokens`; context tokens = `input_tokens + cache_read_tokens`. No window size anywhere.
  Payloads name a call as `toolCall.id`, `toolCall.name`, `toolCall.args`.

## Units

### `src/live.rs` (new, pure)

```rust
pub struct Call { pub id: String, pub text: String, pub at: u64 }
pub struct Context { pub percent: u8, pub tokens: u64, pub at: u64 }
pub struct Live { pub call: Option<Call>, pub context: Option<Context> }

impl Context {
    /// `tokens` of `window` as a whole percent, at most 100; None for a window of 0.
    pub fn of(tokens: u64, window: u64, at: u64) -> Option<Context>;
}
```

### `src/adapter/calls.rs` (modified)

```rust
pub enum Tool<'a> { Shell, Edit, Read, Search, Fetch, Agent, Other(&'a str) }

/// "running cargo test", "editing src/a.rs", "reading ..", "searching ..", "fetching ..",
/// "agent: ..", else tool_call's Name(target); the first line of `target`, a path inside `cwd`
/// relative to it.
pub fn doing(tool: Tool, target: &str, cwd: &str) -> String;
```

### `src/adapter.rs` (modified)

```rust
pub enum CallEdge { Began { id: String, text: String }, Ended { id: String } }

impl Adapter {
    /// The main agent's tool call this payload begins or ends; None for any other payload and
    /// for a subagent's.
    pub fn call(self, payload: &Value) -> Option<CallEdge>;
    /// The session's context use as its transcript stands at this payload; None for Claude Code
    /// and when nothing is recorded yet.
    pub fn context(self, payload: &Value, last_line: &LineReader, now: u64) -> Option<Context>;
}
```

`wiring`, `plain_wiring` keep their signatures. `wire_master` does not change.

### `src/adapter/claude_code/live.rs`, `codex/live.rs`, `agy/live.rs` (new, pure)

```rust
// `pub mod live` with `pub fn`: adapter.rs, the grandparent, calls them
pub fn call(payload: &Value) -> Option<CallEdge>;                  // each
pub fn context(payload: &Value, last_line: &LineReader, now: u64) -> Option<Context>; // codex, agy
const CHECKPOINT_AT: u64 = 256_000;                                        // agy
```

Tools: Claude Code `Bash` Shell, `Edit|Write|NotebookEdit` Edit, `Read`, `Grep|Glob` Search,
`WebFetch|WebSearch` Fetch, `Agent|Task` Agent; Codex `Bash`, `apply_patch` Edit, `*spawn_agent`
Agent; agy `run_command`, `write_file|edit_file`, `read_file`, `invoke_subagent`. Began at
PreToolUse, Ended at PostToolUse; for Claude Code also at PostToolUseFailure, which a failed call
runs in place of PostToolUse (2.1.352) and which joins its `EVENTS`, so the master's settings
carry it too. Id: `tool_use_id` (agy `toolCall.id`); no id, no call.

### `src/adapter/claude_code/status_line.rs` (new, pure)

```rust
/// The statusLine entry of --settings: `'<flow_exe>' statusline` (shell-quoted), type command.
pub(super) fn entry(flow_exe: &Path) -> Value;
/// used_percentage and total_input_tokens of a status line input; None without a percentage.
pub fn context(input: &Value, now: u64) -> Option<Context>;
/// The command of the first of `settings` that sets a statusLine other than `exe statusline`.
pub fn users<'a>(settings: &'a [Value], exe: &Path) -> Option<&'a str>;
/// workspace.project_dir of a status line input, when it is a whole path.
pub fn project_dir(input: &Value) -> Option<&Path>;
```

`claude_code::settings` and `plain_settings` add `entry`; `master_settings` does not.

### `src/store.rs` (modified)

```rust
pub struct FlowLog { pub id: FlowId, pub events: Vec<Event>, pub beat: Option<u64>, pub live: Live }

impl Store {
    pub fn call(&self, id: FlowId) -> Option<Call>;              // flows/<id>.call
    pub fn set_call(&self, id: FlowId, call: &Call) -> Result<()>;
    pub fn forget_call(&self, id: FlowId) -> Result<()>;
    pub fn context(&self, id: FlowId) -> Option<Context>;        // flows/<id>.context
    pub fn set_context(&self, id: FlowId, context: &Context) -> Result<()>;
}
```

`logs` fills `live`; `stamps` counts both files' change times; `remove` deletes them. Written
whole with `private::write_atomic` as JSON; a file that does not parse reads as None.

### `src/fold.rs` (modified)

```rust
/// The call only while the flow works or delegated and waits for no turn; the context until the
/// flow is finished.
fn with_live(view: FlowView, live: &Live) -> FlowView;
```

`views` applies it; `fold` keeps its signature.

### `src/view.rs` (modified)

```rust
pub const VIEW_VERSION: u32 = 5;
// FlowView gains, both null in JSON when None, as its other optional fields (postcard
// cannot skip a field):
pub call: Option<String>,
pub context: Option<ContextUse>,
pub struct ContextUse { pub percent: u8, pub tokens: u64 }
pub enum Level { Low, Mid, High, Critical }   // below 50, below 80, below 90, from 90
impl ContextUse { pub fn level(&self) -> Level; }
```

### `src/cli/commands/hook.rs` (modified)

```rust
fn record_live(store: &Store, adapter: Adapter, id: FlowId, payload: &Value,
               last_line: &LineReader, log: &Log, now: u64);
```

### `src/cli/commands/statusline.rs` (new), `src/cli.rs` `Command::Statusline` (hidden)

```rust
pub struct Args {}
pub fn run(args: &Args, ctx: &Context) -> Document;
fn record(store: &Store, id: FlowId, input: &Value, now: u64) -> Result<()>;
/// Nearest first: <cwd>/.claude/settings.local.json, <cwd>/.claude/settings.json,
/// <claude home>/settings.json; a file that is missing or not JSON is left out.
fn settings(cwd: &Path, claude_home: &Path) -> Vec<Value>;
const LIMIT: Duration = Duration::from_secs(5);
```

Never opens the registry. Records only with a flow id whose `SAAIO_PROOF` proves it.

### `src/workspace/process.rs` (modified)

```rust
/// Runs a shell line in `dir` with `input` on its stdin and `mark` set to 1 in its environment,
/// in a process group of its own; its stdout, or an error. Past `limit` the group is killed.
pub fn output_with_input(line: &str, dir: &Path, mark: &str, input: &[u8], limit: Duration) -> Result<String>;
```

### `src/cli/output/status.rs` (modified)

List: a `context` column (`41%`, empty when unknown). Detail: `doing:` and
`context: 41% (60970 tokens)`.

### `src/ui/theme.rs` (modified)

```rust
// Glyphs gains
pub meter: &'static str,   // ━
pub tile: &'static str,    // ■
impl Theme { pub fn level_style(&self, level: Level) -> Style; }
// Low faint, Mid state.done, High state.waiting, Critical state.blocked
```

### `src/ui/sidebar/meter.rs` (new)

```rust
impl Sidebar<'_> {
    /// Filled cells in the level's style (Low as Mid), the rest a faint rule, then the percent;
    /// None without a context use or for a finished flow.
    pub(super) fn meter(&self, flow: &FlowView) -> Option<Line<'static>>;
    /// The rail's tile in its level's style; None as for the meter.
    pub fn tile(&self, flow: &FlowView) -> Option<Span<'static>>;
}
```

### `src/ui/sidebar/rows.rs`, `labels.rs`, `src/ui/rail.rs` (modified)

- `flow_rows`: the meter as row 2 when there is one; the steps row ends in the time worked in the
  current phase (the current step's `duration_ms`) in place of the task count; a finished flow
  keeps "took ..".
- `note`: after a failed pane, a turn wait, a blocker, a failed setup and a delegate, `flow.call`
  comes before `last_note`; cut to the row and shortened as the peek's paths are.
- `Rail::rows`: the tile in the row's sixth column.

## Data

- `flows/<id>.call`: `{"id":"toolu_01..","text":"running cargo test","at":1797..}`; absent when
  nothing runs.
- `flows/<id>.context`: `{"percent":41,"tokens":60970,"at":1797..}`.
- `--json` per flow: `"call"`, `"context": {"percent","tokens"}`, each null when unknown;
  `version` 5.
- Claude Code `--settings`: `"statusLine": {"type":"command","command":"'<exe>' statusline"}`.

## Call chains

### A tool call begins and ends

1. `hook::run -> hook(..) -> Adapter::translate`, `report`: as today.
2. `hook -> record_live(store, adapter, id, payload, &last_line, log, now)` for `Hooked::Flow`,
   after `report`.
3. `record_live -> Adapter::call(payload): Option<CallEdge>` -> `<harness>::live::call` ->
   `calls::doing(tool, target, cwd): String`.
4. `Began`: `Store::set_call(id, &Call)`. `Ended`: `Store::call(id)`, and
   `Store::forget_call(id)` when its id is the ended one.
5. `record_live -> Adapter::context(payload, last_line, now): Option<Context>` ->
   `codex::live::context` | `agy::live::context` -> `last_line(transcript, matches)` ->
   `Context::of(tokens, window, now)`; Some: `Store::set_context(id, &context)`.
6. `hook`: `Adapter::turn` is `Ended` or `Idle` -> `Store::forget_call(id)`.

Errors: an unreadable transcript is logged by `transcript_line` and is no context. A failed write
is logged to server.log; the hook's reply does not change.

### Claude Code draws its status line

1. `cli::run -> statusline::run(args, ctx): Document`; stdin read up to hook's `MAX_EVENT`.
2. With a store, a flow id and its proof: `record -> status_line::context(&input, now)` ->
   `Store::set_context(id, &context)`.
3. `settings(dir, &env.claude_home())` -> `status_line::users(&settings, &exe): Option<&str>`,
   `dir` the input's `workspace.project_dir`, else the process folder.
4. `process::output_with_input(command, dir, "SAAIO_STATUSLINE", input, LIMIT)` ->
   `Document::Text`. With `SAAIO_STATUSLINE=1` set, `run` returns `Silent` before step 1.

Errors: each step fails apart from the others. Input that is not JSON, no store, no proof:
nothing recorded, the user's status line still runs with the bytes as they came. No user status
line: `Document::Silent`. It fails or passes 5 s: `Silent`, one line in server.log.

### The server folds and the UI draws

1. `StoreWatch::changed -> Store::stamps()`: newest change of log, heartbeat, call, context.
2. `Store::logs()` -> `fold::views -> fold(..)` -> `with_live(view, &log.live): FlowView`.
3. `Sidebar::flow_rows -> Sidebar::meter`, `Sidebar::note`; `Rail::rows -> Sidebar::tile`;
   `ContextUse::level -> Theme::level_style`.
4. `saaio status`: `commands::views -> fold::views`.

## Test seams

- Unit: `live.rs`, `calls::doing`, `ContextUse::level`, `with_live` per state, the store's round
  trips, a broken file, `stamps`, `remove`.
- `*/live.rs` and `status_line.rs` on recorded payloads; new fixtures: a Codex rollout with
  `token_count`, a Claude Code status line input (2.1.348); agy's `transcript_tools.jsonl` as is.
  Parallel calls, a subagent's call.
- `fuzzing.rs`: the hook oracles also call `call` and `context`; a new oracle `status_line`, its
  strategy, a `.fuzz` target.
- `tests/cli/`: `hooks.rs` (Pre then Post sets and clears `call` in `status --json`, per harness;
  context for Codex and agy), new `statusline.rs` (records; runs a fake user status line from a
  scratch Claude home; a slow or failing one prints nothing).
- UI: unit tests for `meter`, the rows, the rail; golden files rewritten.

## Assumptions

1. The master's row gets no context line; its settings stay untouched.
2. Plain sessions get the line and the call too.
3. One call per flow: the latest begun shows; a subagent's calls do not, the row says `agent: ..`.
4. The user's status line `padding` is not carried over.
5. A status line from managed settings outranks saaio's: no context line then.
6. Line: green below 80%, warning from 80%, critical from 90%; rail tile faint below 50%.
7. The board's cards and detail do not change; the task count stays there.
8. Docs in the same PR: the UI docs, `docs/cli.md` (`--json`, status), CHANGELOG, HANDOVER's
   harness facts (agy's 256000 and how it was found), CLAUDE.md (this plan, the new files).

## Tasks

### Data

- [x] Add `src/live.rs` (`Call`, `Context`, `Live`, `Context::of`) with unit tests
- [x] Add `Store::call`, `set_call`, `forget_call`, `context`, `set_context`, `FlowLog::live` in `logs`, both files in `stamps` and `remove`, with tests
- [x] Add `FlowView::call`, `context`, `ContextUse`, `Level`, `VIEW_VERSION` 5 and `fold::with_live` in `views`, with tests per state

### Adapters

- [x] Add `calls::Tool` and `calls::doing` with unit tests
- [x] Add `CallEdge`, `Adapter::call` and the three `live::call` with tests on recorded payloads
- [x] Add `Adapter::context`, `codex::live::context` and `agy::live::context` with a recorded Codex `token_count` rollout and agy's transcript
- [x] Add `claude_code::status_line` (`entry`, `context`, `users`), `entry` in `settings` and `plain_settings`, with a recorded status line input
- [x] Extend the hook oracles in `fuzzing.rs` with `call` and `context`, add the `status_line` oracle, its strategy and `.fuzz` target

### Commands

- [x] Add `hook::record_live` and the forget at a turn's end, with `tests/cli/hooks.rs` cases per harness
- [x] Add `process::output_with_input` with tests for output, failure and the limit
- [x] Add `saaio statusline` (`cli/commands/statusline.rs`, `Command::Statusline`) with `tests/cli/statusline.rs`
- [x] Show `context` in the status list and `doing`, `context` in the detail, with tests

### UI

- [x] Add `Glyphs::meter`, `Glyphs::tile`, `Theme::level_style` with tests
- [x] Add `sidebar/meter.rs` (`meter`, `tile`) with unit tests
- [x] Rework `flow_rows` (meter row, phase time in place of the task count) and `note` (the call), update tests and golden files
- [x] Draw the tile on the rail, update its tests and golden files

### Finish

- [x] Update the docs: UI docs, `docs/cli.md`, CHANGELOG, HANDOVER, CLAUDE.md
- [x] End-to-end check on a scratch store: a Claude Code worker shows the context line, the running call and the user's own status line in its pane; a Codex and an agy worker show line and call; the rail shows tiles; `saaio status --json` carries `call` and `context`

### After the review (decided 2026-12-18)

The user decided the review's open points: the first three are built, a blocked or denied call
that stays until the next call or the turn's end and the read-then-remove race are accepted.

- [x] `saaio statusline` reads the settings and runs the user's status line in the input's `workspace.project_dir`, else the process folder, with a CLI test that a nested folder's settings are not used
- [x] `status_line::users` leaves out a command that runs `saaio statusline` (the next settings file's is used), with unit tests and a CLI test
- [x] Check with a failing command whether Codex and agy run PostToolUse for a failed call; end the call there too if they run another event or none

Checked on Codex 0.172 and agy 1.6.0 with a real worker each: both run PostToolUse for a failed
shell command, so the call ends as it should and nothing changed.

## Review

Isolated review of `flow/sidebar-details` against `origin/main`, 2026-12-18.

### Fixed

- `fold::views` paired the folded views with the logs by position, so after a log that folds to
  no flow (no `started` line, as a crash can leave) every later flow showed the call and context
  use of the log before it. Shown by a failing test; each view now takes its own log's
  (`4c085c0`).
- A running call's text had no limit: a one-line command of megabytes went whole into
  `flows/<id>.call`, every fold and every board sent to the UI (a message is refused past
  8 MiB). `calls::doing` cuts the target to `REPORT_TEXT_LIMIT` (`df4cb67`).
- Claude Code runs PostToolUseFailure in place of PostToolUse for a call that failed (probed on
  2.1.352: a Read of a missing file), so the row kept saying `reading ..` until the next call or
  the turn's end, against what HANDOVER said. The event joins `EVENTS` and ends the call
  (`8286ef8`; the master's settings carry the event too, where it does nothing).
- The doc comment of `status::services` had slipped onto the new `context` (`f9f9a53`).

### Open

- A call Claude Code's sandbox blocks or a denied permission stops runs no hook after PreToolUse
  (probed: a blocked `ls` ran PreToolUse only), so its text stays while the flow works, until the
  next call begins or the turn ends. Recommendation: accept for now, it is in HANDOVER; a later
  fix could drop a call at the next PreToolUse of any id (already so) and at PermissionRequest's
  denial.
- Not verified whether Codex and agy run PostToolUse for a failed call. Recommendation: check
  once with a failing command in each; if not, the same stale text shows there.
- `saaio statusline` reads the user's status line from `.claude/settings*.json` in its process
  folder. If Claude Code starts the status line in the folder the agent has moved to
  (`workspace.current_dir`) and not the launch folder, a `.claude/settings.json` in a nested
  folder (a vendored repository) would get its command run, which plain Claude Code never does.
  Not proven: a status line does not run in `claude -p`. Recommendation: before the merge, take
  the folder from the input's `workspace.project_dir` (else the process folder), which is cheap
  and removes the question.
- `saaio statusline` does not read managed settings and has no guard against a user status line
  that is itself `saaio statusline` (it then chains until the 5 s limit). Recommendation: leave
  out a command that runs this binary's `statusline`; managed settings are Assumption 5.
- Ending a call is read-then-remove, so of two hooks at the same instant a call that just began
  can be removed by another's end. Cosmetic and rare; no change recommended.

### Where to look

1. `src/cli/commands/statusline.rs` `run` with `status_line::users` and
   `process::output_with_input`: a command from a settings file run through `sh -c` on every
   redraw; which folder, which files, the 5 s limit.
2. `src/cli/commands/hook.rs` `record_live` and the forget at a turn's end, with
   `src/adapter/*/live.rs`: when a call begins and ends per harness, and what stays stale.
3. `src/store.rs` `call`, `context`, `write_beside`, `stamps`: two new files per flow, replaced
   whole, a broken one read as none; `fold::with_live` decides when they show.
4. `src/ui/sidebar/rows.rs` `flow_rows` and `meter.rs`: a row is now up to four lines and the
   task count left it; the golden files show the look.

Routine: `live.rs`, `view.rs`, the theme, the status output, the fuzz target, the docs.

### Checks

- `cargo fmt --check`, `cargo clippy --all-targets --all-features -- -D warnings` and
  `cargo test --all-features` pass at `f9f9a53`. `.fuzz/` did not change after `e722c79`.
- Claude Code's `/security-review` ran on `origin/main...HEAD` in its own agent: no finding at
  its bar; its one candidate below it is the status line's folder above.
- The production fixes were reviewed again by the same reviewer, not independently.
- No end-to-end run of the UI in this review.

### Second review: the tasks after the review

Isolated review of `b0851de..HEAD` (the three tasks under "After the review"), 2026-12-18. The
first review above stands as it is; its three open points that were built are closed by this.

#### Fixed

- A user's status line that calls `saaio statusline` in a form `status_line::users` cannot see
  (a script, `exec`, a redirect) still ran itself again, and not "until the 5 s limit" as the
  first review said: every run starts the next in a process group of its own, which the limit of
  the one above never kills. Measured with a script that gave up after 14 s: the chain grew on
  after the first run had returned, about 450 live processes throughout. The user's status line
  now runs with `SAAIO_STATUSLINE=1`, and `saaio statusline` does nothing when it is set
  (`a0480b3`; `process::output_with_input` takes the variable's name, the plan's signatures and
  call chain say so).
- `status_line::own` asked for no word boundary, so `saaiostatusline` or `~/bin/saaiostatusline`
  was skipped as saaio's own, and a bare `statusline` when this binary's path cannot be read.
  Shown by failing unit cases (`58be215`).
- A doc comment line of 126 columns in `statusline.rs` and an unwrapped paragraph in HANDOVER
  (in `a0480b3`).

#### Open

- A user's status line that prints nothing makes `saaio statusline` print one empty line
  (`Document::Text("")`; shown with `true` as the command), where plain Claude Code gets no
  output. Older than these commits, and not known to show in the pane. Recommendation: return
  `Silent` for empty output, a two-line change, after a look at a real pane.
- When the input names no `workspace.project_dir` that exists, the settings and the folder are
  the process folder's again, as before the change. Claude Code always names it, so this only
  meets input of another shape. Recommendation: accept.
- The third task changed no code: that Codex 0.172 and agy 1.6.0 run PostToolUse for a failed
  shell command rests on the implementer's check with real workers, which this review did not
  repeat. Recommendation: accept; a harness release that changes it shows as a stale row only.

After the second review: a user's status line that prints nothing now leaves nothing printed
(`Document::Silent`, with a CLI test); the other two open points are accepted as recommended,
unless the user decides otherwise at the merge request.

#### Where to look

1. `src/cli/commands/statusline.rs` `run`: the guard first, then which folder (`project_dir`,
   else the process folder) decides both the settings read and where the command runs.
2. `src/adapter/claude_code/status_line.rs` `users` and `own`: which commands count as saaio's
   own. A miss is harmless now (the guard), a false hit skips a user's line for the next file's.

Routine: `project_dir`, the fuzz oracle, the tests, the docs.

#### Checks

- `cargo fmt --check`, `cargo clippy --all-targets --all-features -- -D warnings`,
  `cargo test --all-features` and clippy in `.fuzz/` pass at `a0480b3`.
- Claude Code's `/security-review` ran on `b0851de..HEAD` in its own agent: no finding. It took
  the chain to be bounded by the 5 s limit, which the measurement above corrects.
- The two production fixes were reviewed again by a fresh agent given only the commits and their
  findings: no problem found.
- No end-to-end run of the UI in this review; `saaio statusline` was run by hand on a scratch
  store.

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
/// The command of the first of `settings` that sets a statusLine of type command.
pub fn users(settings: &[Value]) -> Option<&str>;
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
/// Runs a shell line in `dir` with `input` on its stdin, in a process group of its own; its
/// stdout, or an error. Past `limit` the group is killed.
pub fn output_with_input(line: &str, dir: &Path, input: &[u8], limit: Duration) -> Result<String>;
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
3. `settings(cwd, &env.claude_home())` -> `status_line::users(&settings): Option<&str>`.
4. `process::output_with_input(command, cwd, input, LIMIT)` -> `Document::Text`.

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

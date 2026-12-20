# Master context line and agy exact context percentage

Design review page: `.design-code/master-context-implementation.html` (local, git-excluded).

## Decision

Keep the master's context in `waits/master.context` beside `master.turn` (forgotten when opening `PaneKey::Master`), send it on `ServerMsg::Master` (`PROTOCOL_VERSION` 9 → 10), share status-line parsing in `src/adapter/status_line.rs`, add an optional adapter argument to `saaio statusline` (default `claude-code`, `agy` for agy), and mark status-line readings `exact: true` on internal `live::Context` so agy's 256,000-token transcript fallback never overwrites them. Row `0` (the master) gets both the sidebar context meter line (between the `master` name row and the optional `place` row) and the rail context tile. `Board`, `VIEW_VERSION`, and `saaio status --json` stay unchanged. Never record or log agy's `email` (or other account fields) from its status-line payload. Mention the protocol bump restart (`saaio --stop`, then `saaio`) in `CHANGELOG.md` and docs.

## Units

### `src/live.rs` (modified)
```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Context {
    pub percent: u8,
    pub tokens: u64,
    pub at: u64,
    #[serde(default)]
    pub exact: bool,
}

impl Context {
    pub fn of(tokens: u64, window: u64, at: u64) -> Option<Context>; // exact: false
}
```

### `src/store.rs` (modified)
```rust
const MASTER_CONTEXT_FILE: &str = "master.context";

impl Store {
    pub fn master_context(&self) -> Option<ContextUse>;
    pub fn set_master_context(&self, context: &ContextUse) -> Result<()>;
    pub fn forget_master_context(&self) -> Result<()>;
}
```

### `src/proto.rs` (modified)
```rust
pub const PROTOCOL_VERSION: u32 = 10;

pub enum ServerMsg {
    // ...
    Master {
        cwd: String,
        branch: Option<String>,
        turn: Option<MasterTurn>,
        context: Option<ContextUse>,
    },
}
```

### `src/adapter/status_line.rs` (new, moved from `src/adapter/claude_code/status_line.rs`)
```rust
pub(super) fn entry(flow_exe: &Path, adapter: Adapter) -> Value;
// ClaudeCode: { "type": "command", "command": "'<exe>' statusline" }
// Agy:        { "type": "command", "command": "'<exe>' statusline agy", "enabled": true }

pub fn context(input: &Value, now: u64) -> Option<Context>;
// Returns None if used_percentage missing/out of 0..=255, or if percent == 0.0 && tokens == 0 && current_usage.is_null().
// Otherwise sets exact: true. Never reads or returns email.

pub fn users<'a>(settings: &'a [Value], exe: &Path) -> Option<&'a str>;
// Skips null and own() entries (statusline, statusline claude-code, statusline agy);
// returns None when enabled == false, type != "command", or command is blank.

pub fn project_dir(input: &Value) -> Option<&Path>;
fn own(command: &str, exe: &Path) -> bool;
fn shell_quoted(text: &str) -> String;
```

### `src/adapter/claude_code.rs` (modified)
```rust
// Remove `pub mod status_line;`; use `crate::adapter::status_line`.
pub fn settings(flow_exe: &Path) -> String;        // status_line::entry(flow_exe, Adapter::ClaudeCode)
pub fn plain_settings(flow_exe: &Path) -> String;  // status_line::entry(flow_exe, Adapter::ClaudeCode)
pub fn master_settings(flow_exe: &Path) -> String; // adds "statusLine": status_line::entry(flow_exe, Adapter::ClaudeCode)
```

### `src/adapter/agy.rs` (modified)
```rust
// Replaces trusted_folder(folder: &Path) -> Vec<String>.
pub fn settings(flow_exe: &Path, trusted: Option<&Path>) -> Vec<String>;
// JSON with "statusLine": status_line::entry(flow_exe, Adapter::Agy),
// plus "trustedWorkspaces": [folder] when trusted is Some.
```

### `src/adapter.rs` (modified)
```rust
pub mod status_line;

impl Adapter {
    pub fn wiring(self, flow_exe: &Path, trusted: Option<&Path>, base: Option<&str>) -> Vec<String>;
    // Adapter::Agy => agy::settings(flow_exe, trusted)

    pub fn plain_wiring(self, flow_exe: &Path, trusted: Option<&Path>) -> Vec<String>;
    // Adapter::Agy => agy::settings(flow_exe, trusted)

    pub fn wire_master(self, argv: Vec<String>, flow_exe: &Path, instructions: &str, fresh: bool, version: Option<&Version>) -> Vec<String>;
    // Adapter::Agy => agy::settings(flow_exe, None) (+ -i MASTER_OPENING when fresh)
}
```

### `src/fuzzing.rs` (modified)
- Import `crate::adapter::status_line` instead of `crate::adapter::claude_code::status_line`.

### `src/cli/commands/statusline.rs` (modified)
```rust
#[derive(Debug, clap::Args)]
pub struct Args {
    /// The harness: claude-code (the default) or agy
    adapter: Option<String>,
}

pub fn run(args: &Args, ctx: &Context) -> Document;
fn record(store: &Store, waiter: &Waiter, input: &Value, now: u64) -> Result<()>;
fn settings_for(adapter: Adapter, dir: &Path, homes: &Homes) -> Vec<Value>;
// ClaudeCode: dir/.claude/settings.local.json, dir/.claude/settings.json, homes.claude/settings.json
// Agy:        homes.gemini/antigravity-cli/settings.json
```

### `src/cli/commands/hook.rs` (modified)
```rust
fn record_live(store: &Store, adapter: Adapter, id: FlowId, payload: &Value, last_line: &LineReader, log: &Log, now: u64);
// Skips adapter.context when store.context(id).is_some_and(|context| context.exact).

fn record_master_context(store: &Store, adapter: Adapter, payload: &Value, last_line: &LineReader, log: &Log, now: u64);
// Called for Hooked::Master. Skips adapter.context when store.master_context().is_some_and(|context| context.exact).
```

### `src/cli.rs` (modified)
- Update `Command::Statusline` doc comment to cover Claude Code and agy, workers, plain sessions, and the master.

### `src/server/panes.rs` and `src/server/conn.rs` (modified)
- `panes::open_pane`: when `spec.key == PaneKey::Master`, call `self.store.forget_master_context()` beside `self.store.forget_master_turn()`.
- `conn::send_master`: populate `context: self.store.master_context().map(|context| ContextUse { percent: context.percent, tokens: context.tokens })`.

### `src/ui/app.rs`, `src/ui/app/messages.rs`, `src/ui/sidebar.rs`, `src/ui/sidebar/meter.rs`, `src/ui/sidebar/rows.rs`, `src/ui/rail.rs` (modified)
- `ui::app::Master`: add `context: Option<ContextUse>`; `App::sidebar` passes `master_context: self.master.context`.
- `ui::app::messages`: `ServerMsg::Master { cwd, branch, turn, context }` sets `self.master.context = context` without touching `self.changed`, `self.master.unseen`, or notifications.
- `ui::sidebar::Sidebar<'a>`: add `pub master_context: Option<ContextUse>`.
- `ui::sidebar::meter`:
  ```rust
  pub(super) fn meter(&self, context: ContextUse) -> Line<'static>;
  pub fn tile(&self, context: ContextUse) -> Span<'static>;
  ```
- `ui::sidebar::rows`: `master_rows` draws `self.meter(context)` between the `master` name line and the optional `place` line (same `key: Some(PaneKey::Master)` and `mark`). `flow_rows` passes `context` to `self.meter(context)`.
- `ui::rail`: master row (`0`) appends `Span::raw(" ")` and `sidebar.tile(context)` when `sidebar.master_context` is `Some`; worker row uses `sidebar.tile(context)`.

## Data

- `live::Context` (internal store JSON in `flows/<id>.context` and `waits/master.context`): `{ percent: u8, tokens: u64, at: u64, exact: bool }` (`#[serde(default)]` on `exact`).
- `view::ContextUse` (existing wire & `--json` type, unchanged): `{ percent: u8, tokens: u64 }`.
- `ServerMsg::Master` (protocol v10): `{ cwd, branch, turn, context }`.
- Never persisted or logged: `email`, `plan_tier`, `quota`, or raw status-line JSON.

## Call chains

1. **Status line (`saaio statusline [agy]`)**:
   - `Harness -> statusline::run(args, ctx)`
   - `ctx.env.saaio_statusline` -> `Document::Silent`
   - Unknown `args.adapter` -> `server_log::append`, `Document::Silent`
   - Reads stdin (cap `MAX_EVENT`); JSON parse failure logs message without payload, still tries user's command
   - Picks `Waiter::Master` if `ctx.env.is_master()`, else `Waiter::Flow(id)` if `ctx.env.flow_id()` parses
   - If store + waiter + `identity::proves`: `statusline::record -> status_line::context(reported, now) -> store.set_master_context | store.set_context` (write error logged, does not block user's command)
   - `dir = status_line::project_dir(reported)` (if existing dir) else `cwd`
   - `statusline::settings_for(adapter, dir, &ctx.env.homes()) -> status_line::users(&settings, &exe)` (`None` if missing, disabled, non-command, or `own`)
   - `process::output_with_input(command, dir, "SAAIO_STATUSLINE", &input, 5s) -> Document::Text` (error logged -> `Document::Silent`)
2. **Hook fallback (`saaio hook <adapter>`)**:
   - `hook::hook` -> `Hooked::Master`: `record_master_context` skips if `store.master_context().is_some_and(|c| c.exact)`, else `adapter.context` -> `store.set_master_context`
   - `hook::hook` -> `Hooked::Flow(id)`: `record_live` skips `adapter.context` if `store.context(id).is_some_and(|c| c.exact)`, else `adapter.context` -> `store.set_context`
3. **Server to UI**:
   - `panes::open_pane(Master) -> store.forget_master_context()`
   - `conn::send_master() -> store.master_context() -> ServerMsg::Master { .., context }` (sent when `!= sent_master`)
   - `App::on_server(ServerMsg::Master) -> self.master.context = context`
   - `Sidebar::master_rows -> self.meter(context)` and `Rail::rows -> sidebar.tile(context)`

## Test seams

- Unit tests: `src/live.rs`, `src/store.rs`, `src/adapter/status_line.rs`, `src/adapter/agy.rs` / `src/adapter.rs`, `src/adapter/claude_code/tests.rs`, `src/proto/tests.rs`, `src/ui/sidebar/meter.rs`, `src/ui/sidebar.rs`, `src/ui/rail.rs`, `src/ui/app/tests/golden.rs`.
- Server tests: `src/server/tests.rs` for `master.context` forgotten on open and pushed on change.
- CLI tests: `tests/cli/statusline.rs` (master proof, `agy` settings, `enabled: false`, startup 0% ignored, exact reading without email leaked) and `tests/cli/agy_hooks.rs` (transcript fallback kept when `!exact`, never overwrites `exact: true`, master transcript fallback).
- Live E2E check: scratch `SAAIO_HOME`, minimal `agy` run verifying exact % recorded with no email in store/log and user settings untouched, ending with `saaio --stop`.

## Assumptions

- Bare `saaio statusline` continues to mean `claude-code`.
- agy `--settings` sets `"enabled": true` explicitly; user's `"enabled": false` still skips running their command.
- agy status-line settings come from `<gemini_home>/antigravity-cli/settings.json` only.
- `master.context` is forgotten when opening `PaneKey::Master`, mirroring `master.turn`.
- `exact: true` on a flow's `.context` is never downgraded by a later transcript estimate.
- Master's context meter renders between ` 0 <glyph> master` and `     <place>`.
- Master context updates do not highlight row `0`, set `unseen`, or raise notifications.
- `Board`, `VIEW_VERSION`, and `saaio status --json` stay unchanged.

## Review Decisions

- Save plan as `.claude/plans/plan-flow-master-context.md` and list it in `CLAUDE.md`.
- Note in `CHANGELOG.md` and docs that the protocol bump (9 → 10) requires restarting the server (`saaio --stop`, then `saaio`).
- Run a fresh-agent review before opening the pull request.

## Tasks

- [x] Add `exact: bool` (`#[serde(default)]`) to `live::Context` (set `false` in `Context::of`) and unit tests for default deserialization
- [x] Add `Store::master_context`, `set_master_context`, and `forget_master_context` using `waits/master.context`, with unit tests
- [x] Move `src/adapter/claude_code/status_line.rs` to `src/adapter/status_line.rs` with `entry(exe, adapter)`, agy pre-reply `0%` guard, `exact: true`, `"enabled": false` check, `own` matching optional adapter arg, update `src/fuzzing.rs`, and add unit tests
- [x] Wire `statusLine` in `claude_code::master_settings` and replace `agy::trusted_folder` with `agy::settings(exe, trusted)` across `Adapter::{wiring, plain_wiring, wire_master}`, updating adapter tests
- [x] Update `saaio statusline` to take optional `adapter` (default `claude-code`), handle `Waiter::Master` and `Waiter::Flow`, and read `<gemini_home>/antigravity-cli/settings.json` for agy; update `saaio hook` (`record_live` and `record_master_context`) to skip transcript writes when stored context is `exact: true`
- [x] Bump `PROTOCOL_VERSION` to 10 and add `context: Option<ContextUse>` to `ServerMsg::Master`, forgetting `master.context` in `panes::open_pane` and sending it in `conn::send_master`, updating `proto/tests.rs`, `strategies.rs`, and `server/tests.rs`
- [x] Render master context line in `Sidebar::master_rows` and tile on row `0` in `Rail::rows` via `Sidebar::meter(context)` and `Sidebar::tile(context)` without triggering turn highlights/alerts; add unit and golden tests
- [x] Change `view::Level` and `ContextUse::level` to three levels (`0..=50` green/`done`, `51..=80` yellow/`waiting`, `81..` red/`blocked`), updating `theme::level_style`, `Sidebar::meter` (percent stands out above 50%), `Sidebar::tile`, tests, golden files (if changed), and `docs/ui.md`
- [x] Add CLI E2E tests in `tests/cli/statusline.rs` and `tests/cli/agy_hooks.rs` covering master proof, `agy` status line, `enabled: false`, startup 0%, no email leaked, `exact` precedence, and transcript fallback
- [x] Update `CLAUDE.md` (plan list), `CHANGELOG.md` (including `saaio --stop` restart note for protocol 10), `docs/agents.md`, `docs/cli.md`, `docs/files.md`, `docs/ui.md`, and `docs/HANDOVER.md`
- [x] Run end-to-end check with a scratch `SAAIO_HOME` and minimal `agy` usage verifying exact context percentage, no email recorded or logged, user settings untouched, and clean `saaio --stop`

## Review

### Fixed

- `src/ui/app/tests/sidebar.rs` `a_masters_context_update_does_not_light_its_row_or_mark_it_unseen`: tested with `turn: None`, where `App::master_state()` short-circuits before checking `unseen`, so it would still pass if a context update set `unseen` or dropped `context`. Updated to keep a seen `State::Idle` turn and assert `!app.master.unseen`, `app.master_state() == None`, and `app.master.context == Some(context)` (`f5169fa`).
- `CLAUDE.md` adapter summary: still pointed to `claude_code/status_line.rs`, described `agy.rs` as passing only folder trust, and omitted `record_master_context`. Updated to match `src/adapter/status_line.rs`, `agy::settings`, and `hook::record_master_context` (`e655968`).

### Open

- **Non-atomic check-then-write between `saaio hook` and `saaio statusline` (unreproduced, low risk):** `hook::record_live` and `hook::record_master_context` read `context.exact` before writing the transcript estimate, so a hook finishing right after the first status-line reply could overwrite `exact: true` once with `exact: false` until the next status-line update. Recommendation: leave as-is unless observed in practice; locking adds complexity for a best-effort file and the next reply restores `exact: true`.
- **`status_line::own` suffix matching (low risk):** skips single-space `statusline agy`, `statusline claude-code`, and bare `statusline`, matching what saaio generates; extra spaces or a quoted adapter name would not be skipped by `own()`, though `SAAIO_STATUSLINE=1` still prevents recursion. Recommendation: leave as-is unless users hand-write wrapped status-line commands.

### Where to look

1. `src/adapter/status_line.rs` `context()`, `users()`, `own()` and `src/cli/commands/statusline.rs` `run()`, `settings_for()`: pre-reply `0%` guard, `exact: true`, no account fields (`email`) read or logged, `"enabled": false` hiding farther settings, proof check for `Waiter::Master`, and `SAAIO_STATUSLINE=1` recursion guard.
2. `src/cli/commands/hook.rs` `record_live()` and `record_master_context()`: `exact: true` precedence over transcript fallback for both workers and the master.
3. `src/server/panes.rs` `open_pane()`, `src/server/conn.rs` `send_master()`, and `src/ui/app/messages.rs` `on_server(ServerMsg::Master)`: `waits/master.context` cleared on master open/restart, pushed on protocol 10 without touching `changed`, `unseen`, or notifications.
4. `src/view.rs` `Level` / `ContextUse::level()`, `src/ui/theme.rs` `level_style()`, and `src/ui/sidebar/meter.rs`: three-level color thresholds (`0..=50` done, `51..=80` waiting, `81..` blocked) and percent emphasis above 50%.

Routine/skimmable: `src/live.rs`, `src/store.rs`, `src/proto.rs`/`src/proto/tests.rs`, `src/strategies.rs`, `src/ui/sidebar.rs` test struct initializers, `src/ui/board/fixtures.rs`, golden files, and docs (`CHANGELOG.md`, `docs/`).

### Checks

- Full test suite, `cargo clippy --all-targets --all-features -- -D warnings`, and `cargo fmt` passed at `b64d3d5` (prior to this review).
- After `f5169fa` and `e655968` (test-only and doc-only fixes; no production code changed, so no second fix-review pass was required): `cargo test --lib -- a_masters_context_update_does_not_light_its_row_or_mark_it_unseen`, `cargo fmt --check`, and `cargo clippy --all-targets --all-features -- -D warnings` passed.
- Security review tool (`/security-review` / `codex-security:security-diff-scan`): not available in this harness, skipped.


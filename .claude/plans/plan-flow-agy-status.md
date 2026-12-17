# Plan: agy-status - what agy's hooks cannot see

Part 3 of 3 of agy as saaio's third harness. Parts 1 and 2: `plan-flow-agy-hooks.md`,
`plan-flow-agy-launch.md`.

- Design page (approaches and implementation): https://claude.ai/artifact/8x2RcQaTpCVXNcn9xyk8pZ
- The three-flow plan: https://claude.ai/artifact/W8pbpPmiuECGezdPh8F5pa
- Recordings: `/private/tmp/claude-501/s/249479682308/scratchpad/agy/log/<run>/` (payloads, the
  transcript at each PreInvocation and Stop, `pty.raw`), timelines in `../<run>.txt`. The scratchpad
  can vanish: the first tasks copy what they need.

## Decision

- Approach A: the server keeps agy's status report (OSC 7501) and the flow in step. It acts when a
  report changes, and on each tick while a dialog stands, since the root's Stop can land during a
  subagent's dialog and agy reports a dialog once.
- A report at rest (`idle`, `done`, `error`) while the busy mark says `turn` ends the turn. After a
  Stop hook the mark is already idle, so the same report does nothing.
- A pane opened with a first prompt is marked `Busy::Typed`, so news waits for that turn's Stop.
- Approved in advance by Jan (2026-12-17): the recommended option on every design question, asking
  only for what is destructive, changes the scope or has no clear recommendation.

## Verified with agy 1.5.32 (2026-12-17, scratch folder, 14 sessions)

- A hook ends before the report that follows it: `PreToolUse` then `blocked`, Stop then `done`.
- Permission dialog: `blocked:kind=permission`, msg `Approve Bash: echo hi > note.txt`; `working` at
  Yes, `PostToolUse` only when the command ended. No or Esc: `idle`, no hook.
- Esc while the model writes or a tool runs: `idle`, no hook; a PreToolUse hook still running is
  killed (SIGKILL).
- Question dialog: the hook's PreToolUse, then `blocked:kind=question`; an answer and Esc both give
  `working`, PostToolUse (`A1: User Skipped`) and the turn goes on. Hooks settle it.
- A subagent's permission dialog: `blocked:kind=permission`, msg `Approve subagent action`, about 1 s
  after its PreToolUse; the root's Stop came 4 s later, while it stood. `working` at the approval.
  Denied: `working`, `done` (msg the root's last answer); the root gets no hook and is never woken.
- A busy Stop (`fullyIdle` false) sends no report: the status stays `working`. Esc at the prompt with
  a subagent out does nothing.
- A prompt submitted after `done` can report `idle` just before `working`.
- A failed turn: Stop with `terminationReason` `ERROR` and `error`, then `error` with msg
  `agent executor error: <error>`. One that fails before its first step (no model list) runs no hook,
  SessionStart included: only `working`, `error` with msg.
- A subagent that failed or went idle without a message: agy wakes the root with a SYSTEM_MESSAGE,
  `[Message] timestamp=.. sender=system priority=.. content=The subagent <role> (<type>) with id ".."
  encountered an error ..` or `content=Subagent <id> has gone idle. ..`. One killed with
  `manage_subagents` (`Action` `kill`) brings no message.
- A transcript's GENERIC steps follow their calls in order, parallel calls included, with no call id;
  `status` is DONE, CANCELED or ERROR; an ERROR_MESSAGE step is a retried request.
- `-i=<prompt>` with a paste at the idle report, at once or 0.3 s later: agy queued the paste and ran
  both turns (2 of 2).

## Units

### `src/adapter.rs`

```rust
pub use answer::turn_end;   // was private to the adapters

/// True when only a status report says that the harness ended a running turn with `status`: Codex's
/// failed turn; agy's interrupted one, one that failed before its first step, one whose last
/// subagent was denied. Replaces hooks_failed_turn.
pub fn ends_unhooked(self, status: Status) -> bool;   // ClaudeCode false, Codex Error, Agy Idle|Done|Error
/// True when only a status report says that a dialog holds a running turn: agy.
pub fn reports_dialogs(self) -> bool;
```

### `src/server/program_status.rs`

```rust
/// Ends a turn a report says is over though no hook did. Was fail_turn.
fn end_turn(&mut self, key: &PaneKey, report: &Report);
/// What that turn ended on: Error -> Blocked "turn failed: <transcript's error, else the report's
/// message>" (FAILED without either), Done -> turn_end(message), else Idle { INTERRUPTED }.
fn ending(&self, key: &PaneKey, report: &Report) -> EventKind;
/// Was failed_turn: adapter.ends_unhooked(after.status), before not at rest, busy Turn; for an Error
/// also Typed.
fn ended_unhooked(before: Option<&Report>, after: &Report, adapter: Option<Adapter>, busy: Busy) -> bool;
/// Records `kind` when it changes what shows: in a flow's log (fold::changes), or as the master's
/// turn. True when it did; a failure is logged.
pub(super) fn record(&mut self, key: &PaneKey, kind: EventKind) -> bool;
```

The master's turn becomes Idle at every such end, as today.

### `src/server/dialogs.rs` (new)

```rust
impl Server {
    /// A report changed: closes the dialog that is gone, shows the one that stands.
    pub(super) fn dialog_changed(&mut self, key: &PaneKey);
    /// Each tick: shows again a dialog a hook's event hid.
    pub(super) fn show_dialogs(&mut self);
    fn show_dialog(&mut self, key: &PaneKey);
    fn close_dialog(&mut self, key: &PaneKey);
}
/// Waiting on what the report says: "permission: <message>" for a permission, else (and for one
/// without a message) startup::dialog_question.
fn asked(report: &Report) -> EventKind;
/// What a session in `state` goes back to once its dialog closed: Delegated with its delegate, else
/// Working; None for one a dialog does not hold (waiting on something else, blocked, finished).
fn back_to(state: State, delegate: Option<&str>) -> Option<EventKind>;
```

- A dialog counts when the adapter `reports_dialogs`, a turn began in the pane since it opened
  (`turn_began`) and its report is Blocked.
- `PaneState.dialog: Option<EventKind>`: what to go back to. Set when shown, taken when closed, None
  when the pane opens. While it is set, a Waiting flow takes a changed question.
- A dialog shown in an idle session (a Stop ended the turn while a subagent still ran) marks it
  `Busy::Turn` again, so a denial's `done` ends it and an approval waits for the next Stop.
- While a dialog stands nothing is typed into the pane (`in_dialog`, asked by `past_start`): an Enter
  would answer it. A program that exits in one closes it (`end_dialog`), so the flow blocks on the exit.
- Closing puts it back only while the session still waits, and not when the report ended the turn
  (`end_turn` drops it).

### `src/launch/pane.rs`, `src/server/master.rs`, `src/server/panes.rs`

`PaneSpec.prompted: bool`: the command line carries a first prompt (a worker that starts with a
non-empty prompt, a fresh master whose command line got `MASTER_OPENING`).
`open_pane` marks such a pane with an adapter `Busy::Typed` with `line_at` now, else idle.

### `src/adapter/agy.rs`

```rust
/// Was subagent_call_or_message.
fn subagent_call_or_end(line: &str) -> bool;
/// A step that says a subagent is back or gone: its message, agy's own about it, a kill; not the
/// message of a background command (sender `<conversation>/task-<n>`).
fn subagent_ended(step: &Value) -> bool;
/// Was message_sender: who sent a message step, and what it says.
fn message(step: &Value) -> Option<(&str, &str)>;
```

### `src/ui/peek/agy.rs` (new), `src/ui/peek.rs`, `src/ui.rs`, `src/cli/commands/ui.rs`

```rust
/// The reported transcript's real path when it lies under <gemini home>/antigravity-cli/brain.
pub(super) fn transcript(gemini_home: &Path, reported: &str) -> Option<PathBuf>;
/// The peek lines in a stretch of agy transcript; a result belongs to the oldest call still open.
pub(super) fn parse(text: &str, cut: bool) -> Vec<PeekLine>;
```

`Format::Agy`; `transcript_of(flow, homes: &Homes, codex_home)`, `PeekCache::new(homes, codex_home)`,
`UiEnv.homes: Homes` in place of `claude_home`. Codex's and agy's path check share one
`inside(folder, reported)`. Tools: run_command Bash, read_file Read, write_file Write, edit_file Edit,
others by agy's name. A result is its step's first line after the `Created At`, `Completed At`,
`Duration` and `Command exited with code` / `Command output:` lines.

## Call chains

1. Dialog: output -> `Server::program_status(key, report)` -> `dialog_changed(key)` -> `show_dialog`
   -> `back_to` kept in `PaneState.dialog` -> `record(Waiting)`.
2. Dialog over, Yes: `working` -> `dialog_changed` -> `close_dialog` -> `record(Working | Delegated)`.
3. Esc, No, denied subagent, early failure: report at rest -> `ended_unhooked` -> `end_turn` ->
   `ending` -> `record`, busy idle -> next tick `deliver_news`.
4. Stop during a dialog: `saaio hook` writes Delegated or Idle -> tick -> `show_dialogs` ->
   `show_dialog` -> `record(Waiting)`, `dialog` the new state.
5. Fresh start with news: `worker_spec` (prompted) -> `open_pane` -> Typed -> PreInvocation Turn ->
   Stop -> `hand_over`.
6. Errors: a log that cannot be read or written is logged in server.log; a standing dialog is tried
   again at the next tick.

## Test seams

- `adapter.rs`, `agy/tests.rs`: the arms; the recorded failed Stop; the delegated rule on a failed, a
  silent and a killed subagent.
- `server/tests/agy_turns.rs`: a stand-in agy printing the recorded reports on cue, over a real
  socket.
- `ui/peek/agy.rs`: recorded transcripts. `launch/pane.rs`, `master.rs`: `prompted`.

## Assumptions

1. The question is agy's text after `permission: `; a subagent's names no command.
2. A sign-in after the first turn counts as a dialog; the one at every start stays ignored.
3. A dialog the question hook recorded keeps its questions, also one asked while a subagent's dialog
   stands; the report adds nothing.
4. With two subagents out, the first one back ends `delegated` at the next busy Stop, as in part 1.
5. A start held over 30 s by a dialog lets its first prompt go; news pasted then is queued by agy.
6. Codex and Claude Code keep their rules, except that an error report now also ends a Codex turn
   that the server typed and no hook began.

## Tasks

- [x] Replace `hooks_failed_turn` with `ends_unhooked`, `fail_turn` and `failed_turn` with `end_turn`, `ending`, `ended_unhooked` and `record`, with unit tests and server tests for agy: Esc in a turn, a denied subagent's `done`, a failure before the first step, a Stop before `done`, the master's Esc
- [x] Add `dialogs.rs`, `reports_dialogs` and `PaneState.dialog`, called from `program_status` and the tick, with server tests: Yes, Esc, a Stop during a subagent's dialog and its approval, a question its hook recorded, the sign-in of a resumed pane, the master
- [x] Add `PaneSpec.prompted` and mark such a pane `Busy::Typed`, with unit tests and a server test of a fresh agy start with news waiting
- [x] Record the real failed Stop, the failed, silent and killed subagents' transcripts as fixtures and teach `delegated_stop` `subagent_ended`, with tests
- [x] Add the agy peek with `Homes` through `UiEnv` and `PeekCache`, with tests on recorded transcripts
- [x] Update docs/*.md, ROADMAP.md, CHANGELOG.md and CLAUDE.md
- [x] End-to-end check with real agy in scratch folders and a scratch store: a permission dialog answered and refused, an Esc, news after it, the peek, a worker whose conversation is gone with news waiting; the real `~/.gemini/config` unchanged

## Build notes

- End to end with agy 1.5.32 (2026-12-17), worker in `accept-edits` mode, a shell as the master: a
  permission dialog approved and one escaped, an Esc in a turn, the master's message after an Esc in
  the same session, the peek's lines, and a worker whose conversation was gone: its first prompt ran
  alone and its Stop handed over the waiting message. The person's `~/.gemini/config` did not change.
- Only stand-ins and recorded reports cover a dialog refused with "No", a subagent's dialog, a denied
  subagent and a turn that fails before its first step.
- A Codex turn that fails while its busy mark says typed now ends too: before, the mark stayed typed.

## Review

Reviewed 2026-12-17 against `origin/main` (0ef636e) in a context that had not seen the build. The
findings were each shown by a failing test first.

### Fixed

- News was pasted into a standing dialog once the session's mark was idle (its Stop asked something,
  then a subagent asked permission); the paste's Enter could approve the call. 9d26ffe
- A subagent's dialog denied after a Stop had ended the turn (another subagent or a background command
  was back first) left the flow `working` for good. 9d26ffe
- A question its hook recorded beside a standing subagent's dialog was replaced on the next tick, its
  options lost. 9d26ffe
- An agy that exited in a dialog left its flow `waiting permission`; it blocks with `agent exited`
  again. 9d26ffe
- A background command's end counted as a subagent's message, so the next busy Stop ended the turn with
  the subagent still out. 25ebf62
- This plan named `Adapter::opens_master`, which does not exist: corrected. 9d26ffe

### Open

- A subagent's dialog that opens while the flow already waits on the root's closing question does not
  show (as this plan says), and the master's answer is now held until someone answers the dialog in the
  pane. Recommendation: let the dialog take the place of a wait without `questions`; its end brings the
  question back through the `done` report. A follow-up, not a blocker.
- With two subagents out, the first one back still ends `delegated` (assumption 4). Recommendation:
  accept; a dialog of the second now shows and ends correctly.
- A sign-in that agy reports at an idle prompt ends as `idle interrupted`. Not seen with real agy.
  Recommendation: accept.
- The fixes ran against stand-ins and recorded transcripts only, not real agy. Recommendation: one
  real run of a subagent's permission dialog, approved and denied, before the release.

### Decided

- The dialog behind a closing question: a follow-up, in ROADMAP.md.
- Two subagents out, and a sign-in at an idle prompt: accepted.
- The real run was done at e6da6b3 with agy 1.5.32: a subagent's dialog approved (`delegated`, then
  `idle`) and one denied (`idle`), each with the root's Stop recorded before the answer, and a message
  after the denial woke the worker. The fixes for an exit inside a dialog, news held by a dialog, and
  a background command beside a subagent still rest on stand-ins.

### Where to look

1. `src/server/dialogs.rs`, `show_dialog`, `hold_turn`, `close_dialog`: what a session goes back to, and
   when the busy mark is set again.
2. `src/server/program_status.rs`, `program_status`, `ended_unhooked`, `end_turn`: which report ends a
   turn; it relies on a Stop hook finishing before the report that follows.
3. `src/server/news.rs`, `past_start`, with `open_pane` in `src/server/panes.rs`: when text may be typed
   into a pane.
4. `src/adapter/agy.rs`, `subagent_ended`: it reads agy's own wording, which an agy update can change.

Routine: the peek (`src/ui/peek/agy.rs`), `Homes` through `UiEnv`, fixtures and docs.

### Checks

- `cargo test --all-features`, clippy (`--all-targets --all-features -D warnings`) and
  `cargo fmt --check` passed at 9d26ffe; only this plan changed since.
- Claude Code's security review instructions were followed on the whole diff by the reviewer itself,
  without its sub-agents: no finding.
- The fixes were re-read by the reviewer who wrote them, not independently.

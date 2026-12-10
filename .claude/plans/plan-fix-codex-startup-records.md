# Fix: a Codex 0.174 worker on a startup dialog shows working for 30 s, then only a stall guess

Report: harness-news report items 3.2 and 1.6 (https://claude.ai/artifact/ACZMGkaVnCAamQeuT1DoaF).
Codex 0.174 reports each startup dialog (trust, hooks, update) in its own OSC 7501 record,
`id=startup/trust`, `startup/hooks` or `startup/update` (openai/codex#64384, rust-v0.174.0).

## Report

Expected: a Codex worker held by a startup dialog shows `waiting` as soon as the dialog shows,
and the question names the dialog.
Actual: the flow stays `working` for 30 s, then waits on the stall guess
`no turn began after launch: see its pane` with the pane's last rows quoted.
Steps and environment: Codex 0.174.0 on PATH, a saaio worker whose start meets a startup dialog;
macOS.

## Reproduction

Codex 0.174.0 installed in a scratch npm prefix (the installed codex, 0.172.0, left alone), scratch
`CODEX_HOME` with only `auth.json`. No prompt reached the model.

1. The raw records, from a small PTY recorder that answers DA1, CPR, OSC 10/11, XTVERSION and the
   7501 query, in a fresh git repo with a `.codex/hooks.json` (one Stop hook), Enter pressed on the
   trust dialog:

       state=blocked:app=codex:kind=permission:id=startup/trust
       state=clear:id=startup/trust
       state=blocked:app=codex:kind=permission:id=startup/hooks

   Codex's main record (no `id`) says nothing while either dialog shows. Codex 0.172.0 on the same
   trust dialog writes no OSC 7501 at all, and neither version sends the `?` query.

2. End to end: scratch `SAAIO_HOME` and `XDG_STATE_HOME`, a scratch repo trusted with
   `saaio trust`, `.codex/hooks.json` committed (saaio passes folder trust and its own hooks' trust
   with `-c`, so the repo's hook is what Codex asks about), `codex` on PATH -> 0.174.0:

       saaio start --agent codex "say hi"
       saaio server &
       saaio status --json   # every 5 s

       t+5s .. t+26s: working
       t+31s: waiting

   The waiting event the server appended:

       {"kind":"waiting","question":"no turn began after launch: see its pane\nHooks need review\n
        1 hook is new or changed.\n...› 1. Review hooks\n2. Trust all and continue\n..."}

   Every run; the server was stopped with `saaio --stop` before the dialog was answered.

## Root cause

`src/program_status.rs:237` `parse` returns None for any record with an `id` key, so
`Scanner::scan` drops `state=blocked:...:id=startup/hooks` and the server never hears of the
dialog. The id rule came in with e025552 "program_status: read OSC 7501 report bodies", meant for
Claude Code's child records (one per background task, `id=...:title=...`), which must not replace
the main record; Codex 0.174 now puts its startup dialogs in child records too, and its main record
stays silent, so `blocked_at_start` (`src/server/program_status.rs:209`) never sees a blocked
report and only `notice_stalled_starts` (`src/server/startup.rs`, 30 s `first_turn_grace`) fires.
The existing test `parse(b"state=working:id=task-1") == None` (`src/program_status.rs:587`) pins
the same branch the recorded bytes take.

## Fix

Read a record whose `id` is `startup/<dialog>` as the report of that startup dialog, kept apart
from the main record; every other `id` stays ignored.

`src/program_status.rs`:

```rust
pub enum Sequence {
    Query,
    Version,
    /// The main record's report, or None for `clear`.
    Status(Option<Report>),
    /// A startup dialog's own record (`id=startup/<dialog>`).
    Startup(Startup),
}

/// A dialog a program shows before its first turn, in its own record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Startup {
    /// What follows `startup/`: trust, hooks, update, or one saaio does not know yet.
    pub dialog: String,
    /// None for `clear`.
    pub report: Option<Report>,
}
```

`parse` keeps the `id` value; an `id` of `startup/<name>` with a non-empty name gives
`Sequence::Startup`, any other `id` None as today. The rest of the body reads as now.

`src/server/terminal.rs`: `feed` keeps a `Sequence::Startup` in `startups: Vec<Startup>`;
`pub fn startups(&mut self) -> Vec<Startup>` drains it like `statuses`.
`src/server/host.rs`: `Fed` gains `pub startups: Vec<Startup>`.
`src/server.rs`: after the statuses, `for startup in fed.startups { self.startup_dialog(&key, startup) }`.

`src/server/program_status.rs`:

```rust
/// A startup dialog's record: a blocked one before a worker's first turn waits on it, by name.
pub(super) fn startup_dialog(&mut self, key: &PaneKey, startup: Startup)
```

It never touches `PaneState::status` (the main record, which the interrupt and failed-turn checks
compare). A blocked report goes through its own check and then `wait_on_dialog`:

```rust
/// True when a startup dialog's `report` holds a worker in a harness saaio hooks before its first
/// turn (`began` false): blocked, its flow working or waiting on what the server recorded since
/// the pane opened (`waits_at_start`), such as the dialog before it.
fn dialog_at_start(report: &Report, adapter: Option<Adapter>, flow: Option<&FlowView>, began: bool, waits_at_start: bool) -> bool
```

(Changed in the build: `blocked_at_start` acts only on a working flow, but Codex shows its startup
dialogs one after another, so the hooks review arrives while the flow already waits on the trust
dialog; the recorded fixture proved it. Changed in the review: a waiting flow counts only when the server
recorded that wait since the pane opened, `PaneState::waits_at_start`, set by `wait_on_dialog` and
the stall guess, cleared when a pane opens; else a resumed worker waiting on its own question,
such as `Which approach: A or B?`, lost it to Codex's update prompt.) `wait_on_dialog` gains the dialog:
`fn wait_on_dialog(&mut self, id: FlowId, dialog: Option<&str>, need: Option<Need>, message: Option<&str>)`.
A `clear` does nothing: the next dialog's wait or the first turn's UserPromptSubmit, which appends
Working, ends the wait, as for the main record today. `fold::changes` keeps a repeated report from appending twice.

`src/server/startup.rs`:
`pub(super) fn dialog_question(dialog: Option<&str>, need: Option<Need>, message: Option<&str>) -> String`
names the dialog when there is one: `trust` -> "the folder trust dialog", `hooks` -> "the hooks
review", `update` -> "the update prompt", another name -> "the <name> dialog" (its first
`DIALOG_CHARS`, 40, characters; changed in the build from `text::truncated`, whose
"use --full" hint does not belong in a stored question); with no dialog, as today by `need`. E.g. `the hooks review holds the first
turn: answer it in its pane`.

Older Codex is untouched: a main record that says blocked still goes through `program_status`, and
a Codex that reports nothing (0.172) still gets the stall guess.

## Also affected

- `src/strategies.rs` `report` and the property tests: should generate `id=startup/*` records too.
- Claude Code's child records (`id=<task>`) stay ignored, as they must.
- No data written wrong: the stall guess's waiting events are true, only late.
- Docs: `docs/HANDOVER.md` verified facts gain the Codex 0.174 records; CHANGELOG Unreleased gets a
  Fixed line; CLAUDE.md's plan list gains this plan.

## Assumptions

- The question names known dialogs in plain words and an unknown one by its record name.
- Startup records count for any harness saaio hooks, not only Codex (the spec is shared).
- Only flows' panes act on them, as for the main record; the master is left alone.

## Open questions

1. The question text is stored in the flow's log and shown in the UI and `saaio status`:
   `the hooks review holds this worker: answer it in its pane` (and "the folder trust dialog",
   "the update prompt") - recommended: yes, this wording. Decided 2026-12-09: yes, this wording.

## Tasks

- [x] Add `reads_a_startup_dialogs_own_record` in `src/program_status.rs` tests: the three recorded
  bodies parse to `Sequence::Startup` with their dialog and report, `state=working:id=task-1`
  still None (fails today: `left: None, right: Some(Startup(..))`), then make `parse` read
  `id=startup/<dialog>`; extend `strategies.rs` and the property tests to startup records
- [x] Add a test in `src/server/tests/program_status.rs`: a Codex worker whose pane writes the
  recorded `id=startup/hooks` record waits on `the hooks review holds this worker: answer it in
  its pane` without waiting for the grace (fails today: still working), then carry `Startup`
  through `Terminal::feed`, `Fed`, `Server::startup_dialog`, `wait_on_dialog` and
  `dialog_question`; a test that a startup record leaves the pane's main status alone
- [x] HANDOVER.md verified facts, CHANGELOG Unreleased (Fixed), CLAUDE.md plan list
- [x] End-to-end: run reproduction 2 again and see `waiting` within the first 5 s with the question
  `the hooks review holds this worker: answer it in its pane`; with codex 0.172.0 on PATH the
  stall guess still comes at 30 s

## Review

Reviewed 2026-12-09 in an isolated context against this plan and CLAUDE.md.

**Fixed**

- A startup dialog's record replaced any waiting flow's question, not only a wait saaio recorded at
  start: a resumed Codex worker waiting on its own question (`Which approach: A or B?`) lost it to
  `the update prompt holds the first turn`, and after the prompt was answered the flow kept saying
  so. Shown by the server test `a_startup_dialog_of_a_resumed_worker_keeps_the_question_it_waits_on`
  (failed: 1 update wait, want 0). Now a waiting flow counts only when `PaneState::waits_at_start`
  is set (by `wait_on_dialog` or the stall guess, cleared when a pane opens). 2de4bf0
- A startup dialog's name could carry C1 control characters (U+0085) into the stored question's
  source and server.log, unlike `msg`, which rejects `char::is_control`. `parse` now drops such a
  record. 88fd0e5

**Open**

- None. Decided: a resumed worker that was working when its pane closed and then shows a startup
  dialog waited with "... holds the first turn", though it was not its first turn. The user chose
  the neutral wording for every dialog at start: `the hooks review holds this worker: answer it in
  its pane`.

**Where to look**

1. `src/server/program_status.rs` `startup_dialog` -> `dialog_at_start` -> `wait_on_dialog`: which
   flows a startup record may move to waiting, and `waits_at_start`.
2. `src/program_status.rs` `parse`: which `id` records are read and which stay ignored (Claude
   Code's per-task records).
3. `src/server/startup.rs` `dialog_question`: the stored wording for each dialog.

Routine, skim: `terminal.rs`/`host.rs`/`server.rs` plumbing of `Startup`, `strategies.rs`, docs.

**Checks**

`cargo test --all-features` and `cargo clippy --all-targets --all-features -- -D warnings` pass at
88fd0e5. The security review (`/security-review`) ran: no findings; its one hardening note is the
second fix above. The fixes were reviewed again by a fresh agent: no problems found.

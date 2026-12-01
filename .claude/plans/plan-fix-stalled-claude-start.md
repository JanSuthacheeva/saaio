# Fix: a Claude Code worker whose first turn never begins shows RUNNING forever

Report: finding 2 of the onboarding research (https://claude.ai/artifact/LmNbWC6mM23kkrTSPKduCe,
`saaio status onboarding --full`): a Claude Code worker whose first turn never begins - an
unknown slash command, the folder-trust question, a login screen - shows `working` / RUNNING /
`starting` forever and the master is never woken. Codex workers already turn `waiting` after
30 s with no first turn (`src/server/startup.rs`).

## Report

Expected: a Claude Code worker with no first turn 30 s after launch becomes `waiting` (NEEDS
YOU) with what its pane shows, and the master is woken, as a Codex worker does. A `blocked`
OSC 7501 report before the first turn (PR #130, #132) makes it `waiting` at once.
Actual: the flow stays `working` with the spinner and `starting` for as long as one watches
(5+ minutes in the research); the master hears nothing.
Steps and environment: saaio 0.3.1, Claude Code 2.1.332, macOS. `saaio start` in a repository
whose worktree Claude Code does not trust yet, or with a first prompt naming a skill the person
does not have.

The start-time skill check is out of scope: flow/skill-fallback fixes the missing-skill case.
This fix is the general net under it.

## Reproduction

Scratch store and shared folder, a fresh repository in the scratchpad, this branch's debug
binary (`sa` wraps it: `env -u CLAUDECODE -u CODEX_THREAD_ID -u SAAIO_FLOW_ID -u SAAIO_MASTER
-u SAAIO_PROOF SAAIO_HOME=$S/home XDG_STATE_HOME=$S/home/state SAAIO_CONFIG=$S/config.toml
target/debug/saaio "$@"`), the UI in a private tmux server (`tmux -L stallrepro`).

Trust question:

    cd $S/repo && sa start "add a hello script"
    tmux -L stallrepro new-session -d -x 160 -y 45 -c $S/repo "$S/sa"
    # after 60 s:
    sa status
    #   add-a-hello-script,feature,working,"","",59s,"",""
    # the sidebar: RUNNING 1 / ◐ add-a-hello-script ... starting
    # the pane:
    #   Quick safety check: Is this a project you created or one you trust? ...
    #   ❯ No, exit
    #     Yes, I trust this folder

Unknown slash command (`$S/config.toml`: `[kinds.probe]` with
`prompt = "/nosuchcommand {request}"`, worktree folder already trusted):

    sa start --kind probe "unknown command case"
    # after 45 s, sa status unknown-command-case: state: working
    # the pane:
    #   ⏺ Unknown command: /nosuchcommand
    #   ⏺ Args from unknown skill: unknown command case
    #   ❯
    # waits/: <id>.agent <id>.key <id>.pid - no busy file: no hook ran

The flow's log holds only `started` and the two `workspace` events in both cases. Fails every
run.

What Claude Code 2.1.332 reported (a temporary log line in `Server::program_status`, removed):

| Pane | Reports in order |
| --- | --- |
| trust question | `blocked kind=permission msg="trust this folder"` |
| normal start after "Yes" | (cleared), `idle`, `working`, `done` |
| unknown slash command | `idle`, `working`, `idle` |

So `blocked` marks the trust question at once, but `working` is no proof of a turn: an unknown
command reports it too. Only the UserPromptSubmit hook (busy file `turn`) proves a turn began.

## Root cause

`src/server/startup.rs:117` `stalled()` requires `adapter == Some(Adapter::Codex)` and takes
`flow.session.is_none()` as "no turn yet"; `src/server/program_status.rs:209`
`blocked_at_start()` has the same two conditions. Claude Code never records a `session` event
(its session is the flow id), so the session check cannot tell its turns apart, and the adapter
check drops every Claude Code worker before that. Both came in by design:
`plan-flow-codex-startup.md` Assumptions, "Codex only. Claude Code reports no session of its own,
so it gives no signal, and it starts without dialogs today" (043f27f "server: recognize stalled
Codex starts", e5495be "server: block a failed turn and wait on a dialog before Codex's first
turn"). The last half is no longer true: Claude Code 2.1.332 asks for folder trust in every new
worktree and drops an unknown first command without a turn.

Proven by the reproduction: the trust question's `blocked` report reached
`Server::program_status` for the flow's key and appended nothing, and neither pane got a
Waiting after 30 s while `notice_stalled_starts` ran every 500 ms.

## Fix

The signal "a turn began" moves from the log's session to what every adapter already writes:
the busy file, which `saaio hook` sets to `turn` on UserPromptSubmit (and PreCompact) for Claude
Code and Codex alike.

- `PaneState` (`server/pane_state.rs`) gets `began: bool`: a turn began in this pane since it
  opened. `open_pane` sets it false.
- `Server::turn_began(&mut self, key: &PaneKey) -> bool` (`server/startup.rs`): true when
  `began` is set; else reads `store.busy(&waiter_of(key))`, and on `Busy::Turn` sets `began` and
  returns true.
- `stalled(flow: &FlowView, adapter: Option<Adapter>, status: Option<&PaneStatus>, began: bool,
  opened_at: Option<Instant>, now: Instant, grace: Duration) -> bool`: `adapter.is_some()` (a
  harness saaio hooks; an agent without an adapter never reports a turn), running, not plain,
  working, `!began`, open for `grace`. The `flow.session.is_none()` check goes: `began` replaces
  it for both harnesses.
- `notice_stalled_starts` calls `turn_began` for each flow pane first, then, for each flow
  `stalled` picks, folds the flow again from its log (`flow_now`, moved from
  `program_status.rs` to `server.rs` or kept `pub(super)`) and appends only when it still says
  working: `saaio hook` writes a turn's events before it marks busy, so reading busy before the
  log never misses a Stop that landed after the board refreshed. The Waiting's question is
  `stall_question(tail: Option<&str>) -> String`: `STALLED_START`, and when the pane shows
  anything, a newline and `host.output_tail(key, STALL_LINES, STALL_CHARS)`.
- `STALLED_START` becomes `"no turn began after launch: see its pane"`: an unknown command has no
  dialog to answer. `STALL_LINES` 12, `STALL_CHARS` 800: Claude Code's prompt box and status line
  fill the last four rows, the useful line ("Unknown command: /nosuchcommand") sits above them.
- `Terminal::output_tail` (`server/terminal.rs`) skips a rule row (`is_rule`): one that starts and
  ends with a rule character (`─ ━ ═ -`) made mostly of them, so the prompt box's borders, the top
  one with the session's name in it, do not eat the tail. The exit blocker,
  which reads the same tail, gains from it too.
- `blocked_at_start(before, after, adapter: Option<Adapter>, flow: Option<&FlowView>, began:
  bool) -> bool`: `adapter.is_some()` in place of `== Codex`, `!began` in place of
  `flow.session.is_none()`. `program_status` passes `self.turn_began(key)`, so a permission dialog
  inside the first turn (busy `turn`, its own PermissionRequest hook records it) never doubles up.
- `dialog_question(need: Option<Need>, message: Option<&str>) -> String` (was `&'static str`):
  the report's `msg` in brackets after the dialog's kind when there is one, e.g. `a permission
  dialog holds the first turn (trust this folder): answer it in its pane`. `wait_on_dialog` takes
  the message along.

A Waiting wakes the master already (`wake::changed_flows` counts `waiting`), and the sidebar and
board show it under NEEDS YOU; nothing changes there.

## Also affected

- Codex workers follow the same rule now: a resumed Codex flow left `working` (server stopped
  mid-turn) whose pane starts no turn in 30 s becomes waiting too, as a Claude Code one does.
  Today it stays working forever, the same bug.
- Seen while reproducing, not fixed here: a Claude Code worker stopped by `saaio --stop` while on
  its trust question is resumed by the next server (`window` is set), Claude Code asks for trust
  again, and after "Yes" exits with `No conversation found with session ID: <id>`. The trust
  question takes longer than `RESUME_GRACE` (5 s), so the server blocks the flow instead of
  starting it fresh. Same family as research fix 4 (the master); recommended as its own flow.
- No data was written wrong: a stalled flow's log simply lacks an event.

## Assumptions

- `began` is in memory only. A server restart resets it, which is right: a reopened pane is a new
  process, and `open_pane` already forgets the busy mark.
- A first turn shorter than one 500 ms tick is never seen as `began`; it ends with Stop, so the
  flow is no longer working and never stalls. Only an `Edited` from a background subagent after
  such a turn could put it back to working unseen; not worth a durable marker.
- `saaio report <flow> working` by hand on an idle, never-turned pane stalls it after 30 s with
  the pane's text, which describes that pane correctly.
- `first_turn_grace` stays 30 s for Claude Code; its doc comment in `timing.rs` drops "Codex".
- Tests: unit tests beside `stalled`, `blocked_at_start`, `dialog_question`, `output_tail`; the
  end-to-end server tests in `server/tests.rs` (stall) and `server/tests/program_status.rs`
  (blocked report), with shell scripts standing in for Claude Code.

## Decisions

Approved 2026-11-27:

1. Codex follows the busy-mark rule too, so a resumed Codex flow left working with no new turn
   stalls after 30 s.
2. `STALLED_START` becomes `no turn began after launch: see its pane`; the troubleshooting rows
   follow.
3. The resume of a worker stopped on its trust question (`No conversation found`) gets its own
   flow; not fixed here.

## Tasks

- [x] Add `a_claude_code_worker_that_never_starts_a_turn_waits_once_with_its_screen` in
  `src/server/tests.rs`: a fake agent with `adapter: Some(Adapter::ClaudeCode)` that prints
  `Unknown command: /nosuchcommand`, a prompt box (`─` rows around `❯`) and two status lines, then
  `exec cat`; with `quick()` timing, expect exactly one Waiting whose question starts with
  `STALLED_START` and contains `Unknown command: /nosuchcommand` (fails today with `the start
  never stalled` after 30 s). Rename the Codex test's expectations to `starts_with`. Then add
  `PaneState::began`, `Server::turn_began`, the new `stalled` signature with its unit tests (a
  Claude Code worker stalls; `began` never stalls; an agent without adapter never stalls),
  `stall_question`, the re-fold before the append, and the rule-row skip in
  `Terminal::output_tail` with its unit test
- [x] Add `a_trust_question_before_a_claude_code_workers_first_turn_waits_at_once` in
  `src/server/tests/program_status.rs`: a fake agent with the Claude Code adapter printing
  `\033]7501;state=blocked:app=claude-code:kind=permission:msg=<base64 "trust this folder">` and
  then `exec cat`; expect one Waiting `a permission dialog holds the first turn (trust this
  folder): answer it in its pane` well before the grace, and no stall after it (fails today with
  `the dialog never waited`). Then generalize `blocked_at_start` (unit tests: Claude Code waits;
  `began` never waits; no adapter never waits) and `dialog_question(need, message)`
- [x] Add `a_turn_that_began_never_stalls` in `src/server/tests.rs`: a fake Claude Code agent;
  the test sets the flow's busy mark to `Busy::Turn` right after the pane opens and back to
  `Busy::Idle` with the flow still working past the grace; expect no Waiting
- [x] Docs: `docs/HANDOVER.md` D1 and the Codex-pane note (both harnesses, the busy mark as the
  signal, the pane's text), `docs/flows.md` (the dialog row and the 30 s line name Claude Code
  too), `docs/troubleshooting.md` (the two rows say "a flow", the new `see its pane` text),
  `ROADMAP.md` screen-reading row (a Claude Code login is caught by the 30 s guess too),
  `CHANGELOG.md` Unreleased Fixed (a Claude Code worker stuck before its first turn - an unknown
  command, the trust question, a login - turns `waiting` with what its pane shows and wakes the
  master), `timing.rs` doc comment, CLAUDE.md (`startup.rs` and `program_status.rs`
  descriptions, this plan in the plan list)
- [x] Review item 1 (decided 2026-12-01: keep): the CHANGELOG line says a worker resumed after a
  server restart mid-turn, which starts no turn, turns `waiting` after 30 s too
- [x] Review item 3 (decided 2026-12-01: fix): `a_turn_that_began_never_stalls` holds
  `Busy::Turn` past the grace (`grace + WATCH_EVERY * 2`, asserting no stall), then sets it idle
  and asserts no stall for another grace
- [x] End-to-end: run the reproduction again (both cases, scratch store, then `sa --stop`) and
  see the trust-question flow `waiting` within a second with `a permission dialog holds the first
  turn (trust this folder): answer it in its pane`, the unknown-command flow `waiting` about 30 s
  after launch with `no turn began after launch: see its pane` and `Unknown command:
  /nosuchcommand` in `sa status unknown-command-case`, both under NEEDS YOU in the sidebar; and a
  normal worker (trusted folder, a plain prompt) never stalls

## Review

Reviewed 2026-11-27 in an isolated context, `main...92a88c3`.

### Fixed

Nothing. No finding could be proven against the plan or the code.

### Open

- **A resumed Claude Code worker left working now waits after 30 s.** `stalled` has no notion of a
  resume. A Claude Code flow left `working` by `saaio --stop` or `saaio update` mid-turn reopens
  with `--resume`, starts no turn, and after 30 s turns `waiting` with "no turn began after
  launch: see its pane". Every such worker also wakes the master. The plan approves this for Codex
  (Decision 1) and calls it the same bug, but it names only Codex. Recommendation: keep the
  behaviour, since the worker really is idle, and add it to the CHANGELOG line, because a person
  sees it after every restart.
- **A first turn that begins on the very tick that stalls it.** `notice_stalled_starts` reads the
  busy mark and then the log. If UserPromptSubmit lands between the two reads, the log still says
  `working` from the start, and the Waiting is appended while the turn runs. The window is a few
  milliseconds, at exactly 30 s after launch. Codex had the same window before. Not proven.
  Recommendation: accept it. The turn's next `Working` event (its next prompt) corrects it.
- **`a_turn_that_began_never_stalls` guesses a timing.** It holds `Busy::Turn` for
  `WATCH_EVERY * 3` and assumes the server ticks within that time. A server loop delayed more
  than 1.5 s would fail the test spuriously. CLAUDE.md allows a fixed sleep only to assert that
  nothing happens. It has not been seen to flake. Recommendation: hold the mark past the grace
  (`grace + WATCH_EVERY * 2`, where the sleep asserts that no stall happens), then set it to idle.
  That makes the guess far safer.

Decided 2026-12-01: item 1 kept and named in the CHANGELOG, item 2 accepted as is, item 3 fixed.

### Where to look

1. `src/server/startup.rs`, from `turn_began` to `notice_stalled_starts` to `stalled`: the busy
   mark replaces `flow.session` as the sign that a turn began. Check the order (the busy mark
   first, then the re-fold before the append) and the resume case above.
2. `src/server/program_status.rs`, `blocked_at_start` and the `turn_began` call in
   `program_status`. A permission dialog inside the first turn must not wait twice: busy is `turn`
   there.
3. `src/server/terminal.rs`, `is_rule`. It changes `output_tail` for the exit blocker too. A
   Markdown `---` line or a row of dashes in the pane is dropped from both quotes.

Routine, can be skimmed: the docs, the test renames and `dialog_question`'s message.

### Checks

`cargo test --all-features`, clippy (`-D warnings`) and `cargo fmt --check` passed at 92a88c3,
as reported, and no code changed in this review. `/security-review` ran on `main...HEAD` with no
findings. The pane text it quotes is emulator cells, capped at 12 rows and 800 characters, and
the report's `msg` is checked by `program_status::parse`.

### Follow-up review

Reviewed 2026-12-01 in an isolated context, `b2c329c..7acefc8` (the commits that build the
decisions above).

- **Fixed** - nothing. No finding could be proven.
- **Item 1** - the CHANGELOG line is right for both harnesses. On main a resumed Codex worker
  never stalled: `stalled` read `flow.session`, which a resumed flow already had. The busy mark is
  now latched per pane (`began`), and a reopened pane starts unlatched, so a resumed worker of
  either harness that starts no turn waits after 30 s. `saaio update` does not stop the servers
  itself; "when the server stopped, such as for `saaio update`" still reads correctly, since
  install.md has the person stop it after an update.
- **Item 3** - `a_turn_that_began_never_stalls` now holds `Busy::Turn` past the grace and asserts
  no stall there, so both sleeps only assert that nothing happens. It still fails without the
  `began` latch: after the mark goes idle, past the grace and unlatched, the next tick would stall
  the flow.
- **Open** - nothing new. Item 2 stays accepted as decided.
- **Where to look** - unchanged from the first review; the follow-up commits are a test and a
  CHANGELOG line and can be skimmed.
- **Checks** - `cargo test --all-features`, clippy (`-D warnings`) and `cargo fmt --check` passed
  at 008991f, as reported; the later commits change only this plan, and no code changed in this
  review. `/security-review` was not run again: the follow-up diff is a test and a CHANGELOG line,
  and it ran on `main...HEAD` in the first review with no findings.

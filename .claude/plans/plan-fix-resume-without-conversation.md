# Fix: a Claude Code worker stopped before its first turn resumes a conversation that never was

Report: a Claude Code worker stopped by `saaio --stop` while it shows its folder-trust question
(before its first turn) is resumed by the next server, since its workspace window is set. Claude
Code asks for trust again, and after Yes exits with `No conversation found with session ID: <id>`.
The trust question takes longer than `RESUME_GRACE` (5 s), so the server blocks the flow instead of
starting it fresh. Seen while reproducing PR #134 (Also affected in
`plan-fix-stalled-claude-start.md` on flow/stalled-start). Same family as fix 4 of the onboarding
research (https://claude.ai/artifact/LmNbWC6mM23kkrTSPKduCe): the master's `C-space r` after
declining trust fails the same way once.

## Report

Expected: a worker that never began a turn starts fresh (its first command with its first prompt),
not with `--resume`.
Actual: the next server opens it with `claude ... --resume <flow id>`; after the trust question
Claude Code exits 1 with `No conversation found`, and the flow is `blocked` with `agent exited
(code 1)`.
Steps and environment: saaio 0.3.1 main (441e85d), Claude Code 2.1.332 in the report, 2.1.339
here, macOS.

## Reproduction

Scratch store and shared folder, a fresh repository in the scratchpad, this branch's debug binary
(`sa` wraps it: `env -u CLAUDECODE -u CODEX_THREAD_ID -u SAAIO_FLOW_ID -u SAAIO_MASTER -u
SAAIO_PROOF SAAIO_HOME=$S/home XDG_STATE_HOME=$S/home/state SAAIO_CONFIG=$S/config.toml
target/debug/saaio "$@"`), the UI in a private tmux server (`tmux -L resumerepro`), a new worktree
Claude Code has not trusted.

    cd $S/repo && sa start "add a hello script"
    tmux -L resumerepro new-session -d -x 160 -y 45 -c $S/repo "$S/sa"
    # C-space 1: the worker shows "Quick safety check ... ❯ No, exit / Yes, I trust this folder"
    # its log: started, workspace (window null), workspace (window "saaio-ui")
    tmux -L resumerepro kill-server; sa --stop
    tmux -L resumerepro new-session -d -x 160 -y 45 -c $S/repo "$S/sa"
    ps -o command= -p <worker pid>
    #   claude --settings {...} -n add-a-hello-script --resume 2d3800d0-...
    # the trust question again; Down, Enter:
    #   No conversation found with session ID: 2d3800d0-4b8c-4349-84a0-970c5e80833c
    #   ╭─ exited ── The session ended with code 1. ──╮
    sa status add-a-hello-script
    #   state: blocked
    #   blocker: "agent exited (code 1)\nNo conversation found with session ID: ..."

Fails every run. No transcript `~/.claude/projects/*/2d3800d0-....jsonl` exists, nor one for the
master's session in master.json, which also never got a message.

## Root cause

`src/launch/pane.rs:110` `worker_spec` decides to resume from `space.window.is_some()` alone for an
agent that names its own session (Claude Code: `--session-id {id}`, `--resume {id}`).
`Server::open_worker` (`src/server/panes.rs:207`) sets `window` to HOSTED before the agent starts, on
purpose, so a server that dies right after a start resumes the worker. But Claude Code keeps a
conversation only once its first message is sent: a session stopped before that - on the trust
question, a login screen, any dialog - has nothing to resume. `window` means "an agent ran", not "a
conversation exists". The same holds for the master: `MasterRecord::spec`
(`src/server/master.rs:103`) resumes whenever master.json exists and the agent names its session.

The only net is `RESUME_GRACE` (`src/server.rs:73`, 71a4f0d "server: start the master fresh when
its session cannot be resumed", extended to workers later): an exit within 5 s of a resume reopens
fresh. A trust question a person answers takes longer, so the exit counts as the agent's own and
`notice_exited_worker` blocks the flow.

Proven by experiment with Claude Code 2.1.339: `claude --model haiku --session-id <id>` in a trusted
folder, idle at its prompt for 8 s, wrote no `projects/*/<id>.jsonl`; after typing `say ok` the
file existed. The reproduction's worker and master, which never got a message, have none; Claude
Code's `--resume <id>` fails exactly when that file is missing.

Codex is not affected: `worker_spec` resumes a Codex worker only by the session its hooks recorded
at its first turn, and starts it again without one (5f77edc "launch: resume by the session the
harness picked").

## Fix

Ask Claude Code's own record: resume a Claude Code session only when its transcript exists, which
is exactly what `--resume` needs. This also covers flows from before the fix, with no log change.

- New `src/adapter/transcript.rs` (where a harness keeps a session's transcript):
  - `pub fn claude_code(claude_home: &Path, session: SessionId) -> Option<PathBuf>`: moved from
    `ui/peek/claude.rs` `transcript` unchanged (`<claude home>/projects/*/<id>.jsonl`); the peek
    calls it from here, its test moves with it.
  - `pub fn claude_code_kept(claude_home: &Path, session: SessionId) -> bool`: the transcript is
    found, or the projects folder cannot be read for a reason other than NotFound (then resume as
    today; the `RESUME_GRACE` net stays).
- `Adapter::conversation(self, claude_home: &Path, session: SessionId) -> bool` (`adapter.rs`):
  whether the harness keeps a conversation to resume. Claude Code: `transcript::claude_code_kept`.
  Codex: true (its recorded session decides, as today).
- `ServerPaths` gets `claude_home: PathBuf` (`Env::claude_home()`, set in
  `cli/commands/server.rs`). `Server::conversation(&self, adapter: Option<Adapter>, session:
  SessionId) -> bool` (`server/panes.rs`): `adapter.map_or(true, |adapter|
  adapter.conversation(&self.claude_home, session))`; an agent without an adapter resumes as today.
- `pane::worker_spec(flow, agent, env, trusted: bool, conversation: bool) -> Option<PaneSpec>`:
  `resumes = space.window.is_some() && (session.is_some() || !names_session(agent)) &&
  conversation`. `reopen_worker` and `open_fresh` (which already clears `window`) pass
  `self.conversation(agent.adapter, pane::resume_session(&flow))`; `pane::resume_session(flow) ->
  SessionId` is `flow.session`'s id, else the flow's own (`SessionId::from(flow.id)`).
  `reconcile::reconcile`, which opens every worker a new server finds, gets `conversation: &dyn
  Fn(Option<Adapter>, SessionId) -> bool` beside `trusted`, and `refresh` passes
  `Server::conversation`.
- `PaneSpec` gets `resumes: bool`, set by `worker_spec` and `MasterRecord::spec`.
  `open_worker` sets `resumed` (the `RESUME_GRACE` clock) from `spec.resumes` instead of
  `space.window.is_some()`, and `open_master` from `spec.resumes` instead of `start ==
  Start::Resume`, so a fresh start is never retried as a failed resume. `open_worker` still
  records HOSTED before the start.
- `MasterRecord::spec(start, agent, env, instructions, session, conversation: bool)`: `Start::Resume
  if (session.is_none() && names_session(agent)) || !conversation => Start::Fresh`. `open_master`
  passes `self.conversation(agent.adapter, session.unwrap_or(record.session))`, so a master that
  never got a message starts fresh on the next server and on its first `C-space r`.

Fixing it in `worker_spec` and `MasterRecord::spec`, where the resume is chosen, not in the exit
handling: a longer `RESUME_GRACE` would still guess, and would also restart sessions that really
ended.

## Also affected

- The master (research fix 4): same mistake in `MasterRecord::spec`; included above (decision 1).
- A plain Claude Code session (`saaio start --plain`) goes through `worker_spec` too and is fixed
  with it.
- Codex workers and masters: none found, they resume only by a recorded session.
- Data: none written wrong. A flow already blocked by this recovers today with `C-space r` (the
  second resume fails within the grace and starts fresh).

## Assumptions

- The transcript is searched in any project folder, as the peek does, not only the worktree's
  dashed path: a moved worktree or a changed dashing rule still finds it.
- An unreadable projects folder (other than missing) counts as a kept conversation, so an I/O
  hiccup never throws away a real one.
- `claude_home` is the server's `$CLAUDE_CONFIG_DIR` or `~/.claude`. An agent whose command points
  Claude Code elsewhere finds no transcript there and starts fresh; Claude Code refuses the session
  id it already used, and that failure within `RESUME_GRACE` resumes it after all (decision 2).
- Tests: the regression tests are server tests over a real socket in `src/server/tests.rs`, with a
  fake agent written by `fixtures::executable` that has `adapter: Some(Adapter::ClaudeCode)`,
  ignores the wiring arguments and touches `resumed` when its arguments hold `--resume`, else
  `fresh`, then `exec cat`; `ServerPaths.claude_home` is a folder in the test's TempDir. Unit
  tests for `claude_code_kept` beside the moved transcript test, and for `worker_spec` and
  `MasterRecord::spec` with `conversation: false`.
- CHANGELOG `## [Unreleased]` Fixed: "A worker or the master stopped before its first message, for
  example on Claude Code's folder-trust question, starts fresh instead of failing with `No
  conversation found`." docs/ui.md "After a crash or a reboot" gains: a session that never got a
  message starts fresh.

## Decisions

Approved 2026-12-08:

1. The master's resume (research fix 4) is fixed in the same change.
2. Review item 1 (an agent whose Claude Code keeps its transcripts outside the server's Claude
   home, `env CLAUDE_CONFIG_DIR=... claude`): covered in this change. A start that would have
   resumed but went fresh because no transcript was found is armed like a resume; when it exits
   with a failure within `RESUME_GRACE` (Claude Code: `Session ID ... is already in use`), the
   server opens it once more as a resume. That resume is not armed, so a second failure blocks
   the flow instead of going back and forth.
3. Second review, open items 1 (a refused fresh start whose resume fails too shows the resume's
   output as the blocker) and 2 (a "No, exit" within the grace asks the trust question once more):
   accepted.
4. Second review, open item 3 (the fixed grace makes the server tests fail under heavy load):
   fixed in this branch. `RESUME_GRACE` becomes `Timing.resume_grace` (5 s by default); the
   tests' `quick()` sets 30 s, as long as their patience.

## Tasks

- [x] Add `ServerPaths.claude_home` (set in `cli/commands/server.rs` and the test harness), then
  `a_claude_code_worker_with_no_conversation_starts_fresh` in `src/server/tests.rs`: a flow with
  window HOSTED, no transcript in `claude_home`; fails today with `the worker never started fresh`
  (it touched `resumed`). Then add `transcript.rs` (moving the peek's `transcript`),
  `Adapter::conversation`, `Server::conversation`, the `conversation` parameter of `worker_spec`
  and `PaneSpec.resumes`, used by `open_worker`
- [x] Add `a_claude_code_worker_with_a_transcript_resumes` in `src/server/tests.rs` (a
  `projects/-x/<flow id>.jsonl` in `claude_home`: touches `resumed`), and unit tests for
  `claude_code_kept` (found, missing folder, missing file) and `worker_spec` with `conversation:
  false`
- [x] Add `starts_a_claude_code_master_fresh_when_it_kept_no_conversation` in
  `src/server/tests.rs` (master.json present, no transcript; fails today: the master touches
  `resumed`), then the `conversation` parameter of `MasterRecord::spec` and `open_master` using
  `spec.resumes`
- [x] CHANGELOG Unreleased Fixed line and the docs/ui.md sentence; update CLAUDE.md's adapter
  entry for `transcript.rs`
- [x] Add `a_claude_code_worker_fresh_for_want_of_a_transcript_resumes_when_refused` and
  `a_claude_code_master_fresh_for_want_of_a_transcript_resumes_when_refused` in
  `src/server/tests.rs`: a fake Claude Code whose first command exits 1 at once and whose resume
  touches `resumed`, no transcript; fail today (the worker is blocked, the master stays exited).
  Then `PaneSpec.unresumed: bool` (would resume, went fresh for want of a conversation, has a
  resume template), set by `worker_spec` and `MasterRecord::spec`; `PaneState.unresumed:
  Option<Instant>`, armed by `open_worker` and `open_master`; on an exit with a failure within
  `RESUME_GRACE` of it, `Server::open_resumed(key)`: a worker through `worker_spec(..,
  conversation: true)`, the master through `open_master_as(Start::Resume, true)`, neither armed.
  Unit tests for `unresumed` in `worker_spec` and `MasterRecord::spec`; correct the Assumptions
  line on `claude_home`
- [x] Move `RESUME_GRACE` (`src/server.rs`) into `Timing` as `resume_grace` (default 5 s, in
  `waits_seconds_by_default`); the `Exited` handler reads `self.timing.resume_grace`; `quick()` in
  `src/server/tests.rs` sets 30 s (`PATIENCE`). Proof: the server tests pass. A CPU load of 24
  `yes` processes on 8 cores did not fail the grace tests before the change (the review's failure
  came at a load average near 80 with builds running), so no red run shows it; the tests now
  measure against their own 30 s, not saaio's 5 s
- [ ] End-to-end: run the reproduction again and see the reopened worker's command line without
  `--resume` (`-n add-a-hello-script` then the `/design-code` first prompt), and after "Yes" the
  worker begins its first turn instead of `No conversation found`; `sa status` says `working`, not
  `blocked`. Then, in a new scratch repository, answer the master's trust question with "No, exit" and press
  `C-space r`: after "Yes" the master is an empty prompt, not `No conversation found`. End with
  `sa --stop`

## Review

Reviewed 2026-12-08 in an isolated context against `main` (merge base 441e85d), commits e9b7e05..f06b7e1.

**Fixed** - nothing. Every task matches the plan: `transcript.rs`, `Adapter::conversation`,
`Server::conversation`, the `conversation` parameter of `worker_spec`, `reconcile` and
`MasterRecord::spec`, `PaneSpec.resumes` arming `RESUME_GRACE` in `open_worker` and `open_master`,
the three server regression tests, the unit tests, CHANGELOG, docs/ui.md and CLAUDE.md.

**Open**

- A Claude Code agent whose transcripts live outside the server's Claude home (an agent command
  that sets its own `CLAUDE_CONFIG_DIR`, for example `env CLAUDE_CONFIG_DIR=... claude`) now
  never resumes: the server's `~/.claude/projects` exists and lacks the transcript, so the worker
  starts fresh with `--session-id <flow id>` and its first prompt. Claude Code refuses that at
  once (`Error: Session ID ... is already in use.`, exit 1, checked with 2.1.339), and since the
  spec no longer counts as a resume there is no `RESUME_GRACE` retry, so the flow is blocked.
  Before this branch it resumed. The plan's assumption that such an agent "falls back to
  `RESUME_GRACE`" does not hold. Recommendation: accept for now (the built-in agents inherit the
  server's environment, so only a custom agent is affected) and add a roadmap or docs note; if it
  should be covered, arm the grace also for a start that was downgraded from a resume, retrying
  it as a resume when it exits at once.
- Minor: `claude_code_kept` reads the projects folder twice (once for the error kind, once in
  `claude_code`). Harmless; leave.

**Where to look**

1. `src/launch/pane.rs` `worker_spec` and `resume_session`: the one line that now ands in
   `conversation`, and that the session checked is the one `--resume` would get.
2. `src/server/panes.rs` `open_worker` and `open_master`: `resumed` (the grace clock) now follows
   `spec.resumes`, so a fresh start is never retried; `open_worker` still records HOSTED first.
3. `src/adapter/transcript.rs` `claude_code_kept`: which errors count as a kept conversation.

Routine, skim: the `true, true` argument churn in tests, `reconcile.rs` passing the closure
through, the peek's move of `transcript`, the docs.

**Checks** - tests and clippy passed at 3640175 (told, not rerun: only docs, CHANGELOG.md,
CLAUDE.md and the plan changed since); the docs link check passed at 529692e. Claude Code's
`/security-review` ran on `main...HEAD` in a parallel agent: no findings.

### Second review

Reviewed 2026-12-08 in an isolated context against `main`, the whole branch with focus on the
decision 2 task (9f79d6a..20311f4).

**Fixed**

- A worker closed on purpose (`saaio remove`, `saaio clear`, reconcile) within `RESUME_GRACE` of
  a resume, or of a fresh start in place of one, exited by SIGHUP, counted as a failed start and
  was opened again, so `close_flow` timed out (`Closing::TimedOut`, the remove printing the pane
  as `timed out`). Proven by two server tests that failed with `TimedOut`. The resume half was
  already on `main`; decision 2 added the second. The retry now runs only when the pane was not
  closed (`host.status` is None after `exited`). 435a240, with a CHANGELOG Fixed line.
- Tests only: a fresh start refused, then its resume refused, ends there (worker blocked once,
  master stays exited), and the master's retry really resumes (`fresh`, then `resume`); the
  master test fails without `assumed` in `open_master_as`. 3261f88.

The production fix was reviewed again by a fresh agent: no findings.

**Open**

- When the fresh start fails at once for a reason of its own (not a used session id), the resume
  runs and fails too, and the worker's blocker shows the resume's output (`No conversation
  found`), not the first error. Recommendation: accept; the first error is in the pane only
  briefly, but the case needs a Claude Code that exits within 5 s of starting.
- A person who answers Claude Code's trust question with "No, exit" within 5 s of a fresh start in
  place of a resume gets the question once more (now as a resume). Not proven (needs the real
  exit code); harmless, the second "No" ends it. Recommendation: accept.
- `RESUME_GRACE` is a fixed 5 s constant, not part of `Timing`, so the retry tests depend on a
  start exiting within 5 s. Under a load average near 80 (other worktrees building) a server test
  run failed `..._resumes_when_refused` and two unrelated tests; reruns at normal load passed
  three times. Recommendation: a follow-up that moves the grace into `Timing`, so tests can give
  it a generous value.

**Where to look**

1. `src/server.rs` `HostEvent::Exited`: the two retries and the new `closed` guard.
2. `src/server/panes.rs` `open_master_as` and `open_resumed`: neither arms a retry, so a refused
   resume ends there; `assumed` skips the transcript check.
3. `src/launch/pane.rs` `worker_spec` and `src/server/master.rs` `spec`: `unresumed` only when a
   resume was wanted, no conversation was found and a resume template exists.

Routine, skim: `arm`, `PaneState.unresumed`, the `unresumed: false` churn in host tests.

**Checks** - `cargo test --all-features` and clippy passed at 3261f88. Claude Code's
`/security-review` ran on `main...HEAD` in a parallel agent: no findings. No new end-to-end run:
the fix is covered over a real socket by `client::close_flow`, the call `saaio remove` makes.

### Third review

Reviewed 2026-12-08 in an isolated context against `main`, the whole branch with focus on
decisions 3 and 4 (41aaafc..56a737b: `RESUME_GRACE` moved into `Timing.resume_grace`).

**Fixed**

- CLAUDE.md's `timing.rs` entry listed what `Timing` holds without the new grace. dce132f.

Nothing else: the `Exited` handler reads `self.timing.resume_grace` with the same `closed` and
exit-code guards; the default stays 5 s (pinned by `waits_seconds_by_default`); every other
`Timing` literal in the tests spreads `..quick()`, so all server tests get the 30 s grace; no
`RESUME_GRACE` is left in code or docs outside this plan's history. No test relies on a resumed
start failing after the grace, so the longer test grace hides nothing. `cargo fmt --check` passes.

**Open**

- The end-to-end task is unticked again (41aaafc reset it for decision 4). The change keeps the
  default and only renames where it lives, so the earlier run (20311f4) still describes the
  behaviour. Recommendation: tick it with a note that 20311f4's run stands, or rerun it once
  before the merge request if a fresh proof is wanted.
- Decision 4's proof has no red run: the plan says so honestly. Recommendation: accept; the tests
  now measure against their own patience by construction.

**Where to look**

1. `src/server.rs` `HostEvent::Exited`: the grace now comes from `self.timing`.
2. `src/server/tests.rs` `quick()`: `resume_grace: PATIENCE`, which every server test inherits.

Routine, skim: `timing.rs`'s field and default, the doc comments naming `Timing::resume_grace`.

**Checks** - `cargo test --all-features` and clippy passed at 56a737b (told, not rerun: only
CLAUDE.md and this plan changed since). Claude Code's `/security-review` ran on
`4220f63..56a737b` in a parallel agent: no findings. The fixes were documentation only, so no
second review of them was needed.

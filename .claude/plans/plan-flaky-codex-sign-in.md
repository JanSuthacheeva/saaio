# Fix: the sign-in and trust start tests flake on a loaded Mac

Report: `server::tests::program_status::a_sign_in_before_a_codex_workers_first_turn_waits_at_once_and_never_stalls`
failed once in local runs on macOS (flow flaky-log-rotation, loops of the full suite three at a
time). It came in with PR #134 (stalled-start). Find the real cause, test timing or a race in
`src/server/startup.rs` / `program_status.rs`, and fix it; a test waits with a 30 s limit, never a
guessing sleep.

## Report

Expected: the test passes on every run, however loaded the machine.
Actual: it fails with `the sign-in never waited` after 30 s.
Steps and environment: macOS (Darwin 25.6), debug build, the full lib suite running three at a
time.

## Reproduction

    cargo test --all-features --lib --no-run
    B=target/debug/deps/saaio-<hash>
    ( for i in 1 2 3; do $B -q >/dev/null 2>&1 & done; wait ) &
    for i in $(seq 1 40); do $B server::tests::program_status::a_sign_in_before -q; done

    thread '...a_sign_in_before_a_codex_workers_first_turn_waits_at_once_and_never_stalls'
    panicked at src/server/tests.rs:66:9:
    the sign-in never waited

18 of 26 runs failed (load average 13-25, other worktrees' suites running too); 3 of 5 failed
with no suite of this worktree beside it.

## Root cause

Test timing, not a server race. The test writes its Codex stand-in with `fixtures::executable`
and the pane execs it for the first time; macOS checks a freshly written executable on its first
exec, and with many suites writing scripts at once that check queues. The script's first output
arrived 0.8-4.6 s after the spawn, past the 2 s `first_turn_grace` the test sets, so
`Server::notice_stalled_starts` (`src/server/startup.rs:82`) appended the stall question first;
the sign-in report then found the flow waiting and `blocked_at_start`
(`src/server/program_status.rs:209`) rightly recorded nothing.

Proven with temporary logging in the pane's reader thread and `Server::program_status`:

    DBG stall  opened=Some(2.505350625s) status=None
    DBG read 42 after 4.610308s: "\u{1b}]7501;state=blocked:app=codex:kind=auth\u{1b}\\"
    DBG status  before=None after=Some(Report { status: Blocked, need: Some(Auth), .. }) flow=Some(Waiting)

The flow's log on a failed run: Started, Workspace, Workspace (saaio-ui), Waiting { "no turn
began after launch: see its pane" }. Timing a fresh script by hand: first exec 0.23-0.55 s,
second exec and `sh <script>` 0.02 s. Running the script once before the server started, under
the same load: that first run took 0.26-11.3 s, the pane's exec then read the report 3-9 ms after
the spawn, and 15 of 15 runs passed.

The server orders things correctly: a dialog reported before the grace waits, and a start that
showed nothing within the grace stalls. Introduced with the test in 4687b15 (#134).

## Fix

A stand-in that a test races against `first_turn_grace` is run once before the server starts, so
its first-exec check is paid outside the grace. In `src/fixtures.rs`, beside `executable`:

    /// Writes an executable script with `executable` and runs it once with no input, so a pane's
    /// exec of it later starts at once: macOS checks a freshly written executable on its first
    /// exec, seconds on a loaded machine. The script must end at the end of its input.
    pub fn warm_executable(path: &Path, body: &str)

It asserts the run succeeded. The three stand-ins raced against the grace use it instead of
`executable`:

- `a_sign_in_before_a_codex_workers_first_turn_waits_at_once_and_never_stalls`
  (`src/server/tests/program_status.rs`)
- `a_trust_question_before_a_claude_code_workers_first_turn_waits_at_once` (same file, same shape)
- `stuck_claude` (`src/server/tests.rs`), whose screen
  `a_claude_code_worker_that_never_starts_a_turn_waits_once_with_its_screen` expects in the stall
  question: written after the grace, the question carries no screen.

Each of these scripts ends at the end of its input (`exec cat`, `exec cat > /dev/null`), so the
warm run prints and exits. CLAUDE.md's `fixtures.rs` line names `warm_executable`.

## Also affected

The two siblings above race the same way; they were not reported but share the stand-in shape and
the 2 s grace. `quick()`'s 300 ms grace also stalls other tests' fresh stand-ins, which those tests
do not assert on; left as it is. No production code is affected: real agents are not freshly
written files, and the default grace is 30 s. No data.

The build's baseline run found a fourth sibling: `system::tests` probes fresh scripts with a 5 s
`soon()` deadline, and under the same load `reads_the_first_line_a_tool_prints` and
`a_tool_that_fails_or_prints_nothing_failed` failed with `left: Failed("no answer in time")`
(2 of 15 loops beside three suites; three of its tests failed in the first full run). Warming
does not fit there: those scripts fail, sleep or leave a child on purpose. `soon()` becomes a
30 s deadline, the limit only a failure reaches; `a_tool_whose_child_keeps_its_output_open_still_answers_in_time`
leaves a child that sleeps 60 s, past that deadline, so a reader that waited for the end of the
output fails its `Probe::Version("1.0")` assertion, and its guessed `< 10 s` bound goes.

## Assumptions

- The helper is `fixtures::warm_executable(path, body)`; `executable` stays for scripts that wait
  on a file or loop and so cannot run once.
- The grace stays at 2 s in the tests: with the check paid up front the stand-in reports within
  milliseconds.
- No CHANGELOG entry: nothing a user sees changes.

## Tasks

- [x] Add `fixtures::warm_executable` and use it for the Codex sign-in stand-in in
  `a_sign_in_before_a_codex_workers_first_turn_waits_at_once_and_never_stalls`; before the change
  the reproduction loop fails it with `the sign-in never waited`, after it passes
- [x] Use `warm_executable` for the trust stand-in in
  `a_trust_question_before_a_claude_code_workers_first_turn_waits_at_once` and in `stuck_claude`;
  name it in CLAUDE.md's `fixtures.rs` line
- [x] `system::tests`: `soon()` 30 s, the forking script's child sleeps 60 s and the `< 10 s`
  bound goes; loop them beside three suites and see no `no answer in time`
- [x] `a_tool_past_the_deadline_is_killed`: the script sleeps 60 s and the bound is 30 s, so a
  probe that never killed it still fails, without guessing how fast a fresh script starts
  (decided after the review)
- [ ] End-to-end: run the reproduction again (40 runs beside three suites) and see 0 failures; loop
  the two siblings the same way and see 0 failures

## Review

Reviewed in an isolated context against this plan, CLAUDE.md and the code the tests drive. The
branch changes tests and CLAUDE.md only; no production code, stored data or public surface.

- **Fixed** - `src/fixtures.rs`'s module doc listed what tests share without `warm_executable`
  (3735389, doc only).
- **Open** - none that block. One question, unproven: `system::tests::a_tool_past_the_deadline_is_killed`
  still probes a fresh script with a 100 ms deadline and asserts the kill returns within 2 s; if
  a process held in macOS's first-exec check cannot be reaped at once, it could flake the same way
  under load. It did not fail in the build's loops; leave it unless it shows up.
- **Where to look** - `src/fixtures.rs` `warm_executable`: it runs the stand-in once with stdin
  closed, so it only fits scripts that end at the end of their input (all three callers do); then
  `src/system.rs` tests: `soon()` at 30 s and the forking child at 60 s, so the probe that waited
  for the end of the output would fail instead of passing by its deadline. The three one-word
  swaps in `src/server/tests.rs` and `src/server/tests/program_status.rs` are routine.
- **Checks** - fmt, clippy and the full test suite passed at 9e9d029; the commits after it change
  only this plan and a doc comment. No security review tool ran: the diff holds no production
  code.

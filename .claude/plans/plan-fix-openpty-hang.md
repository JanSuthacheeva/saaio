# Fix: a pseudo-terminal that never opens freezes the server (and hung a test for 22 hours)

Report: a test hung for 22 hours at 100% CPU inside macOS's openpty:
`server::host::tests::sends_only_changed_rows_after_the_first_frame` (seen by flow
flaky-log-rotation, three full suites looping under heavy load; plain `kill` did not stop it,
`kill -9` did). The test has no time limit, so it hangs instead of failing.

## Report

Expected: opening a pane either succeeds or fails the pane with a reason, soon; a test that
hangs fails within 30 s (CLAUDE.md).
Actual: `Host::open` never returned; the test process spun at 100% CPU for 22 hours.
Steps and environment: `cargo test --all-features`, three suites looping at once, macOS 26.6.2
(25G83), arm64.

## Reproduction

The hang itself is a rare kernel state; the evidence is the sample flaky-log-rotation took of
the hung process (`sample`, 613 samples at 1 ms, kept at
`/private/tmp/claude-501/s/743673480922/scratchpad/hang.txt`). The test's thread, in every
sample:

    saaio::server::host::Host::open            host.rs:105
    saaio::server::host::Host::spawn           host.rs:311
    portable_pty::unix::openpty
    openpty  (in libsystem_c.dylib) + 88
    ioctl    (in libsystem_kernel.dylib) + 36
    __ioctl  (in libsystem_kernel.dylib) + 4,8

Disassembling libsystem_c's `openpty` (a scratch C program under lldb) shows `+88` is the
return address of `bl grantpt`; `grantpt` tail-calls `ioctl(TIOCPTYGRANT)`. All samples sit on
the syscall instruction and the one after it: the kernel re-runs the same ioctl over and over.

A stress program in the session scratchpad (`stress2.c`: N threads each doing
`posix_openpt`, `grantpt`, `unlockpt`, `ptsname_r`, open the replica, `posix_spawn` a shell on
it, read to EOF, close; any step stuck past 5 s reported):

| Run | Opens | Stuck grants | `posix_openpt` failing with errno -6 |
| --- | --- | --- | --- |
| 48 threads, 60 s | 61745 | 0 | 27 |
| 160 threads, 300 s | 215643 | 0 | 210 (and 6 with a small positive errno) |

So the endless grant did not reproduce on demand. But under load the kernel does leak its
internal "redrive the open" code (EREDRIVEOPEN, -6) to user space, from the same racing pty
allocation (`ptmx_get_ioctl`) that the endless grant comes out of (below).

## Root cause

Two layers:

1. **The kernel** (xnu `bsd/kern/tty_ptmx.c`, `bsd/kern/tty_dev.c`, read from
   apple-oss-distributions/xnu main). `ptmx_get_ioctl` makes the replica's `/dev/ttysNNN` with
   `devfs_make_node`; when that returns NULL (for example EEXIST, a name still there) it only
   prints "devfs_make_node() call failed for ptmx_get_ioctl()!!!!" and the open goes on with
   `pt_devhandle` NULL, never set again. `TIOCPTYGRANT` calls `_devfs_setattr(pti->pt_devhandle,
   ...)`, which returns ERESTART for a NULL handle ("force user space to redrive the grant
   request"), and ERESTART makes the kernel re-run the syscall. With the handle NULL for good,
   the grant re-runs forever: 100% CPU, the sample above. saaio cannot stop the loop or avoid
   the grant (the replica is root's until granted; `unsafe_code` is forbidden anyway).
2. **saaio**: `Host::spawn` (`src/server/host.rs:309`) calls `openpty` on the calling thread
   with no limit. In production that thread is the server's one thread that owns every session:
   `Panes::open_pane` (`src/server/panes.rs:192`) calls `Host::open` from the event loop. One
   stuck grant freezes every pane's output, every UI, StopServer and the signal-driven stop;
   only `saaio --stop`'s SIGKILL after its wait ends it, killing every session.

Why plain `kill` did not stop the test process: the sample shows 113 leftover threads,
`accept` and `signals` among them, from server tests that ran earlier in the same binary. A
`signals` thread caught SIGTERM (`src/server.rs:416`) and handed it to a server loop that was
gone, so nothing ended.

The limitless open dates from the first PTY host; the kernel state is new under the heavier
parallel suites.

## Fix

Open the pseudo-terminal on a thread of its own with a limit, in `Host`, the only place a PTY
opens, so no caller can be held by it:

- `src/server/host.rs`:
  - `const OPEN_LIMIT: Duration = Duration::from_secs(10);` - how long a pseudo-terminal gets to
    open.
  - `type OpenPty = Arc<dyn Fn(PtySize) -> Result<PtyPair> + Send + Sync>;` - how a pseudo-terminal
    opens: the system's, or a stand-in in tests.
  - `Host` gains `open_pty: OpenPty` and `open_limit: Duration`. `Host::new(size, events)` keeps
    its signature and uses `system_pty` and `OPEN_LIMIT`;
    `#[cfg(test)] fn with_pty(size: Size, events: Sender<HostEvent>, open_pty: OpenPty, open_limit: Duration) -> Host`.
  - `fn system_pty(size: PtySize) -> Result<PtyPair>` - `native_pty_system().openpty(size)`
    through `fn tried_again(open: &dyn Fn(PtySize) -> Result<PtyPair>, size: PtySize) -> Result<PtyPair>`,
    which tries up to `OPEN_TRIES` (3) times while it fails, since the kernel leaks EREDRIVEOPEN
    ("redrive the open") under load and the next try succeeds. (Built: `tried_again` split out
    so a test can hand it an opener that fails.)
  - `fn open_in_time(open: &OpenPty, size: PtySize, limit: Duration, key: PaneKey) -> Result<PtyPair>`
    - runs `open` on a thread named `pane <key> pty` (`threads::spawn`), waits for its answer
    `limit` at most; past it, Err "could not open a pseudo-terminal: the system gave none
    within 10s" (`text::short_duration`). The thread is left behind: a grant the kernel re-runs forever cannot be
    interrupted, it ends with the process; one that answers late drops its pair, closing it.
  - `Host::spawn` calls `open_in_time` in place of `native_pty_system().openpty`. The Err keeps
    the pane as Failed with that reason, as any open failure does today.
- `src/server/panes.rs`: the failed open's reason reaches the flow as a blocked reason on every
  path that opens a worker. Today only `Panes::open_worker`'s first open appends
  `Blocked { reason: "could not start the agent: <error>" }` (`src/server/panes.rs:251`);
  `open_fresh` and `open_resumed` (the retries after a resume or a fresh start failed at once)
  only write server.log, so a worker whose retry hits the stuck open would sit with a Failed pane
  and no word on the board. (`reopen_worker`, the UI's Reopen, already goes through
  `open_worker`.) A method
  `fn block(&mut self, id: FlowId, error: &anyhow::Error)` appends that Blocked event (an append
  that fails goes to server.log); `open_worker`, `open_fresh` and `open_resumed` call it.
  The master has no flow: its failure stays in server.log and its Failed pane, as today.
- Tests in `src/server/host.rs`: a helper `fn in_time<T: Send + 'static>(body: impl FnOnce() -> T + Send + 'static) -> T`
  runs a test body on a thread and panics "the test did not finish within 30 s" past
  `Duration::from_secs(30)`; every test there that opens a pane runs inside it, the reported
  one first.

## Also affected

- Every other `Host::open` caller is the same server path (`open_master`, flow panes, resumes);
  all are covered by the change in `Host`.
- Server tests leave their `accept` and `signals` threads behind in the test binary (113 in the
  hung process). Harmless to results, but it is why SIGTERM could not end the hung run. Out of
  scope here; see the open questions.
- No data is written wrong.

## Assumptions

- The limit is 10 s: an open takes well under a millisecond, and seconds on a machine at load
  ~139; 10 s stays far below `saaio --stop`'s wait and the tests' 30 s.
- The stuck thread is left behind (spinning at 100% CPU until the server exits) rather than
  anything trying to end it: nothing can, short of ending the process.
- `system_pty` retries any openpty error up to 3 times, not only -6: portable-pty hands back a
  formatted error with no errno to match, and a real shortage still fails after three tries.
- The pane that could not open shows the reason, as other open failures do; no new retry of the
  pane itself.

## Decisions

- The server tests' leftover `accept` and `signals` threads are a separate flow, which the
  master handles (approved 2026-12-09).
- The thread that opens the pseudo-terminal starts through `threads::spawn`, named.
- A failed open's reason reaches the flow as a blocked reason (master, 2026-12-09).

## Tasks

- [x] Add `a_pseudo_terminal_that_never_opens_fails_its_pane_in_time` in `src/server/host.rs`
  (a `Host::with_pty` whose opener parks forever, limit 200 ms, `open` run on a thread and
  awaited 30 s; fails today with "open did not return within 30 s", since `spawn` calls the
  opener on its own thread), then open the PTY through `open_in_time`; the pane is Failed with
  the reason
- [x] Add `an_open_that_fails_once_is_tried_again` (an opener failing on its first call, the
  system's after) and the retry in `system_pty`
- [x] Add `a_worker_whose_fresh_start_cannot_open_after_a_failed_resume_blocks` in
  `src/server/tests.rs` (a hosted flow whose resume exits at once and whose fresh command's
  program is missing, so `open_fresh` fails to open; fails today with "the worker's fresh start
  never blocked"), then `Panes::block` on every worker open path
- [x] Add `in_time` and run every pane-opening test in `src/server/host.rs` in it, starting with
  `sends_only_changed_rows_after_the_first_frame`
- [x] CHANGELOG `## [Unreleased]` Fixed: a pane whose pseudo-terminal macOS never opens fails
  with its reason after 10 s instead of freezing every session; add this plan to CLAUDE.md's
  plan list
- [x] End-to-end: in a scratch store (`SAAIO_HOME=$(mktemp -d)`, `XDG_STATE_HOME` inside it),
  start `saaio server` under the stress program's load, open the UI in a PTY and start a flow:
  the master and the flow open, `saaio status` answers; then `SAAIO_HOME=<store> saaio --stop`.
  Run the `server::host` tests 20 times under the stress load: all pass, none past 30 s

## Review

Reviewed in isolation against this plan and CLAUDE.md (2026-12-09).

- **Fixed**
  - The open limit was written with `Duration`'s Debug (`{limit:?}`) instead of
    `text::short_duration`, which CLAUDE.md names for every duration in messages and
    server.log (as `workspace/process.rs` does). Same text today ("10s"); 323495f. The test's
    limit is now 1 s so its reason reads through the same function.
- **Open**
  - None blocking. Known and accepted: each stuck open leaves one thread spinning at 100% CPU
    until the server exits, and the server thread still waits up to 10 s per stuck open (20 s
    when a failed resume's fresh start hits it too). Reconcile does not reopen a known flow, so
    it is not repeated per refold.
  - The leftover `accept` and `signals` threads in the test binary are a separate flow
    (Decisions).
- **Where to look**
  1. `src/server/host.rs` `open_in_time` and `tried_again`: the thread left behind, a late
     pair dropped, retry of any error up to three times.
  2. `src/server/panes.rs` `block`, called from `open_worker`, `open_fresh`, `open_resumed`:
     a flow now shows `blocked` where its retry used to fail only into server.log.
  3. `src/server/tests.rs` `a_worker_whose_fresh_start_cannot_open_after_a_failed_resume_blocks`.
  Routine, skim: the `in_time` wrapping of the host tests (indentation only), CHANGELOG,
  CLAUDE.md's plan list.
- **Checks**: full `cargo test --all-features`, clippy and fmt passed at 3be0cde; after 323495f
  the `server::host` tests, clippy (`--all-targets --all-features -D warnings`) and
  `cargo fmt --check` pass. `/security-review` ran on origin/main...HEAD: no findings. The fix
  commit was re-read by the reviewer itself, not by an independent agent.

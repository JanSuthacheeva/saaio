# Fix: every server run leaves its `signals` and `accept` threads behind

Report: "The server tests leave about 113 threads behind after they finish (seen while fixing the
openpty hang, PR #142). Find which tests leak threads (pane readers/writers, outbox, pane_input,
watchers) and make every test shut its threads down, so a test run ends with no leftover threads.
Reproduce first, add a check that fails on leaked threads."

## Report

Expected: a test that started a server and stopped it leaves no thread of that server running; a
test run ends with no leftover threads.
Actual: the hung run of PR #142 sampled 113 leftover threads, `accept` and `signals` among them; a
`signals` thread caught the SIGTERM meant to end the hung run, so plain `kill` did nothing.
Steps and environment: `cargo test --all-features` on macOS 25.6, saaio at 5991d98.

## Reproduction

Temporary instrumentation (removed again): `threads::spawn` appended `start <owner>|<name>|<n>`
before a thread started and `end ...` as its body returned (one `write_all` per line, so parallel
lines never mix), the owner being the test thread's name, inherited by every thread a thread
starts; the test servers' run thread started through `threads::spawn` so it inherited too. Lines
started and never ended are the threads alive when the test binary exited.

    target/debug/deps/saaio-<hash> server:: --quiet
    # test result: ok. 156 passed ... finished in 24.79s
    # 134 left: signals 66, accept 66, pane the master pty 1, pane the master close 1

Every one of the 66 server runs leaves exactly one `signals` and one `accept` thread; no test leaves
a server running, and no pane, conn, outbox or pane_input thread outlives a stopped server. The
whole library run (1110 tests) adds one more: `probe .../forks stdout` from
`system::tests::a_tool_whose_child_keeps_its_output_open_still_answers_in_time`. Same counts on
every run (3 runs).

A `sample` of a test process 1.5 s after its server stopped
(`server::tests::takes_at_most_16_connections_at_once` alone) shows only `accept` and `signals`
besides the main and test threads.

The harm: a test binary whose servers have stopped no longer dies on SIGTERM. Seen in this
diagnosis: a run hung (below), `kill <pid>` left it running, only SIGKILL ended it.

## Root cause

`server::run` (`src/server.rs:196`) starts two threads it never ends:

- `stop_on_signals` (`src/server.rs:414`) starts `signals`, which loops in `signals.forever()`;
  nothing closes the iterator, so it waits for a signal forever after `run` returns.
- `accept_in_background` (`src/server/conn.rs:422`) starts `accept`, which blocks in
  `listener.incoming()`; removing the socket file does not wake it, and it ends only if a
  connection arrives after the server's event channel is gone.

Both handles are dropped (`.map(drop)`), so `run` cannot end them. Proven by the instrumentation
and the sample above. Both date from the first server (the `signals` thread from the
SIGTERM/SIGINT/SIGHUP stop); in production `run` returning ends the process, so it never showed.

Why SIGTERM stays swallowed: signal-hook installs a process-wide handler. Proven with a scratch
program on signal-hook 0.4.5: `SignalsInfo::new([SIGTERM])`, `handle().close()`, the thread ended,
then `kill -TERM` - the process lives on and exits 0 after its sleep. Ending the thread is not
enough; once no server listens, the process must act on SIGTERM, SIGINT and SIGHUP as by default
again.

Facts the fix relies on, checked on macOS: `shutdown(SHUT_RD)` wakes a thread blocked reading the
socket (so `drop_conn` already ends conn readers); `shutdown` on a listening socket fails with
ENOTCONN and does not wake `accept`.

Smaller leftovers, by test design:

- `server::host::tests::a_pseudo_terminal_that_never_opens_fails_its_pane_in_time`
  (`src/server/host.rs:688`): its opener parks forever on purpose; nothing releases it.
- `Host::close` (`src/server/host.rs:258`): the `pane <key> close` thread sleeps the whole
  `CLOSE_GRACE` (3 s) even when the process exited at once, so every stop leaves one for 3 s.
- `system::tests::a_tool_whose_child_keeps_its_output_open_still_answers_in_time`
  (`src/system.rs:302`): its script leaves `sleep 60` holding the pipe, so the probe's reader
  thread (and the `sleep` process) live 60 s past the test.

## Fix

**The check (tests only), `threads.rs`.** `threads::spawn` keeps, under `cfg(test)`, each running
thread's name under its owner: a thread-local owner id that a thread hands to every thread it
starts. Two test-only functions:

    #[cfg(test)]
    pub fn watch_here()
    // From now on the current thread and every thread it starts, directly or through others,
    // count as one owner; keeps the owner the thread already has.

    #[cfg(test)]
    pub fn running_here() -> Vec<String>
    // The names of the current owner's threads still running, sorted; empty without one.

    #[cfg(test)]
    pub fn still_running_after(limit: Duration) -> Vec<String>
    // Waits at most `limit` for the current owner's threads to end; the ones still running.
    // The one wait `joined`, the host tests and the probe test share.

The record is removed by a guard dropped as the body returns or unwinds, so a panicking thread
counts as ended. The server tests' `start_timed` calls `watch_here()` and starts the server's run
thread through `threads::spawn("server", ...)`; `joined` (every server test stops through it) then
waits until `running_here()` is empty, failing after PATIENCE with
`threads still running after the server stopped: [..]`. Today every server test fails it with
`["accept", "signals"]`.

**`server::run` ends what it starts.**

- `stop_on_signals` returns a `SignalWatch` (in `server.rs`): the signal-hook `Handle` and the
  thread's `JoinHandle`; its `Drop` closes the handle and joins the thread.
- `accept_in_background` returns an `Acceptor` (in `conn.rs`): the listener is non-blocking and
  the `accept` thread waits in `rustix::event::poll` on it and on one end of a
  `UnixStream::pair` (std makes it close-on-exec, so no pane inherits it); `Drop` shuts the other
  end and joins the thread. rustix gains the `event` feature. A connection accepted from the
  non-blocking listener is made blocking again (macOS hands down the flag). The listener's rest
  after an error (`accept_pause`) waits on the pair too, so a drop wakes it; `WouldBlock` goes
  back to the poll.
- `run` holds both until `serve` returns and drops them before it removes the socket file, on
  every path, the error paths included.

      fn stop_on_signals(events: Sender<Event>) -> Result<SignalWatch>
      pub(super) fn accept_in_background(listener: UnixListener, events: Sender<Event>,
          clock: fn() -> u64) -> Result<Acceptor>

**SIGTERM, SIGINT and SIGHUP act as by default once no server listens** (decision 1). A
process-wide count of servers that listen, in `server.rs`; `SignalWatch` raises it when it starts
and lowers it on drop. The first `SignalWatch` of the process also registers, once,
`signal_hook::flag::register_conditional_default` for each of the three signals with a flag that
says "no server listens", set while the count is 0. A signal arriving while a server listens stops
the server as today; one arriving with none listening ends the process as the default action
does.

**`Host::close`'s grace thread ends with the process.** `Process::exited` becomes an `Exit` (a
`Mutex<bool>` and a `Condvar`, in `host.rs`) that the `pane <key> wait` thread sets; the close
thread waits on it for at most `CLOSE_GRACE` and sends SIGKILL only if it is still unset. Without
this, the check makes every server test that closes a pane wait 3 s.

**The two tests clean up.** The never-opening pty test's opener parks until a flag the test sets
at its end (then unparks it); the probe test's script writes its `sleep`'s pid to a file and the
test kills it, so the reader sees the pipe's end.

## Also affected

- Production: none; `saaio server` ends its process after `run`. The SIGTERM swallowing only
  matters in a process that outlives a server: the test binary.
- `ui.rs` starts threads (`ui tick`, `ui stdin`, ...) that never end, but they belong to the UI
  process, which exits with them, and no test starts them; none showed in the whole-library run.
- Seen once during the diagnosis, not reproduced and not part of this fix: with the
  instrumentation in place a full `server::` run hung in
  `server::outbox::tests::shuts_only_the_writing_side_so_what_the_client_sent_stays_readable`,
  blocked reading `theirs` (`src/server/outbox.rs:155`) after the writer thread had ended. If it
  shows again during the build, it is a separate fix.
- No data is written wrong.

## Assumptions

- The check lives in `joined`, the one place every server test passes after its server stopped,
  rather than a guard added to all 156 tests.
- The owner id is a counter; `watch_here` keeps an existing owner, so a test that starts two
  servers watches both.
- The `accept` thread is woken through a socket pair and `poll`, not a connection to its own socket path:
  another server may already hold that path.
- The check covers server tests; host, outbox and pane_input tests showed no leftovers and stay as
  they are.
- `SignalWatch` and `Acceptor` join their thread on drop: `run` returning means its threads have
  ended, which the check then confirms.

## Decisions

1. Restore the default action of SIGTERM, SIGINT and SIGHUP once no server in the process listens
   (the `register_conditional_default` part): yes, in this fix (approved 2026-12-10).

## Tasks

- [x] Add `threads::watch_here` and `threads::running_here` with unit tests in `threads.rs` (a
  thread started from a watched thread, and one it starts, are listed while they run and gone
  once they return or panic); start the test server's run thread through `threads::spawn` and
  call `watch_here` in `start_timed`; make `joined` wait for `running_here()` to be empty (fails
  today in every server test with `threads still running after the server stopped: ["accept",
  "signals"]`), then end them: `SignalWatch` in `server.rs`, `Acceptor` in `conn.rs` (rustix
  `event`), held by `run` until `serve` returns
- [x] Wake `Host::close`'s grace thread when the pane exits (`Exit`), with a host test that a
  close of a pane that exits at once leaves no `pane <key> close` thread running
- [x] Restore the default action of SIGTERM, SIGINT and SIGHUP while no server listens, with a server test that runs the test binary itself
  (`current_exe`) on an `#[ignore]`d helper test, which starts and stops a server and then waits,
  sends it SIGTERM once the helper says its server stopped, and sees it end by SIGTERM (fails
  today: it lives on until killed)
- [x] Release the parked opener in `a_pseudo_terminal_that_never_opens_fails_its_pane_in_time`
  and kill the `sleep` in `a_tool_whose_child_keeps_its_output_open_still_answers_in_time`
- [x] Add this plan to CLAUDE.md's list of plans
- [x] Found by CI on Linux after the first push: a pane that exits with input still queued
  leaves its `pane <key> input` thread blocked forever (`server::tests::a_pane_that_prints_for_every_line_typed_never_stalls_the_server`).
  On Linux a write to a pty master that waits for room is never woken once the slave side
  closed: reopening the slave, a resize, `tcflush`, `tcsetattr`, closing the master or a signal
  alone leave it blocked (tried in a Linux container); setting O_NONBLOCK on the master and then
  interrupting the writer ends it with EAGAIN. portable-pty never hands out the master's fd and
  `unsafe` is forbidden, so `PaneInput::abandon(master: RawFd)` (called by `Host::exited` through
  `Process::end`, a closing pane included) drops what is queued, sets O_NONBLOCK with nix's
  `fcntl` and interrupts the writer with SIGURG (a handler that does nothing, registered once)
  until it ends, at most 1 s. Host test `a_pane_that_exits_with_input_unread_leaves_no_writer_behind`
  fails on Linux without it. A production leak too: a long-running server kept the thread and
  the pty. CHANGELOG line under Fixed.
- [x] End-to-end: run the reproduction again (the instrumentation, then
  `target/debug/deps/saaio-<hash> --quiet`) and see `0 left`; run a test binary on the server
  tests, send it SIGTERM after its first servers stopped, and see it end

## Review

Reviewed 2026-12-10 in an isolated context against this plan and CLAUDE.md.

- **Fixed** - CLAUDE.md's `threads.rs` entry did not name the new test-only check
  (`watch_here`, `still_running_after`) the server tests rely on (d2b69c4). No code findings.
- **Open**
  - A test that runs two servers at once and stops one before the other would fail `joined`:
    the owner is per test thread, so the second server's threads count. No test does this
    today. Recommendation: leave it; if one ever needs to, give `joined` the names to wait for.
  - `/security-review` was not run (the review ran as a subagent told not to start more agents).
    Recommendation: none needed; the change adds no input handling, only thread and signal
    lifecycle.
- **Where to look**
  1. `src/server.rs` `watcher_started`, `watcher_ended`, `SignalWatch::drop`: the process-wide
     count and the flag that gives SIGTERM, SIGINT and SIGHUP their default action back once no
     server listens. This is the one behaviour change in production (`saaio server` after `run`
     returned), harmless since the process exits right after.
  2. `src/server/conn.rs` `accept`: the listener is non-blocking now; each accepted stream is
     set blocking again, `WouldBlock` goes back to `poll`, and a drop of `Acceptor` wakes both
     the poll and the error rest.
  3. `src/threads.rs` `mod watch` and `src/server/tests.rs` `joined`: the check itself.
  Routine, skim: `host.rs` `Exit`, the two test clean-ups in `host.rs` and `system.rs`.
- **Checks** - tests, clippy and fmt passed at 800d194; only CLAUDE.md and this plan changed
  since. `server::` also passes with `--test-threads=1` (158 passed), so the owner check holds
  when tests share threads sequentially.

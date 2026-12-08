# Fix: a StopServer the server cannot write back to is lost, and the server runs on

Report: test hang on main (seen by flow flaky-codex-sign-in, full suites looping under load
average ~139 on macOS): `server::tests::a_pane_that_prints_without_pause_slows_nobody` hung
twice. Its server sat idle in `Server::serve` (`src/server.rs:286`) and never handled the
StopServer the test sent; `tests::stop` (`src/server/tests.rs:1829`) joined the server thread
with no limit.

## Report

Expected: a StopServer a client sent stops the server, whatever happens to the connection
afterwards; a test whose server does not stop fails within 30 s (CLAUDE.md).
Actual: the server keeps running and the test hangs CI forever.
Steps and environment: `cargo test --all-features` looping on macOS under load average ~139.

## Reproduction

The test itself did not hang in 192 runs (24 at once, 8 rounds, 64 `yes > /dev/null` hogs on 8
cores; the stress loop is `stress.sh` in the session scratchpad: N copies of one test at once,
each killed and reported as HANG after 90 s).

Two scratch tests in `src/server/tests.rs` (removed again), each with the flooding master of
`a_pane_that_prints_without_pause_slows_nobody` (`exec yes 0123456789abcdef`), an attached UI
(20x4) that sends StopServer and hangs up at once, as the real UI does on prefix Q, y
(`src/ui/app/keys.rs:169`: `Effect::Send(StopServer)`, then `Effect::Quit`), and a wait of 20 s
for the server thread to finish:

| Scratch test | Before StopServer the UI | Idle machine | 64 hogs |
| --- | --- | --- | --- |
| `scratch_ui_quits_right_after_stop_server` | reads nothing for 500 ms | 10 of 10 hang | 185 of 192 hang |
| `scratch_reading_ui_quits_right_after_stop_server` | reads 30 messages | 0 of 10 hang | 95 of 96 hang |

Each hang: `the server never stopped`; the server sits in `serve` as in the report. So a real UI
quitting with Q, y on a loaded machine while its focused pane prints can leave the server and
every session running, though the UI said it stopped.

## Root cause

`Server::message` (`src/server/conn.rs:43`) ignores a message from a connection it no longer
holds, and the server forgets a connection as soon as one write to it fails:

- the writer thread's failed `write_all` sends `Event::Gone(conn)` (`src/server/outbox.rs:44`),
  which `Server::handle` turns into `drop_conn` (`src/server.rs:328`);
- `Server::send_to` drops it when the Outbox refuses (`src/server/conn.rs:256`), which happens at
  once once the writer thread has ended ("the connection is closed").

`drop_conn` also shuts the reading side (`src/server/conn.rs:241`), which on macOS throws away
bytes not read yet. Writing fails when the client hung up (EPIPE) or stopped reading for
`Timing::write`, so a StopServer still on its way through the "conn <n>" reader thread loses
the race: it is discarded by the shutdown, or read and then ignored.

Proven with temporary logs: in the scratch test the order was
`writer 2: Broken pipe` -> `dropped pid 1 ...: the connection is closed` -> `ui left` ->
`message StopServer on conn 2` (ignored) -> `gone conn 2`. In the reported test, delaying the
reader thread by 4 s after it read StopServer (a stand-in for a starved thread on a loaded
machine) hung it every time: the stop helper's UI never reads, the flooding master fills its
socket, the writer gives up after `Timing::write` (2 s), and `ignored StopServer from dropped
conn 7` followed.

Introduced in 412c8e0 "server: write each connection's messages on a thread of its own", which
made a failed write end the connection.

## Fix

Writing to a connection and reading from it end separately. A connection the server can no
longer write to is muted: it gets nothing more and stops being the attached UI, but its reader
keeps going, and what its client sent is handled until the client hangs up (the reader's
`Event::Gone`) or `Timing::linger` passes; only then is it dropped and its reading side shut.

- `Event::Unwritable(ConnId)` (new, `src/server.rs`): the writer thread's failed write sends it
  instead of `Event::Gone`. `Event::Gone` stays the reader's: its client hung up.
- `Outbox` (`src/server/outbox.rs`): at its end the writer thread shuts down only the writing
  side (`Shutdown::Write`), so the client sees the end while what it sent stays readable;
  `drop_conn` shuts the reading side as before.
- `Conn` (`src/server/conn.rs`): `outbox: Option<Outbox>`, None once muted, and
  `muted_at: Option<Instant>`.
- `Server::mute(&mut self, conn: ConnId, why: &str)` (new, `conn.rs`): logs
  `stopped writing to {who}: {why}`, drops the Outbox (its thread shuts the writing side),
  sets `muted_at`; when it was the attached UI, `attached` becomes None and `ui left` is logged
  as in `drop_conn`. `send_to` mutes instead of dropping; `handle` mutes on
  `Event::Unwritable`; `send_to` on a muted connection does nothing.
- `Server::drop_lingering(&mut self)` (new, `conn.rs`): drops every connection muted longer
  than `Timing::linger`; `serve` calls it on its `WATCH_EVERY` tick.
- `Timing::linger: Duration` (new, `src/server/timing.rs`): how long a connection the server can
  no longer write to is still read, so what its client sent before it hung up is handled;
  default 2 s, `quick()` PATIENCE.
- `Server::message` is unchanged: a muted connection keeps its peer and role, so its messages
  pass `proto::allowed` and are handled as before.
- `MAX_CONNS` still counts a muted connection; `Timing::linger` bounds how long.

Tests: every join of a server thread gets the 30 s limit.

- `joined(handle: thread::JoinHandle<Result<()>>)` (new, `src/server/tests.rs`): waits with
  `wait_until("the server never stopped", || handle.is_finished())`, then joins and unwraps.
  `stop` and the 18 other `handle.join().unwrap().unwrap()` sites use it.

## Also affected

- The 18 other unlimited joins in `src/server/tests.rs` (lines 312, 727, 812, 871, 928, 961,
  1001, 1080, 1116, 1150, 1174, 1212, 1705, 1807, 1987, 2026, 2361, 2622).
- `saaio --stop` signals the server (`client::stop_server`) and is not affected. A takeover
  (`hello`, Detached) and a refusal (`refuse_unreadable`, a message its role may not send) still
  drop at once: the server ends those connections on purpose.
- No data is written wrong. A server left running after Q, y is ended by `saaio --stop`.

## Assumptions

- A muted connection's messages are all handled as before, not only StopServer and EndFlows: the
  client sent them while the connection worked, and `linger` bounds them.
- `Timing::linger` defaults to 2 s, like `Timing::write`.
- `a_ui_that_stops_reading_slows_nobody_and_is_dropped` sets `linger: Duration::ZERO`: with
  `quick()`'s PATIENCE it would wait 30 s more for the drop it asserts.

## Tasks

- [x] Add `a_ui_that_hangs_up_right_after_stopserver_stops_the_server` in
  `src/server/tests.rs`: the flooding master of `a_pane_that_prints_without_pause_slows_nobody`;
  an attached UI that reads nothing after Welcome until its unread bytes
  (`rustix::io::ioctl_fionread`) stay the same for five looks (its socket is full: the pane
  changes every frame), then sends StopServer and hangs up, as the real UI quits;
  `joined(handle)` returns. Add `joined` first. Fails today with `the server never stopped`
  (11 of 11 runs). Then add `Event::Unwritable`, the writer's `Shutdown::Write`, `Conn`'s muted
  state, `Server::mute`, `Server::drop_lingering` and `Timing::linger`.
  Built differently from the first sketch (a UI that reads to EOF after the server gave up on
  it, then sends StopServer): reading is what keeps the server writing, so that UI never saw
  the end.
- [x] Use `joined` in `stop` and at the 18 other join sites; check that
  `a_ui_that_stops_reading_slows_nobody_and_is_dropped` and
  `takes_at_most_16_connections_at_once` still pass unchanged.
- [x] CHANGELOG `## [Unreleased]` Fixed: quitting saaio with the prefix, Q, y could leave the
  server and its sessions running when the machine was busy. Add this plan to CLAUDE.md's plan
  list; describe the muted connection in `docs/HANDOVER.md` where connections are dropped, if
  it says how.
- [x] End-to-end: rerun `scratch_reading_ui_quits_right_after_stop_server` (re-added, then
  removed) with `stress.sh` 24 x 4 under 64 hogs: 0 of 96 hang; and
  `a_pane_that_prints_without_pause_slows_nobody` with the reader delayed 4 s after StopServer
  (temporary): it stops. Then `cargo test --all-features`, clippy and fmt pass.

## End-to-end result

- `scratch_reading_ui_quits_right_after_stop_server`, 24 at once x 4 rounds under 64 hogs: 96 of
  96 pass (95 of 96 hung before).
- `a_pane_that_prints_without_pause_slows_nobody` with the reader delayed 4 s after
  StopServer: passes in 6 s (hung before).
- The real UI in tmux, scratch store, a `yes` master: the prefix, Q, y stops the server
  (`stopping: StopServer from pid ...`, `stopped`), as before.
- `cargo test --all-features` (1099 lib tests and the CLI tests), clippy and fmt pass.

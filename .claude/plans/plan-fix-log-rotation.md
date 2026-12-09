# Fix: server.log rotation sometimes leaves every writer in server.log.1 on macOS

Report: flaky `server_log::tests::writers_racing_past_the_cap_move_the_log_aside_once`, failed
on CI test (macos) in PR #134 (run 47953658191, attempt 1, image macos-15-arm64), passed on
re-run, on Linux and locally.

## Report

Expected: writers racing past the cap move server.log aside exactly once: server.log.1 holds the
old content, server.log the four new lines.
Actual (CI log, `src/server_log.rs:214`): server.log.1 held the old content and all four lines:
`left: "xxx…x line\nline\nline\nline\n"`, `right: "xxx…x"`.
Steps and environment: `cargo test --all-features` on macOS 15 arm64; once in the PR's runs.

## Reproduction

The test alone never fails here (700 loops, 144 000 rounds of a stress copy in 16 processes).
It fails inside the whole suite, which adds load and many processes: a temporary stress test
(the racing test's loop, 20 000 rounds in one folder, each writer tracing its steps) run in
`target/debug/deps/saaio-<hash> -q`, three suites at a time, failed in about 1 of 20 suite runs:

    round 327: old(ino 205310624)="FULLline\nline\nline\nline\n" log(ino 205310624)="FULLline\nline\nline\nline\n"
    open ino=205310624 len=101 lock=Ok(()) | stat ino=205310624 | rename Ok(()) |
      open ino=205310624 len=101 lock=Ok(()) | stat ino=205310624 | rename Err(NotFound) | wrote to ino=205310624
    open ino=205310624 len=101 lock=Ok(()) | stat ino=205310624 | rename Err(NotFound) | wrote to ino=205310624
    (the same for the other two writers)

and every one of the 19 673 rounds after it failed the same way: once a writer renamed
server.log to server.log.1, `open` and `stat` of the path server.log kept finding the moved
file, while `rename` of server.log found no such entry.

The same without saaio, in 30 lines of C (`cc -O2 race.c -o race`, source below): three
threads look up `server.log` in a loop (mode 0 `open(O_CREAT)`, 1 `open`, 2 `stat`) while the
main thread creates it and renames it to `server.log.1`; after each rename it checks whether
`stat("server.log")` is the inode of `server.log.1` and `rename("server.log", …)` fails ENOENT:

    $ ./race 0 200000   # stale at round 5116
    $ ./race 1 200000   # stale at round 108623
    $ ./race 2 200000   # stale at round 14419

race.c:

```c
#include <fcntl.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>
#include <errno.h>
// mode: 0 open(O_CREAT), 1 open(no create), 2 stat
static char logp[512], oldp[512]; static int mode; static volatile int stop;
static void *looker(void *a) { struct stat st; while (!stop) {
  if (mode == 2) stat(logp, &st);
  else { int fd = open(logp, O_WRONLY|O_APPEND|(mode==0?O_CREAT:0), 0600); if (fd >= 0) close(fd); } } return 0; }
int main(int argc, char **argv) {
  mode = atoi(argv[1]); int rounds = atoi(argv[2]);
  char dir[] = "/tmp/raceXXXXXX"; mkdtemp(dir);
  snprintf(logp, 512, "%s/server.log", dir); snprintf(oldp, 512, "%s/server.log.1", dir);
  close(open(logp, O_CREAT|O_WRONLY, 0600));
  pthread_t t[3]; for (int i=0;i<3;i++) pthread_create(&t[i],0,looker,0);
  int stale = 0;
  for (int r=0; r<rounds; r++) {
    close(open(logp, O_CREAT|O_WRONLY, 0600));
    if (rename(logp, oldp) != 0) { if (errno==ENOENT) continue; perror("rename"); }
    struct stat a, b;
    if (stat(oldp,&b)==0 && stat(logp,&a)==0 && a.st_ino==b.st_ino) {
      if (rename(logp, oldp) != 0 && errno == ENOENT) { stale++; printf("stale at round %d\n", r); break; }
    }
  }
  stop = 1; for (int i=0;i<3;i++) pthread_join(t[i],0);
  printf("mode %d stale=%d\n", mode, stale); return 0; }
```

Every lookup kind hits it on macOS 26 (Darwin 25.6, APFS), with no load at all; the stale entry
was still there 30 s later. Renaming a fresh file over an existing name (what
`private::write_atomic` does) never went stale in 300 000 rounds of the same harness.

## Root cause

`src/server_log.rs:47` `open_with` rotates by `fs::rename(log, older(log))`, which leaves the
name server.log empty until the next writer creates it. On macOS a path lookup of server.log
that races that rename (any process's `open` or `stat`: another writer, the server's `follow`
and `writes_to`, `saaio bug-report`, a person's `tail`) can leave a stale name-cache entry:
server.log keeps resolving to the moved file, now server.log.1, for 30 s or more. Every writer
then passes the `moved` check, sees it past the cap, fails the rename with NotFound and returns
the old file, so all lines go to server.log.1, which grows past the cap and is never rotated
while the entry lasts. The lock is not at fault (no lock error in any run). It is a kernel race,
so the test is right and the rotation is wrong: it depends on a rename that macOS does not keep
consistent for concurrent lookups. Introduced in c15e730 "server_log: move server.log aside on
every append past its cap" (rename on every append, racing writers); before it only a starting
server rotated.

## Fix

Rotate without ever renaming server.log: copy and truncate in place, under the flock on the log
itself, so server.log is one file for good and no lookup can race a name change.

- `open_with(log, cap, lock) -> io::Result<File>` keeps its signature: open server.log (create,
  append), lock it, and when it is past `cap` write its content to `<log>.1` through
  `private::write_atomic` (a rename over a name, which stayed consistent) and `set_len(0)`; then
  unlock and return the file. The `moved` loop goes: the file at the path never changes.
  A copy that fails leaves the log only longer, as a failed rename does today.
- Lines written without the lock between the copy and the truncate would be lost, so every
  writer writes under the lock: `append` opens the log, and under its flock rotates and writes;
  the server's `write` goes through `write_stderr(bytes: &[u8])`, which takes the flock on a
  duplicate of stderr (server.log in a server `ensure_server` started) around the write, one
  thread at a time (a `WRITING` mutex: the server's threads share stderr's open file, so its
  flock is one for all of them and the first to unlock would let it go under the others). The
  panic hook writes its line and backtrace in one such write. A lock the file system refuses is
  no lock, as now. (Built so instead of one `append_locked(file, cap, bytes)`: the server's
  stderr has no path to rotate through, so the server rotates on its tick, below.)
- `follow` and the `.1` half of `writes_to` go: the server's stderr stays server.log across
  every rotation; when the server alone fills it, its tick rotates it through
  `rotate_at(log, cap)` (`open` with the file dropped) where it called `follow`. `Server.log`
  (`src/server.rs:261`) and its `follow` call at `src/server.rs:300` go with them; `writes_to`
  becomes `is_stderr(log)` if anything still needs it.
  After review (task "Follow a deleted server.log"): `follow(log, cap)` comes back narrow, in
  place of `rotate_at` on the tick: it opens server.log through `open` (rotating it) and, when
  stderr's dev and inode are no longer that file's, dup2s it onto stdout and stderr under
  `WRITING`. No rename is involved, so it cannot race as the old rotation did.
- `ensure_server` (`src/client.rs:380`) keeps calling `open`, which rotates before the server
  starts.

## Also affected

- No damaged data: a stale entry only sends lines to server.log.1 until the cache drops it.
  On a user's Mac today a racing UI, hook and server can trigger it; lines then land in
  server.log.1 past 1 MiB, and `saaio bug-report` still reads both files.
- `private::write_atomic` renames over an existing name (not hit in 300 000 rounds); no other
  `fs::rename` in production code.
- `tests/cli/server.rs` `a_server_whose_log_moved_aside_before_it_looked_writes_to_the_new_log`
  pinned the old `follow`'s rename case and goes: nothing renames server.log any more.
  `a_server_whose_log_was_deleted_writes_to_a_new_log` covers the narrow `follow` in its place.
- docs/files.md: "Moved to `server.log.1` once it passes 1 MiB" becomes "copied to".
- CHANGELOG `## [Unreleased]` Fixed: server.log could stop rotating on macOS, its lines going
  to server.log.1.

## Assumptions

- The racing test stays as it is (exactly once: server.log.1 the old content, server.log the
  four lines); it is valid for copy-and-truncate too.
- The regression test is a new unit test in `server_log::tests`, not a test of the kernel race,
  which no test can force.
- The C reproducer is not committed; this plan quotes what it showed.

## Decisions

1. Copy and truncate, not rename-over (approved 2026-12-08): server.log is never renamed.
2. Every writer opens server.log with O_APPEND (`open` and `ensure_server` already do; the
   server's stderr is that file), so a write after another writer's truncate lands at the new
   end and never leaves a sparse gap of zeros. A test covers it (task 2).

## Tasks

- [x] Add `rotating_keeps_the_log_the_same_file` in `server_log::tests` (open a log past the cap
  twice through `open`, the first file kept; fails today with `assertion left == right failed`
  on the inodes of the kept file and server.log), then rotate by copy and truncate in
  `open_with`, the `moved` loop removed
- [x] Write every line under the lock: `append` and `write` (`write_stderr`); a test
  that a write through a file opened before another writer rotated lands at the start of the
  emptied server.log, with no gap of zeros
- [x] Remove `follow` and the `.1` half of `writes_to`; `serve` calls `rotate_at` in its place; update
  the doc comments of `open` and `ensure_server`
- [x] docs/files.md and CHANGELOG `## [Unreleased]` Fixed
- [x] Follow a deleted server.log (review, approved 2026-12-09): `follow(log, cap)` in place of
  `rotate_at` on the server's tick opens server.log through `open` (rotating it), and once
  stderr's dev and inode are no longer server.log's (deleted by hand, or moved aside by an older
  saaio) points stdout and stderr at it with dup2, under `WRITING`; rustix's `stdio` feature
  back. Regression test in `tests/cli/server.rs`
  `a_server_whose_log_was_deleted_writes_to_a_new_log` (start a server with stderr appended to
  server.log, delete it, send an unreadable hello; fails today with "the server never wrote to
  the new server.log")
- [x] End-to-end: run the whole lib suite three at a time in a loop for 40 runs with the traced
  stress test added temporarily (removed after) and see no bad round; run the racing test in a
  scratch `SAAIO_HOME` UI-less e2e: start a server there (`saaio --stop` after), fill server.log
  past 1 MiB with appends from several `saaio hook` calls and see server.log.1 hold the old
  content and server.log keep the server's own later lines

## Review

Second review 2026-12-09 in an isolated context against `origin/main...HEAD` (9abec4a): the
commits after the first review (84ac76b, task "Follow a deleted server.log") and the branch as a
whole. The first round fixed one finding: the server's threads shared one flock on stderr, so one
thread's unlock let another's lock go mid-write; fixed by the `WRITING` mutex (dd6b1fa). Its open
item, a deleted server.log never followed, is now built and was the focus of this round.

### Fixed

Nothing new this round. The task's regression test was checked to fail without the fix: with
the tick calling `open` in place of `follow`, `a_server_whose_log_was_deleted_writes_to_a_new_log`
fails after its 30 s limit.

### Open

- Minor, not fixed (not shown by a test): `write_stderr` duplicates stderr before it takes
  `WRITING`, so `follow` holding `WRITING` around its dup2 does not keep a line out of the old
  file: a thread that duplicated stderr just before the dup2 writes that one line to the deleted
  file (or, moved aside by an older saaio, to server.log.1). The lines written between the
  deletion and the next tick (up to 500 ms) go there anyway, so it changes nothing a user sees.
  Recommendation: if touched again, duplicate stderr inside `write_locked`'s `WRITING` section,
  so the mutex in `follow` means what it says.
- Unchanged from the first round: a child the server starts with inherited stderr would write
  without the lock (none today: hooks and git write to pipes or their own logs); rotation reads
  the whole log (about 1 MiB) into memory under the lock, and a crash between the copy and the
  truncate leaves the lines in both files. All harmless.
- A server.log moved aside by an older saaio (a hook of the earlier binary across an update) can
  still hit the macOS rename race until every saaio is updated; nothing to do.

### Where to look

1. `src/server_log.rs` `rotate` and `open_with`: copy through `write_atomic`, then `set_len(0)`,
   all under the flock on server.log; a failed copy leaves the log only longer, a read error
   fails `open`, so `ensure_server` fails "could not open".
2. `src/server_log.rs` `follow`, called from `src/server.rs` `serve`'s tick (`log` set once from
   `writes_to` at start, so a server in a terminal never follows): opens server.log through
   `open` (creating and rotating it), and only when stderr is no longer that file dup2s it onto
   stdout and stderr. No rename anywhere, so the macOS race cannot come back.
3. `src/server_log.rs` `write_stderr` -> `write_locked` with `WRITING`: every server line and the
   panic hook's line and backtrace in one locked write; the open item above lives here.

Routine, skim: docs/files.md, CHANGELOG, CLAUDE.md, Cargo.toml (rustix `stdio`, as on main), the
renamed tests in `src/client.rs` and `tests/cli/server.rs`. Against main, `src/server.rs` and
Cargo.toml are unchanged: the branch now only changes how `open` and `follow` rotate.

### Checks

`cargo fmt --check`, `cargo clippy --all-targets --all-features -- -D warnings` and
`cargo test --all-features` passed at 77e8ab9; only the plan changed after it. The security review
(`/security-review`) ran again on `origin/main...HEAD`: no findings (server.log and
server.log.1 live in a folder closed to others, the copy goes through `write_atomic`, and
`follow` dup2s only that same private path).

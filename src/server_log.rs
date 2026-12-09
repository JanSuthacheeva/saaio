//! server.log: rotation, stamped lines, and the panic hooks of the server and the UI

use std::backtrace::Backtrace;
use std::fs::{self, File};
use std::io::{self, Write};
use std::os::fd::AsFd;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::panic::Location;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::{process, thread};

use crate::private;
use crate::text;

/// The size past which server.log is copied to server.log.1 and emptied.
pub const CAP: u64 = 1 << 20;

/// server.log beside the socket.
pub fn path(socket: &Path) -> PathBuf {
    socket.with_extension("log")
}

/// Opens `log` to append, first copying it to `<log>.1` and emptying it when it is past `cap` (one
/// that cannot be copied is only longer), under an flock on the log, so racing writers rotate it
/// once. server.log is never renamed: on macOS a lookup racing a rename can leave the old name
/// resolving to the moved file for good. Appending, a write after another writer emptied it lands
/// at its new end. The lock is let go before it returns: the file may become a server's stderr,
/// which would hold it for good.
pub fn open(log: &Path, cap: u64) -> io::Result<File> {
    open_with(log, cap, File::lock)
}

/// `open`, taking the lock with `lock`.
fn open_with(log: &Path, cap: u64, lock: impl Fn(&File) -> io::Result<()>) -> io::Result<File> {
    let file = append_to(log)?;
    locked(&file, lock, |file| rotate(log, file, cap))?;
    Ok(file)
}

/// `log` opened to append (and read, to copy it aside), created when missing.
fn append_to(log: &Path) -> io::Result<File> {
    private::options()
        .create(true)
        .read(true)
        .append(true)
        .open(log)
}

/// Runs `then` under the lock `lock` takes on `file`; a lock the file system refuses is no lock.
fn locked<T>(
    file: &File,
    lock: impl Fn(&File) -> io::Result<()>,
    then: impl FnOnce(&File) -> io::Result<T>,
) -> io::Result<T> {
    let held = lock(file).is_ok();
    let result = then(file);
    if held {
        file.unlock()?;
    }
    result
}

/// Copies `file`, the log at `log`, to `<log>.1` and empties it when it is past `cap`; one that
/// cannot be copied is only longer.
fn rotate(log: &Path, file: &File, cap: u64) -> io::Result<()> {
    let len = file.metadata()?.len();
    if len <= cap {
        return Ok(());
    }
    let mut content = vec![0; usize::try_from(len).map_err(io::Error::other)?];
    file.read_exact_at(&mut content, 0)?;
    if private::write_atomic(&older(log), &content).is_ok() {
        file.set_len(0)?;
    }
    Ok(())
}

/// Whether stderr is server.log, the file at `log`: a server ensure_server started, not one in a
/// terminal.
pub fn writes_to(log: &Path) -> bool {
    let (Ok(stderr), Ok(file)) = (stderr_meta(), fs::metadata(log)) else {
        return false;
    };
    same_file(&stderr, &file)
}

/// Copies `log` to `<log>.1` and empties it when it is past `cap`, through `open`, and points
/// stdout and stderr at it once stderr is no longer the file there (deleted, or moved aside by
/// an older saaio): for the server, whose stderr it is.
pub fn follow(log: &Path, cap: u64) -> io::Result<()> {
    let file = open(log, cap)?;
    if same_file(&stderr_meta()?, &file.metadata()?) {
        return Ok(());
    }
    let _turn = WRITING.lock().unwrap_or_else(PoisonError::into_inner);
    rustix::stdio::dup2_stdout(&file)?;
    rustix::stdio::dup2_stderr(&file)?;
    Ok(())
}

fn same_file(one: &fs::Metadata, other: &fs::Metadata) -> bool {
    (one.dev(), one.ino()) == (other.dev(), other.ino())
}

/// What stderr is: a file, a terminal, a pipe.
fn stderr_meta() -> io::Result<fs::Metadata> {
    File::from(io::stderr().as_fd().try_clone_to_owned()?).metadata()
}

/// `<log>.1`, where a log past its cap goes.
fn older(log: &Path) -> PathBuf {
    let mut old = log.as_os_str().to_owned();
    old.push(".1");
    PathBuf::from(old)
}

/// One line: `2026-10-16 13:39:54 +07:00 [2739] text`.
pub fn line(at_ms: u64, offset_secs: i64, pid: u32, text: &str) -> String {
    format!("{} [{pid}] {text}", text::stamp(at_ms, offset_secs))
}

/// Writes a line to stderr, which is server.log in a server ensure_server started.
pub fn write(now: u64, text: &str) {
    let line = line(now, text::local_offset_secs(), process::id(), text) + "\n";
    write_stderr(line.as_bytes());
}

/// Writes `bytes` to stderr under its flock, so another writer never empties server.log between
/// copying it aside and this write.
fn write_stderr(bytes: &[u8]) {
    match io::stderr().as_fd().try_clone_to_owned() {
        Ok(stderr) => {
            let _ = write_locked(&File::from(stderr), bytes);
        }
        Err(_) => {
            let _ = io::stderr().write_all(bytes);
        }
    }
}

/// Taken around a write to stderr: its flock is one for every thread, since they share stderr's
/// open file, and the first to unlock it would let it go under the others.
static WRITING: Mutex<()> = Mutex::new(());

/// Writes `bytes` to `file` under its flock, one thread at a time.
fn write_locked(file: &File, bytes: &[u8]) -> io::Result<()> {
    let _turn = WRITING.lock().unwrap_or_else(PoisonError::into_inner);
    locked(file, File::lock, |mut file| file.write_all(bytes))
}

/// Appends a line to `log` under its flock, rotating it first, for a process that is not the
/// server (saaio --stop).
pub fn append(log: &Path, now: u64, text: &str) -> io::Result<()> {
    let line = line(now, text::local_offset_secs(), process::id(), text) + "\n";
    let file = append_to(log)?;
    locked(&file, File::lock, |mut file| {
        rotate(log, file, CAP)?;
        file.write_all(line.as_bytes())
    })
}

/// From now on a panic in any thread writes its line and backtrace, then ends the process (exit
/// 101): a server that lost a thread would keep its panes but stop listening.
pub fn exit_on_panic(clock: fn() -> u64) {
    std::panic::set_hook(Box::new(move |info| {
        let message = info.payload_as_str().unwrap_or("a panic without a message");
        let text = panic_text(thread::current().name(), info.location(), message);
        write(clock(), &format!("{text}\n{}", Backtrace::force_capture()));
        process::exit(101);
    }));
}

/// From now on a panic in any thread appends `<source>: panic ...` and its backtrace to `log`,
/// runs the hook before it, says where the backtrace is and ends the process (exit 101): a UI
/// that lost a thread would stop answering. For a process whose stderr is not server.log.
pub fn append_and_exit_on_panic(log: PathBuf, source: &'static str, clock: fn() -> u64) {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let message = info.payload_as_str().unwrap_or("a panic without a message");
        let text = panic_text(thread::current().name(), info.location(), message);
        let backtrace = Backtrace::force_capture();
        let _ = append(&log, clock(), &format!("{source}: {text}\n{backtrace}"));
        previous(info);
        let _ = writeln!(
            io::stderr(),
            "the saaio {source} stopped after a panic; its backtrace is in {}",
            log.display()
        );
        process::exit(101);
    }));
}

/// `panic in thread 'accept' at src/server/conn.rs:212:9: message`.
fn panic_text(thread: Option<&str>, location: Option<&Location>, message: &str) -> String {
    let thread = match thread {
        Some(name) => format!("in thread '{name}'"),
        None => "in an unnamed thread".to_string(),
    };
    match location {
        Some(at) => format!("panic {thread} at {at}: {message}"),
        None => format!("panic {thread}: {message}"),
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn opens_a_log_under_the_cap_and_copies_one_past_it_aside() {
        let dir = TempDir::new().unwrap();
        let log = dir.path().join("server.log");
        let old = dir.path().join("server.log.1");

        writeln!(open(&log, 10).unwrap(), "short").unwrap();
        writeln!(open(&log, 10).unwrap(), "more").unwrap();
        assert_eq!(fs::read_to_string(&log).unwrap(), "short\nmore\n");
        assert!(!old.exists());

        writeln!(open(&log, 10).unwrap(), "fresh").unwrap();
        assert_eq!(fs::read_to_string(&old).unwrap(), "short\nmore\n");
        assert_eq!(fs::read_to_string(&log).unwrap(), "fresh\n");
    }

    #[test]
    fn rotating_keeps_the_log_the_same_file() {
        let dir = TempDir::new().unwrap();
        let log = dir.path().join("server.log");
        fs::write(&log, "x".repeat(11)).unwrap();

        let mut kept = open(&log, 10).unwrap();
        write!(kept, "{}", "y".repeat(11)).unwrap();
        writeln!(open(&log, 10).unwrap(), "fresh").unwrap();

        assert_eq!(
            kept.metadata().unwrap().ino(),
            fs::metadata(&log).unwrap().ino()
        );
        assert_eq!(
            fs::read_to_string(dir.path().join("server.log.1")).unwrap(),
            "y".repeat(11)
        );
        assert_eq!(fs::read_to_string(&log).unwrap(), "fresh\n");
    }

    #[test]
    fn a_write_after_another_writer_emptied_the_log_lands_at_its_start() {
        let dir = TempDir::new().unwrap();
        let log = dir.path().join("server.log");
        let mut kept = open(&log, 10).unwrap();
        write!(kept, "{}", "x".repeat(11)).unwrap();

        drop(open(&log, 10).unwrap());
        writeln!(kept, "after").unwrap();

        assert_eq!(fs::read_to_string(&log).unwrap(), "after\n");
    }

    #[test]
    fn appends_only_once_no_other_writer_holds_the_log() {
        let dir = TempDir::new().unwrap();
        let log = dir.path().join("server.log");
        let holder = open(&log, CAP).unwrap();
        holder.lock().unwrap();

        thread::scope(|scope| {
            let appending = scope.spawn(|| append(&log, 0, "line").unwrap());
            thread::sleep(std::time::Duration::from_millis(100));
            assert_eq!(fs::read_to_string(&log).unwrap(), "");
            holder.unlock().unwrap();
            appending.join().unwrap();
        });

        assert!(fs::read_to_string(&log).unwrap().ends_with("] line\n"));
    }

    #[test]
    fn writes_only_once_no_other_writer_holds_the_log() {
        let dir = TempDir::new().unwrap();
        let log = dir.path().join("server.log");
        let stderr = open(&log, CAP).unwrap();
        let holder = open(&log, CAP).unwrap();
        holder.lock().unwrap();

        thread::scope(|scope| {
            let writing = scope.spawn(|| write_locked(&stderr, b"line\n").unwrap());
            thread::sleep(std::time::Duration::from_millis(100));
            assert_eq!(fs::read_to_string(&log).unwrap(), "");
            holder.unlock().unwrap();
            writing.join().unwrap();
        });

        assert_eq!(fs::read_to_string(&log).unwrap(), "line\n");
    }

    #[test]
    fn a_write_keeps_the_lock_another_thread_holds_on_the_same_file() {
        let dir = TempDir::new().unwrap();
        let log = dir.path().join("server.log");
        let stderr = open(&log, CAP).unwrap();
        let shared = stderr.try_clone().unwrap();
        let turn = WRITING.lock().unwrap();
        stderr.lock().unwrap();

        thread::scope(|scope| {
            let writing = scope.spawn(|| write_locked(&shared, b"line\n").unwrap());
            thread::sleep(std::time::Duration::from_millis(100));
            assert!(File::open(&log).unwrap().try_lock().is_err());
            stderr.unlock().unwrap();
            drop(turn);
            writing.join().unwrap();
        });

        assert_eq!(fs::read_to_string(&log).unwrap(), "line\n");
    }

    #[test]
    fn a_log_that_cannot_be_copied_aside_is_only_longer() {
        let dir = TempDir::new().unwrap();
        let log = dir.path().join("server.log");
        fs::create_dir(dir.path().join("server.log.1")).unwrap();
        fs::write(&log, "x".repeat(11)).unwrap();

        writeln!(open(&log, 10).unwrap(), "more").unwrap();

        assert_eq!(
            fs::read_to_string(&log).unwrap(),
            format!("{}more\n", "x".repeat(11))
        );
    }

    #[test]
    fn a_lock_the_file_system_refuses_is_no_lock() {
        let dir = TempDir::new().unwrap();
        let log = dir.path().join("server.log");
        let refused = |_: &File| Err(io::Error::from(io::ErrorKind::Unsupported));
        fs::write(&log, "x".repeat(11)).unwrap();

        writeln!(open_with(&log, 10, refused).unwrap(), "fresh").unwrap();

        assert_eq!(
            fs::read_to_string(dir.path().join("server.log.1")).unwrap(),
            "x".repeat(11)
        );
        assert_eq!(fs::read_to_string(&log).unwrap(), "fresh\n");
    }

    #[test]
    fn writers_racing_past_the_cap_rotate_the_log_once() {
        let dir = TempDir::new().unwrap();
        let log = dir.path().join("server.log");
        let old = dir.path().join("server.log.1");
        let full = "x".repeat(101);
        for _ in 0..50 {
            fs::write(&log, &full).unwrap();
            let start = std::sync::Barrier::new(4);
            thread::scope(|scope| {
                for _ in 0..4 {
                    scope.spawn(|| {
                        start.wait();
                        writeln!(open(&log, 100).unwrap(), "line").unwrap();
                    });
                }
            });
            assert_eq!(fs::read_to_string(&old).unwrap(), full);
            assert_eq!(fs::read_to_string(&log).unwrap(), "line\n".repeat(4));
        }
    }

    #[test]
    fn knows_a_file_that_is_not_stderr() {
        let dir = TempDir::new().unwrap();
        let log = dir.path().join("server.log");

        assert!(!writes_to(&log));
        fs::write(&log, "").unwrap();
        assert!(!writes_to(&log));
    }

    #[test]
    fn appends_a_line_and_creates_the_log() {
        let dir = TempDir::new().unwrap();
        let log = dir.path().join("server.log");

        append(&log, 0, "one").unwrap();
        append(&log, 0, "two").unwrap();

        let lines = fs::read_to_string(&log).unwrap();
        let ends: Vec<_> = lines
            .lines()
            .map(|line| line.rsplit("] ").next().unwrap())
            .collect();
        assert_eq!(ends, ["one", "two"]);
    }

    #[test]
    fn stamps_a_line_with_time_and_pid() {
        assert_eq!(
            line(1_792_132_794_000, 7 * 3_600, 2739, "stopped"),
            "2026-10-16 13:39:54 +07:00 [2739] stopped"
        );
    }

    #[test]
    fn names_the_thread_and_place_of_a_panic() {
        let at = Location::caller();
        assert_eq!(
            panic_text(Some("accept"), Some(at), "boom"),
            format!("panic in thread 'accept' at {at}: boom")
        );
        assert_eq!(
            panic_text(None, None, "boom"),
            "panic in an unnamed thread: boom"
        );
    }

    #[test]
    fn lives_beside_the_socket() {
        assert_eq!(
            path(Path::new("/state/server.sock")),
            Path::new("/state/server.log")
        );
    }
}

//! `PaneInput`: the bytes queued for a pane's PTY and the thread that writes them, so the server
//! never waits on a program that stopped reading its input

use std::io::{self, Write};
use std::os::fd::RawFd;
use std::os::unix::thread::JoinHandleExt;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use nix::fcntl::{FcntlArg, OFlag, fcntl};
use nix::sys::pthread::pthread_kill;
use nix::sys::signal::Signal;

use crate::proto::PaneKey;
use crate::threads;

/// Past this many bytes queued for one pane, more input is refused: its program stopped reading.
const MAX_QUEUED: usize = 16 << 20;

/// How long `abandon` interrupts a writer before it leaves it be.
const ABANDON_LIMIT: Duration = Duration::from_secs(1);

/// The signal that interrupts a writer; its handler does nothing.
const INTERRUPT: Signal = Signal::SIGURG;

#[derive(Debug)]
pub(super) struct PaneInput {
    bytes: Sender<Vec<u8>>,
    /// Bytes sent to the writer and not yet written.
    queued: Arc<AtomicUsize>,
    /// Set once the pane's process exited: what is still queued is dropped.
    abandoned: Arc<AtomicBool>,
    writer: JoinHandle<()>,
}

impl PaneInput {
    /// Starts the "pane <key> input" thread on `writer`; a write that fails ends it. Dropped, the
    /// PaneInput lets the thread write what is queued, then drop the writer.
    pub(super) fn start(key: &PaneKey, mut writer: Box<dyn Write + Send>) -> io::Result<PaneInput> {
        interruptible()?;
        let (bytes, queue) = mpsc::channel::<Vec<u8>>();
        let queued = Arc::new(AtomicUsize::new(0));
        let written = Arc::clone(&queued);
        let abandoned = Arc::new(AtomicBool::new(false));
        let gone = Arc::clone(&abandoned);
        let writer = threads::spawn(format!("pane {key} input"), move || {
            for chunk in queue {
                if gone.load(Ordering::SeqCst) || writer.write_all(&chunk).is_err() {
                    return;
                }
                written.fetch_sub(chunk.len(), Ordering::Relaxed);
            }
        })?;
        Ok(PaneInput {
            bytes,
            queued,
            abandoned,
            writer,
        })
    }

    /// Drops what is still queued once the pane's process exited, and ends the writer: on Linux
    /// a write that waits for room in a pseudo-terminal nobody reads any more is never woken, so
    /// `master` is made non-blocking and the writer interrupted until its write gives up.
    pub(super) fn abandon(self, master: RawFd) {
        let PaneInput {
            bytes,
            abandoned,
            writer,
            ..
        } = self;
        abandoned.store(true, Ordering::SeqCst);
        drop(bytes);
        if let Ok(flags) = fcntl(master, FcntlArg::F_GETFL) {
            let flags = OFlag::from_bits_truncate(flags) | OFlag::O_NONBLOCK;
            let _ = fcntl(master, FcntlArg::F_SETFL(flags));
        }
        let deadline = Instant::now() + ABANDON_LIMIT;
        while !writer.is_finished() && Instant::now() < deadline {
            let _ = pthread_kill(writer.as_pthread_t() as _, INTERRUPT);
            thread::sleep(Duration::from_millis(1));
        }
        if writer.is_finished() {
            let _ = writer.join();
        }
    }

    /// Queues `bytes`; Err when the thread ended or more than MAX_QUEUED bytes would wait.
    pub(super) fn send(&self, bytes: &[u8]) -> Result<()> {
        let len = bytes.len();
        if self.queued.fetch_add(len, Ordering::Relaxed) + len > MAX_QUEUED {
            self.queued.fetch_sub(len, Ordering::Relaxed);
            bail!("it stopped reading: {} MiB queued", MAX_QUEUED >> 20);
        }
        self.bytes
            .send(bytes.to_vec())
            .map_err(|_| anyhow!("it takes no more input"))
    }
}

/// Gives INTERRUPT a handler that does nothing, once: an ignored signal would not interrupt a
/// write.
fn interruptible() -> io::Result<()> {
    static HANDLER: OnceLock<Result<(), String>> = OnceLock::new();
    HANDLER
        .get_or_init(|| {
            signal_hook::flag::register(INTERRUPT as i32, Arc::new(AtomicBool::new(false)))
                .map(drop)
                .map_err(|error| error.to_string())
        })
        .clone()
        .map_err(io::Error::other)
}

#[cfg(test)]
mod tests {
    use std::io::Read;
    use std::os::unix::net::UnixStream;
    use std::time::{Duration, Instant};

    use super::*;

    #[test]
    fn never_waits_on_a_program_that_stopped_reading_and_refuses_past_the_limit() {
        let (ours, _theirs) = UnixStream::pair().unwrap();
        let input = PaneInput::start(&PaneKey::Master, Box::new(ours)).unwrap();
        let megabyte = vec![b'x'; 1 << 20];

        let started = Instant::now();
        let taken = (0..20)
            .take_while(|_| input.send(&megabyte).is_ok())
            .count();

        assert!(
            started.elapsed() < Duration::from_secs(1),
            "{:?}",
            started.elapsed()
        );
        assert!((15..=16).contains(&taken), "{taken} taken");
        let error = input.send(&megabyte).unwrap_err();
        assert!(error.to_string().contains("stopped reading"), "{error}");
    }

    #[test]
    fn writes_what_it_queued_in_order_even_once_dropped() {
        let (ours, mut theirs) = UnixStream::pair().unwrap();
        theirs
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let input = PaneInput::start(&PaneKey::Master, Box::new(ours)).unwrap();

        let long = vec![b'x'; 300_000];
        for chunk in [&b"one "[..], &long, b" two"] {
            input.send(chunk).unwrap();
        }
        drop(input);

        let mut all = Vec::new();
        theirs.read_to_end(&mut all).unwrap();
        assert_eq!(all.len(), 300_008);
        assert!(all.starts_with(b"one x") && all.ends_with(b"x two"));
    }

    #[test]
    fn says_so_once_its_writer_failed() {
        let (ours, theirs) = UnixStream::pair().unwrap();
        let input = PaneInput::start(&PaneKey::Master, Box::new(ours)).unwrap();
        drop(theirs);

        let refused = (0..1000).any(|_| {
            std::thread::sleep(Duration::from_millis(10));
            input.send(b"x").is_err()
        });

        assert!(refused);
    }
}

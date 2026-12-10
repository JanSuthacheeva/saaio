//! Every thread saaio starts, each with a name, so a panic in it says where it happened

use std::io;
use std::thread::{self, JoinHandle};

/// A thread called `name` running `body`; Err when the system cannot start one.
pub fn spawn<T, F>(name: impl Into<String>, body: F) -> io::Result<JoinHandle<T>>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    let name = name.into();
    #[cfg(test)]
    let body = {
        let running = watch::Running::start(&name);
        move || {
            let _running = running.enter();
            body()
        }
    };
    #[allow(
        clippy::disallowed_methods,
        reason = "the one place a thread starts, with its name"
    )]
    thread::Builder::new().name(name).spawn(body)
}

#[cfg(test)]
pub use watch::{running_here, still_running_after, watch_here};

/// Tests only: which threads a test started, directly or through the threads it started.
#[cfg(test)]
mod watch {
    use std::cell::Cell;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::thread;
    use std::time::{Duration, Instant};

    static NEXT: AtomicU64 = AtomicU64::new(1);
    static RUNNING: Mutex<Vec<(u64, u64, String)>> = Mutex::new(Vec::new());

    thread_local! {
        static OWNER: Cell<Option<u64>> = const { Cell::new(None) };
    }

    /// From now on the current thread and every thread it starts, directly or through others,
    /// count as one owner; keeps the owner the thread already has.
    pub fn watch_here() {
        OWNER.with(|owner| {
            if owner.get().is_none() {
                owner.set(Some(NEXT.fetch_add(1, Ordering::Relaxed)));
            }
        });
    }

    /// The names of the current owner's threads still running, sorted; empty without one.
    pub fn running_here() -> Vec<String> {
        let Some(owner) = OWNER.with(Cell::get) else {
            return Vec::new();
        };
        let mut names: Vec<String> = running()
            .iter()
            .filter(|(of, _, _)| *of == owner)
            .map(|(_, _, name)| name.clone())
            .collect();
        names.sort();
        names
    }

    /// Waits at most `limit` for the current owner's threads to end; the ones still running.
    pub fn still_running_after(limit: Duration) -> Vec<String> {
        let deadline = Instant::now() + limit;
        loop {
            let left = running_here();
            if left.is_empty() || Instant::now() >= deadline {
                return left;
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn running() -> std::sync::MutexGuard<'static, Vec<(u64, u64, String)>> {
        RUNNING
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// One started thread of an owner, listed from before it starts until it is dropped, as its
    /// body returns or unwinds, or with the body when the thread never started.
    pub(super) struct Running {
        owner: Option<u64>,
        id: u64,
    }

    impl Running {
        pub(super) fn start(name: &str) -> Running {
            let owner = OWNER.with(Cell::get);
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            if let Some(owner) = owner {
                running().push((owner, id, name.to_string()));
            }
            Running { owner, id }
        }

        /// Makes the thread it runs on its owner's, and keeps it listed while it lives.
        pub(super) fn enter(self) -> Running {
            OWNER.with(|owner| owner.set(self.owner));
            self
        }
    }

    impl Drop for Running {
        fn drop(&mut self) {
            if self.owner.is_some() {
                running().retain(|(_, id, _)| *id != self.id);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn the_body_runs_under_its_name_and_returns_its_value() {
        let handle = spawn("probe test", || {
            thread::current().name().map(str::to_string)
        })
        .unwrap();

        assert_eq!(handle.join().unwrap().as_deref(), Some("probe test"));
    }

    #[test]
    fn a_watched_thread_lists_what_it_started_until_it_returns() {
        watch_here();
        let (release, released) = mpsc::channel::<()>();
        let (started, inner_started) = mpsc::channel();
        let outer = spawn("outer", move || {
            let inner = spawn("inner", move || released.recv()).unwrap();
            started.send(()).unwrap();
            inner.join().unwrap()
        })
        .unwrap();
        inner_started.recv().unwrap();

        assert_eq!(running_here(), ["inner", "outer"]);

        release.send(()).unwrap();
        outer.join().unwrap().unwrap();
        assert!(running_here().is_empty(), "{:?}", running_here());
    }

    #[test]
    fn a_thread_that_panics_counts_as_ended() {
        watch_here();
        let handle = spawn("doomed", || panic!("on purpose")).unwrap();

        assert!(handle.join().is_err());
        assert!(running_here().is_empty(), "{:?}", running_here());
    }

    #[test]
    fn a_thread_nobody_watches_lists_nothing() {
        let unwatched = thread::spawn(|| {
            let handle = spawn("free", running_here).unwrap();
            (handle.join().unwrap(), running_here())
        });

        let (inside, outside) = unwatched.join().unwrap();
        assert!(inside.is_empty(), "{inside:?}");
        assert!(outside.is_empty(), "{outside:?}");
    }
}

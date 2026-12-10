//! `Timing`: how long the server waits before it types, calls a start stalled, lets a line go,
//! retries a start that failed at once, stops writing to a stalled connection or closes one

use std::time::Duration;

/// How long the server waits before it acts on a session; `default` is what saaio runs with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timing {
    /// No key into a pane for this long before the server types into it, so nothing lands in the
    /// middle of what the person types there.
    pub quiet: Duration,
    /// A worker with no first turn this long shows waiting.
    pub first_turn_grace: Duration,
    /// A typed line that began no turn this long lets the next one follow: a command such as
    /// /cost runs no hook.
    pub unstarted: Duration,
    /// A connection that says no hello this long is closed.
    pub hello: Duration,
    /// A connection whose client takes no bytes this long gets none more: it stopped reading.
    pub write: Duration,
    /// A connection the server can no longer write to is still read this long, so what its client
    /// sent before it hung up or stopped reading is handled; then it is closed.
    pub linger: Duration,
    /// A resumed pane that fails within this time starts fresh instead, since its agent never
    /// kept the session; a fresh start in place of a resume that fails within it resumes after all.
    pub resume_grace: Duration,
}

impl Default for Timing {
    fn default() -> Timing {
        Timing {
            quiet: Duration::from_secs(10),
            first_turn_grace: Duration::from_secs(30),
            unstarted: Duration::from_secs(30),
            hello: Duration::from_secs(5),
            write: Duration::from_secs(2),
            linger: Duration::from_secs(2),
            resume_grace: Duration::from_secs(5),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_seconds_by_default() {
        assert_eq!(
            Timing::default(),
            Timing {
                quiet: Duration::from_secs(10),
                first_turn_grace: Duration::from_secs(30),
                unstarted: Duration::from_secs(30),
                hello: Duration::from_secs(5),
                write: Duration::from_secs(2),
                linger: Duration::from_secs(2),
                resume_grace: Duration::from_secs(5),
            }
        );
    }
}

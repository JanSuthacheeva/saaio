//! `Timing`: how long the server waits before it types, calls a start stalled, lets a line go,
//! retries a start that failed at once or closes a silent or stalled connection

use std::time::Duration;

/// How long the server waits before it acts on a session; `default` is what saaio runs with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timing {
    /// No key into a pane for this long before the server types into it, so nothing lands in the
    /// middle of what the person types there.
    pub quiet: Duration,
    /// A Codex worker with no first turn this long shows waiting.
    pub first_turn_grace: Duration,
    /// A typed line that began no turn this long lets the next one follow: a command such as
    /// /cost runs no hook.
    pub unstarted: Duration,
    /// A connection that says no hello this long is closed.
    pub hello: Duration,
    /// A connection whose client takes no bytes this long is closed: it stopped reading.
    pub write: Duration,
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
                resume_grace: Duration::from_secs(5),
            }
        );
    }
}

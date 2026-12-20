//! `Live`: what a session does right now and how full its context is, as the store keeps it

use serde::{Deserialize, Serialize};

/// The tool call a session runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Call {
    /// The harness's own id of the call, which its end names again.
    pub id: String,
    /// How it reads in a row: "running cargo test".
    pub text: String,
    pub at: u64,
}

/// How full a session's context is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Context {
    /// Of the point where the harness compacts by itself, else of the model's window.
    pub percent: u8,
    pub tokens: u64,
    pub at: u64,
    /// True when the harness reported the percentage directly (status line), rather than an
    /// estimate from its transcript.
    #[serde(default)]
    pub exact: bool,
}

impl Context {
    /// `tokens` of `window` as a whole percent, at most 100; None for a window of 0.
    pub fn of(tokens: u64, window: u64, at: u64) -> Option<Context> {
        let percent = tokens.saturating_mul(100).checked_div(window)?.min(100);
        Some(Context {
            percent: u8::try_from(percent).expect("at most 100"),
            tokens,
            at,
            exact: false,
        })
    }
}

/// What a flow's session does right now.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Live {
    pub call: Option<Call>,
    pub context: Option<Context>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_context_is_its_tokens_as_a_whole_percent_of_the_window() {
        let percent =
            |tokens, window| Context::of(tokens, window, 7).map(|context| context.percent);

        assert_eq!(percent(60_970, 400_000), Some(15));
        assert_eq!(percent(0, 258_400), Some(0));
        assert_eq!(percent(258_400, 258_400), Some(100));
        assert_eq!(percent(300_000, 256_000), Some(100), "never past full");
        assert_eq!(percent(u64::MAX, 2), Some(100), "no overflow");
        assert_eq!(percent(5, 0), None, "no window, no percent");
        assert_eq!(
            Context::of(17_683, 256_000, 7),
            Some(Context {
                percent: 6,
                tokens: 17_683,
                at: 7,
                exact: false,
            })
        );
    }

    #[test]
    fn a_context_without_exact_reads_as_not_exact() {
        let parsed: Context =
            serde_json::from_str(r#"{"percent":42,"tokens":1000,"at":7}"#).unwrap();

        assert_eq!(
            parsed,
            Context {
                percent: 42,
                tokens: 1000,
                at: 7,
                exact: false,
            }
        );
    }
}

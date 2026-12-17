//! News typed into the idle pane of a session that cannot wake itself: a Codex or agy worker or
//! master

use std::time::{Duration, Instant};

use super::Server;
use crate::adapter::Adapter;
use crate::deliver::{self, WorkerNews};
use crate::proto::{PaneKey, PaneStatus};
use crate::server_log;
use crate::store::{Busy, Waiter};
use crate::text::printable;
use crate::view::FlowView;
use crate::wake;

impl Server {
    /// Types the news of each session that cannot wake itself into its pane, when it sits idle at
    /// its prompt and nobody typed there for `timing.quiet`: a Codex or agy worker's messages from
    /// the master, such a master's stopped flows. A busy session gets them from its Stop hook instead.
    pub(super) fn deliver_news(&mut self) {
        let now = Instant::now();
        let running = self
            .host
            .panes()
            .into_iter()
            .filter(|pane| pane.status == PaneStatus::Running)
            .map(|pane| pane.key);
        let due: Vec<(PaneKey, Waiter)> = running
            .filter_map(|key| self.server_delivered(&key).map(|waiter| (key, waiter)))
            .filter(|(key, waiter)| {
                let busy = self.store.busy(waiter);
                self.past_start(key, now)
                    && quiet(busy, self.pane(key).typed_at, now, self.timing.quiet)
            })
            .collect();
        for (key, waiter) in due {
            let Some(text) = self.take_news(&waiter) else {
                continue;
            };
            if let Err(error) = self.type_into(&key, &waiter, &text) {
                server_log::write(
                    (self.clock)(),
                    &format!("could not hand over news: {error:#}"),
                );
            }
        }
    }

    /// Whether the pane's program takes what is typed into it: at once, except for a harness that
    /// reports its prompt (`Adapter::reports_prompt`), and never while it shows a dialog.
    pub(super) fn past_start(&self, key: &PaneKey, now: Instant) -> bool {
        if self.in_dialog(key) {
            return false;
        }
        let pane = self.pane(key);
        !pane.adapter.is_some_and(Adapter::reports_prompt)
            || at_prompt(
                pane.rested,
                pane.status.is_some(),
                pane.opened_at,
                now,
                self.timing.quiet,
            )
    }

    /// The waiter whose news the server types into this pane: a session whose adapter does not
    /// wake itself and that had its first turn (so Codex is past its startup and hooks review); no
    /// plain session, and the master only when it wakes.
    fn server_delivered(&self, key: &PaneKey) -> Option<Waiter> {
        match key {
            PaneKey::Master => {
                let adapter = self.pane(key).adapter?;
                let delivers = !adapter.wakes_itself()
                    && self.config.master.wake
                    && self.store.master_session().is_some();
                delivers.then_some(Waiter::Master)
            }
            PaneKey::Flow(id) => {
                let flow = self.board.flows.iter().find(|flow| &flow.id == id)?;
                let adapter = self.pane(key).adapter?;
                let delivers = !adapter.wakes_itself()
                    && !flow.is_plain()
                    && !flow.is_finished()
                    && flow.session.is_some();
                delivers.then_some(Waiter::Flow(*id))
            }
        }
    }

    /// The waiter's news, marked delivered or seen; None when there is none.
    fn take_news(&self, waiter: &Waiter) -> Option<String> {
        match waiter {
            Waiter::Flow(id) => match deliver::worker_news(&self.store, *id, (self.clock)()) {
                WorkerNews::News(notes) => Some(wake::for_worker(&notes)),
                WorkerNews::Nothing | WorkerNews::Gone => None,
            },
            Waiter::Master => {
                let changed = deliver::master_news_now(&self.store, &self.board.flows);
                let changed: Vec<&FlowView> = changed.iter().collect();
                (!changed.is_empty()).then(|| wake::for_master(&changed))
            }
        }
    }
}

/// True when a program that reports its prompt reached it: it reported itself at rest once, or it
/// reports nothing and was open for `wait`. One that reports anything else shows a dialog, which
/// an Enter would answer.
fn at_prompt(
    rested: bool,
    reports: bool,
    opened_at: Option<Instant>,
    now: Instant,
    wait: Duration,
) -> bool {
    rested || (!reports && open_for(opened_at, now, wait))
}

/// True when a pane opened at least `wait` ago.
pub(super) fn open_for(opened_at: Option<Instant>, now: Instant, wait: Duration) -> bool {
    opened_at.is_some_and(|at| now.duration_since(at) >= wait)
}

/// True when the server may type into a session: not running a turn, and no key typed into its
/// pane within `wait`.
pub(super) fn quiet(busy: Busy, typed_at: Option<Instant>, now: Instant, wait: Duration) -> bool {
    busy == Busy::Idle && typed_at.is_none_or(|at| now.duration_since(at) >= wait)
}

/// `text` as one bracketed paste, then Enter: a single prompt however many lines it has, which
/// Codex's composer takes whole instead of as typed keys. Every line loses its control
/// characters, so the text can neither end the paste nor type keys of its own.
pub(super) fn paste(text: &str) -> Vec<u8> {
    let lines: Vec<String> = text.lines().map(printable).collect();
    let mut bytes = b"\x1b[200~".to_vec();
    bytes.extend_from_slice(lines.join("\n").as_bytes());
    bytes.extend_from_slice(b"\x1b[201~\r");
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::Timing;

    #[test]
    fn types_only_into_an_idle_session_nobody_typed_into_lately() {
        let wait = Timing::default().quiet;
        let typed = Instant::now();

        assert!(quiet(Busy::Idle, None, typed, wait));
        assert!(!quiet(Busy::Turn, None, typed, wait), "running a turn");
        assert!(
            !quiet(Busy::Typed, None, typed, wait),
            "typed into, no turn yet"
        );
        assert!(
            !quiet(Busy::Idle, Some(typed), typed + wait / 2, wait),
            "typed into lately"
        );
        assert!(quiet(Busy::Idle, Some(typed), typed + wait, wait));
    }

    #[test]
    fn a_program_that_reports_its_prompt_is_typed_into_only_from_then_on() {
        let wait = Timing::default().quiet;
        let opened = Instant::now();
        let later = opened + wait;

        assert!(at_prompt(true, true, Some(opened), opened, wait));
        assert!(
            !at_prompt(false, true, Some(opened), later, wait),
            "a dialog at its start"
        );
        assert!(
            !at_prompt(false, false, Some(opened), opened + wait / 2, wait),
            "still starting"
        );
        assert!(
            at_prompt(false, false, Some(opened), later, wait),
            "it reports nothing"
        );
    }

    #[test]
    fn pastes_the_news_as_one_prompt() {
        assert_eq!(paste("a\nb"), b"\x1b[200~a\nb\x1b[201~\r");
    }

    #[test]
    fn pasted_text_cannot_end_the_paste_or_type_keys() {
        assert_eq!(
            paste("ok\x1b[201~\x1b[B\x03\r\nnext"),
            b"\x1b[200~ok[201~[B\nnext\x1b[201~\r"
        );
    }
}

//! A worker that exited while working or delegated, and a worker that began no first turn:
//! stalled, or held by a dialog it reported

use std::time::{Duration, Instant};

use super::Server;
use super::panes::waiter_of;
use crate::adapter::Adapter;
use crate::event::{Event as LogEvent, EventKind};
use crate::fold;
use crate::id::FlowId;
use crate::program_status::Need;
use crate::proto::{PaneKey, PaneStatus};
use crate::server_log;
use crate::store::Busy;
use crate::view::{FlowView, State};

/// The question a stalled start waits on.
pub(super) const STALLED_START: &str = "no turn began after launch: see its pane";
/// How many of a stalled pane's last rows its question quotes: Claude Code's prompt box and
/// status lines fill the last few, what it said sits above them.
const STALL_LINES: usize = 12;
/// How many characters of a stalled pane's rows its question quotes at most.
const STALL_CHARS: usize = 800;
/// How many characters of a startup dialog's name a question names at most.
const DIALOG_CHARS: usize = 40;

impl Server {
    /// Blocks a flow whose worker process ended while the flow still says working or delegated.
    pub(super) fn notice_exited_worker(&mut self, key: &PaneKey, code: Option<u32>) {
        let PaneKey::Flow(id) = *key else {
            return;
        };
        let events = match self.store.events(id) {
            Ok(events) => events,
            Err(error) => {
                server_log::write(
                    (self.clock)(),
                    &format!("could not check exited {key}: {error:#}"),
                );
                return;
            }
        };
        let now = (self.clock)();
        let Some(flow) = fold::fold(id, &events, None, now) else {
            return;
        };
        if !exited_while_working(&flow, self.host.status(key)) {
            return;
        }
        let status = code.map_or_else(
            || "exit status unavailable".to_string(),
            |code| format!("code {code}"),
        );
        let mut reason = format!("agent exited ({status})");
        if let Some(tail) = self.host.output_tail(key, 4, 400)
            && !tail.is_empty()
        {
            reason.push('\n');
            reason.push_str(&tail);
        }
        if let Err(error) = self
            .store
            .append(id, &LogEvent::new(now, EventKind::Blocked { reason }))
        {
            server_log::write((self.clock)(), &format!("{error:#}"));
        }
    }

    /// Whether a turn began in the pane since it opened: its busy mark said `turn` once.
    pub(super) fn turn_began(&mut self, key: &PaneKey) -> bool {
        if self.pane(key).began {
            return true;
        }
        let began = self.store.busy(&waiter_of(key)) == Busy::Turn;
        if began {
            self.pane_mut(key).began = true;
        }
        began
    }

    /// Appends Waiting { stall_question(its screen) } to each flow whose start stalled; reads the
    /// busy marks before the logs, since `saaio hook` writes a turn's events before it marks busy.
    pub(super) fn notice_stalled_starts(&mut self) {
        let now = Instant::now();
        let keys: Vec<PaneKey> = self
            .board
            .flows
            .iter()
            .filter(|flow| flow.state == State::Working)
            .map(|flow| PaneKey::Flow(flow.id))
            .collect();
        for key in &keys {
            self.turn_began(key);
        }
        let ids: Vec<FlowId> = self
            .board
            .flows
            .iter()
            .filter(|flow| {
                let key = PaneKey::Flow(flow.id);
                let pane = self.pane(&key);
                stalled(
                    flow,
                    pane.adapter,
                    self.host.status(&key),
                    pane.began,
                    pane.opened_at,
                    now,
                    self.timing.first_turn_grace,
                )
            })
            .map(|flow| flow.id)
            .collect();
        for id in ids {
            let key = PaneKey::Flow(id);
            if self
                .flow_now(&key)
                .is_none_or(|flow| flow.state != State::Working)
            {
                continue;
            }
            let tail = self.host.output_tail(&key, STALL_LINES, STALL_CHARS);
            let question = stall_question(tail.as_deref());
            let event = LogEvent::new((self.clock)(), EventKind::waiting(question));
            match self.store.append(id, &event) {
                Ok(()) => self.pane_mut(&key).waits_at_start = true,
                Err(error) => server_log::write((self.clock)(), &format!("{error:#}")),
            }
        }
    }
}

/// The question a stalled start waits on: STALLED_START, and what its pane shows below it.
fn stall_question(tail: Option<&str>) -> String {
    match tail {
        Some(tail) if !tail.is_empty() => format!("{STALLED_START}\n{tail}"),
        _ => STALLED_START.to_string(),
    }
}

/// The question a dialog before the first turn waits on: the startup dialog by its name, else by
/// what it needs, with the message its report gave in brackets.
pub(super) fn dialog_question(
    dialog: Option<&str>,
    need: Option<Need>,
    message: Option<&str>,
) -> String {
    let action = match need {
        Some(Need::Auth) => "sign in",
        _ => "answer it",
    };
    let dialog = match dialog {
        Some("trust") => "the folder trust dialog".to_string(),
        Some("hooks") => "the hooks review".to_string(),
        Some("update") => "the update prompt".to_string(),
        Some(name) => {
            let name: String = name.chars().take(DIALOG_CHARS).collect();
            format!("the {name} dialog")
        }
        None => match need {
            Some(Need::Permission) => "a permission dialog",
            Some(Need::Question) => "a question",
            Some(Need::Auth) => "a sign-in",
            None => "a dialog",
        }
        .to_string(),
    };
    match message {
        Some(message) if !message.is_empty() => {
            format!("{dialog} holds the first turn ({message}): {action} in its pane")
        }
        _ => format!("{dialog} holds the first turn: {action} in its pane"),
    }
}

/// A real worker pane ended while the latest flow state still says working or delegated.
fn exited_while_working(flow: &FlowView, status: Option<&PaneStatus>) -> bool {
    !flow.is_plain()
        && matches!(flow.state, State::Working | State::Delegated)
        && matches!(status, Some(PaneStatus::Exited { .. }))
}

/// True when a worker in a harness saaio hooks, opened at `opened_at`, began no turn (`began`)
/// within `grace` by `now` and still says working.
pub(super) fn stalled(
    flow: &FlowView,
    adapter: Option<Adapter>,
    status: Option<&PaneStatus>,
    began: bool,
    opened_at: Option<Instant>,
    now: Instant,
    grace: Duration,
) -> bool {
    adapter.is_some()
        && !began
        && status == Some(&PaneStatus::Running)
        && !flow.is_plain()
        && flow.state == State::Working
        && opened_at.is_some_and(|at| now.saturating_duration_since(at) >= grace)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{Event as LogEvent, Mode};
    use crate::fixtures;
    use crate::server::Timing;
    use crate::view::Workspace;

    fn flow() -> FlowView {
        let workspace = Workspace {
            window: Some("saaio-ui".into()),
            ..fixtures::workspace("worker", "codex")
        };
        fixtures::flow("worker", vec![LogEvent::new(1, workspace.into())], 2)
    }

    /// Whether `flow` in `adapter`'s harness, running, opened a grace ago, stalled.
    fn stalls(flow: &FlowView, adapter: Option<Adapter>, began: bool) -> bool {
        let grace = Timing::default().first_turn_grace;
        let opened = Instant::now();
        stalled(
            flow,
            adapter,
            Some(&PaneStatus::Running),
            began,
            Some(opened),
            opened + grace,
            grace,
        )
    }

    #[test]
    fn stalls_a_running_worker_of_either_harness_that_never_began_a_turn() {
        for adapter in [Adapter::ClaudeCode, Adapter::Codex] {
            assert!(stalls(&flow(), Some(adapter), false), "{adapter:?}");
        }
    }

    #[test]
    fn a_turn_that_began_or_a_session_without_an_adapter_never_stalls() {
        for adapter in [Adapter::ClaudeCode, Adapter::Codex] {
            assert!(!stalls(&flow(), Some(adapter), true), "{adapter:?}");
        }
        assert!(!stalls(&flow(), None, false));
    }

    #[test]
    fn only_a_working_worker_pane_that_runs_past_the_grace_stalls() {
        let grace = Timing::default().first_turn_grace;
        let opened = Instant::now();
        let now = opened + grace;
        let codex = Some(Adapter::Codex);
        let exited = PaneStatus::Exited { code: Some(0) };
        assert!(!stalled(
            &flow(),
            codex,
            Some(&exited),
            false,
            Some(opened),
            now,
            grace
        ));
        assert!(!stalled(
            &flow(),
            codex,
            None,
            false,
            Some(opened),
            now,
            grace
        ));
        let running = Some(&PaneStatus::Running);
        assert!(!stalled(&flow(), codex, running, false, None, now, grace));
        assert!(!stalled(
            &flow(),
            codex,
            running,
            false,
            Some(now),
            now,
            grace
        ));
        let mut plain = flow();
        plain.mode = Mode::Plain;
        assert!(!stalls(&plain, codex, false));
        let mut waiting = flow();
        waiting.state = State::Waiting;
        assert!(!stalls(&waiting, codex, false));
    }

    #[test]
    fn a_stall_quotes_what_its_pane_shows() {
        assert_eq!(
            stall_question(Some("Unknown command: /x\n>")),
            "no turn began after launch: see its pane\nUnknown command: /x\n>"
        );
        for blank in [Some(""), None] {
            assert_eq!(stall_question(blank), STALLED_START);
        }
    }

    #[test]
    fn only_an_exited_working_flow_needs_an_exit_blocker() {
        let exited = PaneStatus::Exited { code: Some(0) };
        assert!(exited_while_working(&flow(), Some(&exited)));
        let mut delegated = flow();
        delegated.state = State::Delegated;
        assert!(
            exited_while_working(&delegated, Some(&exited)),
            "its subagents died with it"
        );
        assert!(!exited_while_working(&flow(), Some(&PaneStatus::Running)));
        assert!(!exited_while_working(&flow(), None));
        let mut plain = flow();
        plain.mode = Mode::Plain;
        assert!(!exited_while_working(&plain, Some(&exited)));
        for state in [
            State::Idle,
            State::Waiting,
            State::Blocked,
            State::Done,
            State::Ended,
        ] {
            let mut stopped = flow();
            stopped.state = state;
            assert!(!exited_while_working(&stopped, Some(&exited)), "{state:?}");
        }
    }

    #[test]
    fn a_dialog_before_the_first_turn_says_what_it_needs() {
        assert_eq!(
            dialog_question(None, Some(Need::Permission), None),
            "a permission dialog holds the first turn: answer it in its pane"
        );
        assert_eq!(
            dialog_question(None, Some(Need::Question), None),
            "a question holds the first turn: answer it in its pane"
        );
        assert_eq!(
            dialog_question(None, Some(Need::Auth), None),
            "a sign-in holds the first turn: sign in in its pane"
        );
        assert_eq!(
            dialog_question(None, None, Some("")),
            "a dialog holds the first turn: answer it in its pane"
        );
    }

    #[test]
    fn a_dialog_names_the_message_its_report_gave() {
        assert_eq!(
            dialog_question(None, Some(Need::Permission), Some("trust this folder")),
            "a permission dialog holds the first turn (trust this folder): answer it in its pane"
        );
        assert_eq!(
            dialog_question(None, Some(Need::Auth), Some("log in to Codex")),
            "a sign-in holds the first turn (log in to Codex): sign in in its pane"
        );
    }

    #[test]
    fn a_startup_dialog_is_named() {
        let permission = Some(Need::Permission);
        assert_eq!(
            dialog_question(Some("trust"), permission, None),
            "the folder trust dialog holds the first turn: answer it in its pane"
        );
        assert_eq!(
            dialog_question(Some("hooks"), permission, None),
            "the hooks review holds the first turn: answer it in its pane"
        );
        assert_eq!(
            dialog_question(Some("update"), None, None),
            "the update prompt holds the first turn: answer it in its pane"
        );
        assert_eq!(
            dialog_question(Some("sign-in"), Some(Need::Auth), Some("log in")),
            "the sign-in dialog holds the first turn (log in): sign in in its pane"
        );
        assert_eq!(
            dialog_question(Some(&"x".repeat(100)), None, None),
            format!(
                "the {} dialog holds the first turn: answer it in its pane",
                "x".repeat(DIALOG_CHARS)
            )
        );
    }
}

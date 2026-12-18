//! A dialog that holds a running turn in a harness that runs no hook on it (agy): the session waits
//! while the status report says so

use super::Server;
use super::panes::waiter_of;
use super::startup::dialog_question;
use crate::adapter::{Adapter, cut};
use crate::event::EventKind;
use crate::program_status::{Need, Report, Status};
use crate::proto::PaneKey;
use crate::server_log;
use crate::store::Busy;
use crate::view::State;

impl Server {
    /// Follows the pane's last report: shows the dialog it names, or closes the one that is gone.
    pub(super) fn dialog_changed(&mut self, key: &PaneKey) {
        if !self.reports_dialogs(key) {
            return;
        }
        // Looked at on every report, so a turn that is over by the dialog's is known to have begun.
        self.turn_began(key);
        if self.blocked(key).is_some() {
            self.show_dialog(key);
        } else {
            self.close_dialog(key);
        }
    }

    /// Shows again every dialog an event since hid: a program reports a dialog once, and the hook of
    /// a Stop or of another tool call can run while a subagent's still stands.
    pub(super) fn show_dialogs(&mut self) {
        let open: Vec<PaneKey> = self
            .host
            .keys()
            .filter(|key| self.in_dialog(key))
            .copied()
            .collect();
        for key in &open {
            self.show_dialog(key);
        }
    }

    fn reports_dialogs(&self, key: &PaneKey) -> bool {
        self.pane(key).adapter.is_some_and(Adapter::reports_dialogs)
    }

    /// The pane's program ended: the dialog it stood in is gone.
    pub(super) fn end_dialog(&mut self, key: &PaneKey) {
        self.pane_mut(key).status = None;
        self.close_dialog(key);
    }

    /// Whether the pane shows a dialog, which an Enter typed into it would answer.
    pub(super) fn in_dialog(&self, key: &PaneKey) -> bool {
        self.reports_dialogs(key) && self.blocked(key).is_some()
    }

    /// The pane's last report when it is a dialog.
    fn blocked(&self, key: &PaneKey) -> Option<&Report> {
        let report = self.pane(key).status.as_ref()?;
        (report.status == Status::Blocked).then_some(report)
    }

    /// Records the session waiting on its dialog once a turn began in the pane (before that,
    /// `program_status` does), and keeps what it goes back to; nothing when it waits on something
    /// else already, such as the questions a hook reported. A Stop can have ended the turn while a
    /// subagent still ran: the dialog holds it as a turn again, which a Stop or a report ends.
    fn show_dialog(&mut self, key: &PaneKey) {
        let Some(asked) = self.blocked(key).map(asked) else {
            return;
        };
        if !self.turn_began(key) {
            return;
        }
        let Some((state, delegate)) = self.stands(key) else {
            return;
        };
        let shown = state == State::Waiting && self.pane(key).dialog.is_some();
        let back = back_to(state, delegate.as_deref());
        if back.is_none() && !shown {
            return;
        }
        let question = match &asked {
            EventKind::Waiting { question, .. } => question.clone(),
            _ => String::new(),
        };
        if self.record(key, asked) {
            server_log::write((self.clock)(), &format!("{key} waits: {question}"));
            if back.is_some() {
                self.pane_mut(key).dialog = back;
            }
        }
        // Looked at on every tick: a Stop hook marks the session idle only after its events.
        if self.pane(key).dialog.is_some() {
            self.hold_turn(key);
        }
    }

    /// Marks an idle session as running a turn again.
    fn hold_turn(&self, key: &PaneKey) {
        let waiter = waiter_of(key);
        if self.store.busy(&waiter) == Busy::Idle
            && let Err(error) = self.store.set_busy(&waiter, Busy::Turn)
        {
            server_log::write((self.clock)(), &format!("{error:#}"));
        }
    }

    /// Puts the session back where its dialog found it, unless something else moved it on.
    fn close_dialog(&mut self, key: &PaneKey) {
        let Some(back) = self.pane_mut(key).dialog.take() else {
            return;
        };
        if self
            .stands(key)
            .is_some_and(|(state, _)| state == State::Waiting)
        {
            self.record(key, back);
        }
    }

    /// Where the session stands now, and the delegate it waits for; None when it cannot be read, or
    /// while it waits on questions its hook recorded, which the hook of their answer ends.
    fn stands(&self, key: &PaneKey) -> Option<(State, Option<String>)> {
        match key {
            PaneKey::Flow(_) => self
                .flow_now(key)
                .filter(|flow| flow.questions.is_empty())
                .map(|flow| (flow.state, flow.delegate)),
            PaneKey::Master => self.store.master_turn().map(|turn| (turn.state, None)),
        }
    }
}

/// What a dialog waits on: the call a permission is for, in the program's words, else the dialog
/// itself.
fn asked(report: &Report) -> EventKind {
    let message = report
        .message
        .as_deref()
        .filter(|message| !message.is_empty());
    let permission = report.need == Some(Need::Permission);
    let question = match message {
        Some(message) if permission => format!("permission: {message}"),
        _ => dialog_question(None, report.need, message),
    };
    EventKind::Waiting {
        question: cut(&question),
        questions: Vec::new(),
        permission,
    }
}

/// What a session in `state` goes back to once its dialog closed; None for one a dialog does not
/// hold: it waits on something else, is blocked or is over.
fn back_to(state: State, delegate: Option<&str>) -> Option<EventKind> {
    match state {
        State::Delegated => Some(EventKind::Delegated {
            description: delegate.unwrap_or_default().to_string(),
        }),
        State::Working | State::Idle => Some(EventKind::Working),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blocked(need: Option<Need>, message: Option<&str>) -> Report {
        Report {
            status: Status::Blocked,
            need,
            message: message.map(String::from),
        }
    }

    #[test]
    fn a_permission_names_the_call_and_any_other_dialog_its_pane() {
        let call = "Approve Bash: echo hi > note.txt";
        assert_eq!(
            asked(&blocked(Some(Need::Permission), Some(call))),
            EventKind::Waiting {
                question: "permission: Approve Bash: echo hi > note.txt".into(),
                questions: Vec::new(),
                permission: true,
            }
        );
        assert_eq!(
            asked(&blocked(Some(Need::Permission), None)),
            EventKind::Waiting {
                question: "a permission dialog holds this worker: answer it in its pane".into(),
                questions: Vec::new(),
                permission: true,
            }
        );
        assert_eq!(
            asked(&blocked(Some(Need::Auth), Some("Sign in required"))),
            EventKind::waiting(
                "a sign-in holds this worker (Sign in required): sign in in its pane"
            )
        );
    }

    #[test]
    fn a_session_goes_back_to_its_delegate_or_to_work() {
        let delegated = EventKind::Delegated {
            description: "Runner".into(),
        };
        assert_eq!(back_to(State::Delegated, Some("Runner")), Some(delegated));
        assert_eq!(back_to(State::Working, None), Some(EventKind::Working));
        assert_eq!(back_to(State::Idle, None), Some(EventKind::Working));
        for state in [State::Waiting, State::Blocked, State::Done, State::Ended] {
            assert_eq!(back_to(state, None), None, "{state:?}");
        }
    }
}

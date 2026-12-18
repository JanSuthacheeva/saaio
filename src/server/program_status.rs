//! A program's status reports (OSC 7501): the last one kept, and the changes the hooks miss
//! recorded: a turn that ended in a way its harness runs no hook on, a dialog before a worker's
//! first turn, reported in the main record or in its own

use std::path::Path;

use anyhow::Result;

use super::Server;
use super::panes::waiter_of;
use super::startup::dialog_question;
use crate::adapter::{Adapter, INTERRUPTED, cut, turn_end};
use crate::event::{Event, EventKind};
use crate::fold;
use crate::id::FlowId;
use crate::program_status::{Need, Report, Startup, Status};
use crate::proto::PaneKey;
use crate::server_log;
use crate::store::Busy;
use crate::tail;
use crate::view::{FlowView, MasterTurn, State};

/// The reason of a failed turn whose transcript names none.
const FAILED: &str = "turn failed: see its pane";

impl Server {
    /// Keeps the pane's last report and acts on the change from the one before: a turn that ended
    /// without a hook, a dialog before a worker's first turn or, in `dialogs.rs`, inside one.
    pub(super) fn program_status(&mut self, key: &PaneKey, status: Option<Report>) {
        let pane = self.pane_mut(key);
        pane.rested |= status.as_ref().is_some_and(Report::at_rest);
        let before = std::mem::replace(&mut pane.status, status);
        let after = self.pane(key).status.clone();
        let (before, after) = (before.as_ref(), after.as_ref());
        let adapter = self.pane(key).adapter;
        if let Some(report) = after
            && report.at_rest()
            && ended_unhooked(before, report, adapter, self.store.busy(&waiter_of(key)))
        {
            self.end_turn(key, report);
        }
        if let (PaneKey::Flow(id), Some(report)) = (key, after)
            && report.status == Status::Blocked
            && blocked_at_start(
                before,
                after,
                adapter,
                self.flow_now(key).as_ref(),
                self.turn_began(key),
            )
        {
            self.wait_on_dialog(*id, None, report.need, report.message.as_deref());
        }
        self.dialog_changed(key);
    }

    /// A startup dialog's record: a blocked one before a worker's first turn waits on it, by name;
    /// the pane's main report stays as it is, and a clear does nothing, since the next dialog or
    /// the first turn ends the wait.
    pub(super) fn startup_dialog(&mut self, key: &PaneKey, startup: Startup) {
        let (PaneKey::Flow(id), Some(report)) = (key, startup.report) else {
            return;
        };
        if dialog_at_start(
            &report,
            self.pane(key).adapter,
            self.flow_now(key).as_ref(),
            self.turn_began(key),
            self.pane(key).waits_at_start,
        ) {
            self.wait_on_dialog(
                *id,
                Some(&startup.dialog),
                report.need,
                report.message.as_deref(),
            );
        }
    }

    /// Records the dialog a worker shows before its first turn: Waiting { dialog_question(dialog,
    /// need, message) } (when fold::changes says it shows).
    fn wait_on_dialog(
        &mut self,
        id: FlowId,
        dialog: Option<&str>,
        need: Option<Need>,
        message: Option<&str>,
    ) {
        let question = dialog_question(dialog, need, message);
        let key = PaneKey::Flow(id);
        if self.record(&key, EventKind::waiting(question.clone())) {
            self.pane_mut(&key).waits_at_start = true;
            server_log::write((self.clock)(), &format!("flow {id} waits: {question}"));
        }
    }

    /// Records how the turn that `report` says is over ended: in a flow's log what `ending` says,
    /// for the master its turn idle; the session idle. A dialog it ended in goes back to nothing.
    fn end_turn(&mut self, key: &PaneKey, report: &Report) {
        self.pane_mut(key).dialog = None;
        let ending = self.ending(key, report);
        let what = match &ending {
            EventKind::Blocked { reason } => reason.clone(),
            EventKind::Idle { note } => note.clone(),
            EventKind::Waiting { question, .. } => question.clone(),
            _ => String::new(),
        };
        self.record(
            key,
            match key {
                PaneKey::Flow(_) => ending,
                PaneKey::Master => EventKind::Idle { note: what.clone() },
            },
        );
        let now = (self.clock)();
        if let Err(error) = self.store.set_busy(&waiter_of(key), Busy::Idle) {
            server_log::write(now, &format!("{error:#}"));
        }
        server_log::write(now, &format!("{key}'s turn ended without a hook: {what}"));
    }

    /// What a turn over without a hook ended on: an error, as the transcript or else the report
    /// names it; its closing message; or the person's Esc.
    fn ending(&self, key: &PaneKey, report: &Report) -> EventKind {
        let message = report
            .message
            .as_deref()
            .filter(|message| !message.is_empty());
        match report.status {
            Status::Error => EventKind::Blocked {
                reason: self
                    .transcript_error(key)
                    .as_deref()
                    .or(message)
                    .map_or_else(
                        || FAILED.to_string(),
                        |error| cut(&format!("turn failed: {error}")),
                    ),
            },
            Status::Done => turn_end(message.unwrap_or_default()),
            Status::Idle | Status::Working | Status::Blocked => EventKind::Idle {
                note: INTERRUPTED.to_string(),
            },
        }
    }

    /// The error the pane's transcript says its last turn failed on, for a harness that writes it.
    fn transcript_error(&self, key: &PaneKey) -> Option<String> {
        let adapter = self.pane(key).adapter?;
        let transcript = self.flow_now(key)?.session?.transcript?;
        adapter.turn_error(Path::new(&transcript), |file, matches| {
            tail::last_line(file, matches, tail::CHUNK).unwrap_or_else(|error| {
                let file = file.display();
                server_log::write((self.clock)(), &format!("could not read {file}: {error}"));
                None
            })
        })
    }

    /// Records what a report says of a session, when it changes what shows: in a flow's log, or as
    /// where the master's turn stands. True when it did; a failure is logged.
    pub(super) fn record(&mut self, key: &PaneKey, kind: EventKind) -> bool {
        let now = (self.clock)();
        let recorded = match key {
            PaneKey::Flow(id) => self.record_event(*id, kind, now),
            PaneKey::Master => self.record_master(&kind, now),
        };
        match recorded {
            Ok(changed) => {
                if changed && *key == PaneKey::Master {
                    self.send_master();
                }
                changed
            }
            Err(error) => {
                server_log::write(now, &format!("could not record {key}'s status: {error:#}"));
                false
            }
        }
    }

    fn record_event(&self, id: FlowId, kind: EventKind, now: u64) -> Result<bool> {
        let changes = fold::changes(id, &self.store.events(id)?, &kind, now);
        if changes {
            self.store.append(id, &Event::new(now, kind))?;
        }
        Ok(changes)
    }

    fn record_master(&self, kind: &EventKind, now: u64) -> Result<bool> {
        let Some(state) = fold::master_state(std::slice::from_ref(kind)) else {
            return Ok(false);
        };
        let changes = self.store.master_turn().map(|turn| turn.state) != Some(state);
        if changes {
            self.store.set_master_turn(&MasterTurn { state, at: now })?;
        }
        Ok(changes)
    }

    /// The flow behind a pane, folded from its log now (the board may be a tick behind the
    /// hooks); None for the master and a flow whose log cannot be read.
    pub(super) fn flow_now(&self, key: &PaneKey) -> Option<FlowView> {
        let PaneKey::Flow(id) = key else {
            return None;
        };
        let events = self.store.events(*id).ok()?;
        fold::fold(*id, &events, None, (self.clock)())
    }
}

/// True when `after` ends a turn the hooks say still runs, in a way its harness runs no hook on: at
/// rest right after working or blocked. An error also ends one the server typed or launched that no
/// hook began yet.
fn ended_unhooked(
    before: Option<&Report>,
    after: &Report,
    adapter: Option<Adapter>,
    busy: Busy,
) -> bool {
    let runs = match busy {
        Busy::Turn => true,
        Busy::Typed => after.status == Status::Error,
        Busy::Idle => false,
    };
    runs && adapter.is_some_and(|adapter| adapter.ends_unhooked(after.status))
        && before.is_some_and(|report| !report.at_rest())
}

/// True when `after` is a dialog a worker in a harness saaio hooks shows before its first turn
/// (`began` false): blocked, not blocked before, its flow working; a report the harness sends at
/// every start (`Adapter::holds_start`) counts as neither.
fn blocked_at_start(
    before: Option<&Report>,
    after: Option<&Report>,
    adapter: Option<Adapter>,
    flow: Option<&FlowView>,
    began: bool,
) -> bool {
    let Some(adapter) = adapter else {
        return false;
    };
    let holds =
        |report: &Report| report.status == Status::Blocked && adapter.holds_start(report.need);
    !began
        && !before.is_some_and(holds)
        && after.is_some_and(holds)
        && flow.is_some_and(|flow| !flow.is_plain() && flow.state == State::Working)
}

/// True when a startup dialog's `report` holds a worker in a harness saaio hooks before its first
/// turn (`began` false): blocked, its flow working or waiting on what the server recorded since
/// the pane opened (`waits_at_start`), such as the dialog before it.
fn dialog_at_start(
    report: &Report,
    adapter: Option<Adapter>,
    flow: Option<&FlowView>,
    began: bool,
    waits_at_start: bool,
) -> bool {
    adapter.is_some()
        && !began
        && report.status == Status::Blocked
        && flow.is_some_and(|flow| {
            !flow.is_plain()
                && match flow.state {
                    State::Working => true,
                    State::Waiting => waits_at_start,
                    _ => false,
                }
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{Event as LogEvent, Mode};
    use crate::fixtures;
    use crate::view::Workspace;

    fn report(status: Status) -> Report {
        Report {
            status,
            need: None,
            message: None,
        }
    }

    const ALL: [Status; 5] = [
        Status::Idle,
        Status::Working,
        Status::Blocked,
        Status::Done,
        Status::Error,
    ];

    /// The reports that end a turn marked `busy` right after `before`.
    fn endings(before: Option<Status>, adapter: Option<Adapter>, busy: Busy) -> Vec<Status> {
        let before = before.map(report);
        ALL.into_iter()
            .filter(|after| ended_unhooked(before.as_ref(), &report(*after), adapter, busy))
            .collect()
    }

    #[test]
    fn a_rest_right_after_working_or_blocked_ends_a_turn_no_hook_ended() {
        for before in [Status::Working, Status::Blocked] {
            let ends = |adapter| endings(Some(before), Some(adapter), Busy::Turn);
            assert_eq!(ends(Adapter::Codex), [Status::Error], "{before:?}");
            assert_eq!(
                ends(Adapter::Agy),
                [Status::Idle, Status::Done, Status::Error],
                "{before:?}"
            );
            assert_eq!(ends(Adapter::ClaudeCode), [], "{before:?}");
        }
    }

    #[test]
    fn a_rest_after_a_rest_ends_nothing() {
        for before in [
            None,
            Some(Status::Idle),
            Some(Status::Done),
            Some(Status::Error),
        ] {
            for adapter in [Adapter::Codex, Adapter::Agy] {
                assert_eq!(endings(before, Some(adapter), Busy::Turn), [], "{before:?}");
            }
        }
    }

    #[test]
    fn a_session_without_an_adapter_never_ends_a_turn() {
        assert_eq!(endings(Some(Status::Working), None, Busy::Turn), []);
    }

    #[test]
    fn only_an_error_ends_a_typed_turn_and_nothing_one_that_a_hook_ended() {
        for adapter in [Adapter::Codex, Adapter::Agy] {
            let ends = |busy| endings(Some(Status::Working), Some(adapter), busy);
            assert_eq!(ends(Busy::Typed), [Status::Error], "{adapter:?}");
            assert_eq!(ends(Busy::Idle), [], "{adapter:?}");
        }
    }

    fn starting() -> FlowView {
        let workspace = Workspace {
            window: Some("saaio-ui".into()),
            ..fixtures::workspace("worker", "codex")
        };
        fixtures::flow("worker", vec![LogEvent::new(1, workspace.into())], 2)
    }

    fn blocked() -> Report {
        Report {
            need: Some(Need::Auth),
            ..report(Status::Blocked)
        }
    }

    #[test]
    fn a_worker_of_either_harness_blocked_before_its_first_turn_waits_on_the_dialog() {
        for adapter in [Adapter::ClaudeCode, Adapter::Codex] {
            for before in [
                None,
                Some(report(Status::Idle)),
                Some(report(Status::Working)),
            ] {
                assert!(
                    blocked_at_start(
                        before.as_ref(),
                        Some(&blocked()),
                        Some(adapter),
                        Some(&starting()),
                        false,
                    ),
                    "{adapter:?} {before:?}"
                );
            }
        }
    }

    #[test]
    fn only_a_new_block_waits() {
        let codex = Some(Adapter::Codex);
        assert!(!blocked_at_start(
            Some(&report(Status::Blocked)),
            Some(&blocked()),
            codex,
            Some(&starting()),
            false,
        ));
        for after in [Status::Idle, Status::Working, Status::Done, Status::Error] {
            assert!(
                !blocked_at_start(None, Some(&report(after)), codex, Some(&starting()), false),
                "{after:?}"
            );
        }
        assert!(!blocked_at_start(
            None,
            None,
            codex,
            Some(&starting()),
            false
        ));
    }

    #[test]
    fn a_dialog_inside_a_turn_that_began_never_waits_on_it() {
        for adapter in [Adapter::ClaudeCode, Adapter::Codex] {
            assert!(
                !blocked_at_start(
                    None,
                    Some(&blocked()),
                    Some(adapter),
                    Some(&starting()),
                    true
                ),
                "{adapter:?}"
            );
        }
    }

    #[test]
    fn a_waiting_or_plain_flow_and_a_session_without_an_adapter_never_wait_on_it() {
        let mut waiting = starting();
        waiting.state = State::Waiting;
        let mut plain = starting();
        plain.mode = Mode::Plain;
        for flow in [Some(&waiting), Some(&plain), None] {
            assert!(
                !blocked_at_start(None, Some(&blocked()), Some(Adapter::Codex), flow, false),
                "{flow:?}"
            );
        }
        assert!(!blocked_at_start(
            None,
            Some(&blocked()),
            None,
            Some(&starting()),
            false
        ));
    }

    #[test]
    fn agys_sign_in_report_at_every_start_holds_nothing_but_a_dialog_after_it_does() {
        let sign_in = Report {
            need: Some(Need::Auth),
            ..blocked()
        };
        let trust = Report {
            need: Some(Need::Permission),
            ..blocked()
        };
        let holds = |before: Option<&Report>, after: &Report, adapter| {
            blocked_at_start(before, Some(after), Some(adapter), Some(&starting()), false)
        };

        assert!(!holds(None, &sign_in, Adapter::Agy));
        assert!(holds(Some(&sign_in), &trust, Adapter::Agy));
        assert!(!holds(Some(&trust), &trust, Adapter::Agy), "said once");
        assert!(holds(None, &sign_in, Adapter::Codex));
    }

    #[test]
    fn a_startup_dialog_holds_a_working_or_waiting_worker_before_its_first_turn() {
        let mut waiting = starting();
        waiting.state = State::Waiting;
        for adapter in [Adapter::ClaudeCode, Adapter::Codex] {
            for flow in [starting(), waiting.clone()] {
                assert!(
                    dialog_at_start(&blocked(), Some(adapter), Some(&flow), false, true),
                    "{adapter:?} {:?}",
                    flow.state
                );
            }
            assert!(dialog_at_start(
                &blocked(),
                Some(adapter),
                Some(&starting()),
                false,
                false
            ));
        }
    }

    #[test]
    fn a_startup_dialog_keeps_a_wait_the_server_did_not_record_since_the_pane_opened() {
        let mut waiting = starting();
        waiting.state = State::Waiting;
        assert!(!dialog_at_start(
            &blocked(),
            Some(Adapter::Codex),
            Some(&waiting),
            false,
            false
        ));
    }

    #[test]
    fn a_startup_dialog_holds_nothing_after_the_first_turn_or_outside_a_worker() {
        let codex = Some(Adapter::Codex);
        assert!(!dialog_at_start(
            &blocked(),
            codex,
            Some(&starting()),
            true,
            true
        ));
        for status in [Status::Idle, Status::Working, Status::Done, Status::Error] {
            assert!(
                !dialog_at_start(&report(status), codex, Some(&starting()), false, true),
                "{status:?}"
            );
        }
        let mut blocked_flow = starting();
        blocked_flow.state = State::Blocked;
        let mut plain = starting();
        plain.mode = Mode::Plain;
        for flow in [Some(&blocked_flow), Some(&plain), None] {
            assert!(
                !dialog_at_start(&blocked(), codex, flow, false, true),
                "{flow:?}"
            );
        }
        assert!(!dialog_at_start(
            &blocked(),
            None,
            Some(&starting()),
            false,
            true
        ));
    }
}

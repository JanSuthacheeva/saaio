//! A program's status reports (OSC 7501): the last one kept, and the changes the hooks miss
//! recorded: a turn an Esc ended, a turn that failed, a dialog before a worker's first turn,
//! reported in the main record or in its own

use std::path::Path;

use super::Server;
use super::panes::waiter_of;
use super::startup::dialog_question;
use crate::adapter::{Adapter, cut};
use crate::event::{Event, EventKind};
use crate::fold;
use crate::id::FlowId;
use crate::program_status::{Need, Report, Startup, Status};
use crate::proto::PaneKey;
use crate::server_log;
use crate::store::Busy;
use crate::tail;
use crate::view::{FlowView, MasterTurn, State};

/// The note an interrupted turn's Idle carries, as Codex's Interrupt hook writes it.
const INTERRUPTED: &str = "interrupted";
/// The reason of a failed turn whose transcript names none.
const FAILED: &str = "turn failed: see its pane";

impl Server {
    /// Keeps the pane's last report and acts on the change from the one before: an interrupt, a
    /// failed turn, a dialog before a worker's first turn.
    pub(super) fn program_status(&mut self, key: &PaneKey, status: Option<Report>) {
        let before = std::mem::replace(&mut self.pane_mut(key).status, status);
        let after = self.pane(key).status.clone();
        let (before, after) = (before.as_ref(), after.as_ref());
        let adapter = self.pane(key).adapter;
        let idle = after.is_some_and(|report| report.status == Status::Idle);
        if idle && interrupted(before, after, adapter, self.store.busy(&waiter_of(key))) {
            self.interrupt(key);
        }
        let error = after.is_some_and(|report| report.status == Status::Error);
        if error && failed_turn(before, after, adapter, self.store.busy(&waiter_of(key))) {
            self.fail_turn(key);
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
        let now = (self.clock)();
        let question = dialog_question(dialog, need, message);
        let kind = EventKind::waiting(question.clone());
        let recorded = self.store.events(id).and_then(|events| {
            if fold::changes(id, &events, &kind, now) {
                self.store.append(id, &Event::new(now, kind))
            } else {
                Ok(())
            }
        });
        match recorded {
            Ok(()) => {
                self.pane_mut(&PaneKey::Flow(id)).waits_at_start = true;
                server_log::write(now, &format!("flow {id} waits: {question}"));
            }
            Err(error) => server_log::write(
                now,
                &format!("could not record flow {id} as waiting: {error:#}"),
            ),
        }
    }

    /// Records the turn that failed: Blocked { "turn failed: …" } in a flow's log (when
    /// fold::changes says it shows), master.turn idle for the master; the session idle.
    fn fail_turn(&mut self, key: &PaneKey) {
        let now = (self.clock)();
        let transcript = self
            .flow_now(key)
            .and_then(|flow| flow.session)
            .and_then(|session| session.transcript);
        let message = match (self.pane(key).adapter, transcript) {
            (Some(adapter), Some(transcript)) => {
                adapter.turn_error(Path::new(&transcript), |file, matches| {
                    tail::last_line(file, matches, tail::CHUNK).unwrap_or_else(|error| {
                        let file = file.display();
                        server_log::write(now, &format!("could not read {file}: {error}"));
                        None
                    })
                })
            }
            _ => None,
        };
        let reason = message.map_or_else(
            || FAILED.to_string(),
            |message| cut(&format!("turn failed: {message}")),
        );
        let recorded = match key {
            PaneKey::Flow(id) => {
                let kind = EventKind::Blocked {
                    reason: reason.clone(),
                };
                self.store.events(*id).and_then(|events| {
                    if fold::changes(*id, &events, &kind, now) {
                        self.store.append(*id, &Event::new(now, kind))
                    } else {
                        Ok(())
                    }
                })
            }
            PaneKey::Master => self.store.set_master_turn(&MasterTurn {
                state: State::Idle,
                at: now,
            }),
        };
        if let Err(error) = recorded {
            server_log::write(now, &format!("could not record {key} as failed: {error:#}"));
        }
        if let Err(error) = self.store.set_busy(&waiter_of(key), Busy::Idle) {
            server_log::write(now, &format!("{error:#}"));
        }
        server_log::write(now, &format!("{key}'s turn failed: {reason}"));
        if *key == PaneKey::Master {
            self.send_master();
        }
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

    /// Records the turn an Esc ended: Idle { note: "interrupted" } in a flow's log (when
    /// fold::changes says it shows), master.turn idle for the master, the session idle.
    fn interrupt(&mut self, key: &PaneKey) {
        let now = (self.clock)();
        let recorded = match key {
            PaneKey::Flow(id) => {
                let kind = EventKind::Idle {
                    note: INTERRUPTED.to_string(),
                };
                self.store.events(*id).and_then(|events| {
                    if fold::changes(*id, &events, &kind, now) {
                        self.store.append(*id, &Event::new(now, kind))
                    } else {
                        Ok(())
                    }
                })
            }
            PaneKey::Master => self.store.set_master_turn(&MasterTurn {
                state: State::Idle,
                at: now,
            }),
        };
        if let Err(error) = recorded {
            server_log::write(
                now,
                &format!("could not record {key} as interrupted: {error:#}"),
            );
        }
        if let Err(error) = self.store.set_busy(&waiter_of(key), Busy::Idle) {
            server_log::write(now, &format!("{error:#}"));
        }
        server_log::write(now, &format!("{key} was interrupted: idle"));
        if *key == PaneKey::Master {
            self.send_master();
        }
    }
}

/// True when `after` ends a turn the hooks say still runs: idle right after working or
/// blocked, in a harness that runs no hook on an interrupt.
fn interrupted(
    before: Option<&Report>,
    after: Option<&Report>,
    adapter: Option<Adapter>,
    busy: Busy,
) -> bool {
    adapter.is_some_and(|adapter| !adapter.hooks_interrupt())
        && busy == Busy::Turn
        && before.is_some_and(|report| !report.at_rest())
        && after.is_some_and(|report| report.status == Status::Idle)
}

/// True when `after` ends a turn the hooks say still runs on an error: error right after working
/// or blocked, in a session with an adapter (any harness; a plain session never).
fn failed_turn(
    before: Option<&Report>,
    after: Option<&Report>,
    adapter: Option<Adapter>,
    busy: Busy,
) -> bool {
    adapter.is_some()
        && busy == Busy::Turn
        && before.is_some_and(|report| !report.at_rest())
        && after.is_some_and(|report| report.status == Status::Error)
}

/// True when `after` is a dialog a worker in a harness saaio hooks shows before its first turn
/// (`began` false): blocked, not blocked before, its flow working.
fn blocked_at_start(
    before: Option<&Report>,
    after: Option<&Report>,
    adapter: Option<Adapter>,
    flow: Option<&FlowView>,
    began: bool,
) -> bool {
    adapter.is_some()
        && !began
        && before.is_none_or(|report| report.status != Status::Blocked)
        && after.is_some_and(|report| report.status == Status::Blocked)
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

    #[test]
    fn idle_right_after_working_or_blocked_ends_a_claude_code_turn() {
        for before in [Status::Working, Status::Blocked] {
            assert!(interrupted(
                Some(&report(before)),
                Some(&report(Status::Idle)),
                Some(Adapter::ClaudeCode),
                Busy::Turn,
            ));
        }
    }

    #[test]
    fn only_idle_ends_it_never_done_working_or_a_clear() {
        for after in [
            Some(report(Status::Done)),
            Some(report(Status::Error)),
            Some(report(Status::Working)),
            Some(report(Status::Blocked)),
            None,
        ] {
            assert!(
                !interrupted(
                    Some(&report(Status::Working)),
                    after.as_ref(),
                    Some(Adapter::ClaudeCode),
                    Busy::Turn,
                ),
                "{after:?}"
            );
        }
    }

    #[test]
    fn idle_after_rest_or_nothing_ends_nothing() {
        for before in [
            None,
            Some(report(Status::Idle)),
            Some(report(Status::Done)),
            Some(report(Status::Error)),
        ] {
            assert!(
                !interrupted(
                    before.as_ref(),
                    Some(&report(Status::Idle)),
                    Some(Adapter::ClaudeCode),
                    Busy::Turn,
                ),
                "{before:?}"
            );
        }
    }

    #[test]
    fn ends_only_a_turn_the_hooks_say_runs() {
        for busy in [Busy::Idle, Busy::Typed] {
            assert!(
                !interrupted(
                    Some(&report(Status::Working)),
                    Some(&report(Status::Idle)),
                    Some(Adapter::ClaudeCode),
                    busy,
                ),
                "{busy:?}"
            );
        }
    }

    #[test]
    fn leaves_harnesses_with_an_interrupt_hook_and_plain_sessions_alone() {
        for adapter in [Some(Adapter::Codex), None] {
            assert!(
                !interrupted(
                    Some(&report(Status::Working)),
                    Some(&report(Status::Idle)),
                    adapter,
                    Busy::Turn,
                ),
                "{adapter:?}"
            );
        }
    }

    #[test]
    fn error_right_after_working_or_blocked_fails_a_turn_in_any_harness() {
        for adapter in [Adapter::ClaudeCode, Adapter::Codex] {
            for before in [Status::Working, Status::Blocked] {
                assert!(
                    failed_turn(
                        Some(&report(before)),
                        Some(&report(Status::Error)),
                        Some(adapter),
                        Busy::Turn,
                    ),
                    "{adapter:?} {before:?}"
                );
            }
        }
    }

    #[test]
    fn only_an_error_after_a_running_turn_fails_it() {
        for before in [
            None,
            Some(report(Status::Idle)),
            Some(report(Status::Done)),
            Some(report(Status::Error)),
        ] {
            assert!(
                !failed_turn(
                    before.as_ref(),
                    Some(&report(Status::Error)),
                    Some(Adapter::Codex),
                    Busy::Turn,
                ),
                "{before:?}"
            );
        }
        for after in [Status::Idle, Status::Done, Status::Working, Status::Blocked] {
            assert!(
                !failed_turn(
                    Some(&report(Status::Working)),
                    Some(&report(after)),
                    Some(Adapter::Codex),
                    Busy::Turn,
                ),
                "{after:?}"
            );
        }
        assert!(!failed_turn(
            Some(&report(Status::Working)),
            None,
            Some(Adapter::Codex),
            Busy::Turn,
        ));
    }

    #[test]
    fn a_plain_session_never_fails_a_turn() {
        assert!(!failed_turn(
            Some(&report(Status::Working)),
            Some(&report(Status::Error)),
            None,
            Busy::Turn,
        ));
    }

    #[test]
    fn the_recorded_done_and_interrupted_turns_never_fail() {
        for ending in [Status::Done, Status::Idle] {
            let turn = [Status::Idle, Status::Working, ending];
            for pair in turn.windows(2) {
                assert!(!failed_turn(
                    Some(&report(pair[0])),
                    Some(&report(pair[1])),
                    Some(Adapter::Codex),
                    Busy::Turn,
                ));
            }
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
    fn an_error_fails_only_a_turn_the_hooks_say_runs() {
        for busy in [Busy::Idle, Busy::Typed] {
            assert!(
                !failed_turn(
                    Some(&report(Status::Working)),
                    Some(&report(Status::Error)),
                    Some(Adapter::ClaudeCode),
                    busy,
                ),
                "{busy:?}"
            );
        }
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

//! A flow's events folded into its `FlowView`, views into the sorted `Board`, a name into a flow

use std::path::Path;

use crate::event::{Event, EventKind, Mode, ServiceStatus};
use crate::id::FlowId;
use crate::live::Live;
use crate::store::FlowLog;
use crate::text;
use crate::view::{
    Board, ContextUse, FlowView, ReviewCount, Services, Session, SetupRun, State, Step, StepStatus,
    Tasks, TimelineEntry, Tone, TurnWait, VIEW_VERSION, Workspace,
};
use crate::workflow::Phase;
use crate::workflow::Workflow;

/// A flow with a heartbeat older than this, not done or ended, is not responding.
pub const SILENT_AFTER_MS: u64 = 90_000;
/// A permission request answered, or its tool finished, within this never shows as waiting.
const PERMISSION_GRACE_MS: u64 = 3_000;

/// One flow's view at `now`; None when the log has no Started event to name it.
pub fn fold<'a>(
    id: FlowId,
    events: impl IntoIterator<Item = &'a Event>,
    last_beat: Option<u64>,
    now: u64,
) -> Option<FlowView> {
    let mut events = events.into_iter();
    let (started, at) = events.by_ref().find_map(|event| match &event.kind {
        started @ EventKind::Started { .. } => Some((started, event.at)),
        _ => None,
    })?;
    let mut folding = Folding::new(id, started, at);
    for event in events {
        folding.apply(event);
    }
    let mut view = folding.finish(now);
    let is_silent = last_beat.is_some_and(|beat| now.saturating_sub(beat) > SILENT_AFTER_MS);
    if is_silent && !view.is_finished() {
        view.state = State::NotResponding;
    }
    Some(view)
}

/// True when appending `kind` changes what the flow shows: its state, phase, blocker, delegate,
/// tasks, review, merge request and its merge, decisions, answer, session or dialog; every message
/// and typed line does. Adapters skip the rest, so a log does not grow by a line for every tool call.
pub fn changes(id: FlowId, events: &[Event], kind: &EventKind, now: u64) -> bool {
    if matches!(
        kind,
        EventKind::Message { .. } | EventKind::Typed { .. } | EventKind::PermissionPending { .. }
    ) {
        return true;
    }
    // A quick PostToolUse must be recorded even though pending was never shown as waiting.
    let comparison_at = if matches!(kind, EventKind::Working) {
        now.saturating_add(PERMISSION_GRACE_MS)
    } else {
        now
    };
    let Some(before) = fold(id, events, None, comparison_at) else {
        return true;
    };
    let next = Event::new(now, kind.clone());
    let Some(after) = fold(id, events.iter().chain([&next]), None, comparison_at) else {
        return true;
    };
    shown(&before) != shown(&after)
}

/// What a flow shows that an event can change.
fn shown(view: &FlowView) -> impl PartialEq + '_ {
    (
        view.state,
        view.phase.as_ref(),
        view.blocker.as_deref(),
        view.delegate.as_deref(),
        view.tasks,
        view.review,
        view.merge_request.as_deref(),
        view.merged,
        &view.decisions,
        view.timeline.last().map(|entry| entry.text.as_str()),
        (
            view.answer.as_deref(),
            view.session.as_ref(),
            &view.questions,
            view.turn.as_ref(),
        ),
    )
}

/// Every log that names its flow, folded at `now`.
pub fn views(logs: &[FlowLog], now: u64) -> Vec<FlowView> {
    logs.iter()
        .filter_map(|log| {
            let view = fold(log.id, &log.events, log.beat, now)?;
            Some(with_live(view, &log.live))
        })
        .collect()
}

/// The view with what its session does now: the call only while it works or delegated and waits
/// for no turn, the context use until the flow is finished.
fn with_live(mut view: FlowView, live: &Live) -> FlowView {
    let runs = matches!(view.state, State::Working | State::Delegated) && view.turn.is_none();
    if runs {
        view.call = live.call.as_ref().map(|call| call.text.clone());
    }
    if !view.is_finished() {
        view.context = live.context.map(|context| ContextUse {
            percent: context.percent,
            tokens: context.tokens,
        });
    }
    view
}

/// Sorted: needs you, ready (idle), running, finished; newest change first within each group.
pub fn board(mut flows: Vec<FlowView>, now: u64) -> Board {
    flows.sort_by_key(|flow| (flow.group(), std::cmp::Reverse(flow.changed_at)));
    Board {
        version: VIEW_VERSION,
        now,
        count: flows.len(),
        needs_you: flows.iter().filter(|flow| flow.needs_you()).count(),
        flows,
    }
}

/// The flow a name or id means: an exact id, else the unfinished flow of that name,
/// else the most recent finished one of that name.
pub fn resolve<'a>(flows: &'a [FlowView], name_or_id: &str) -> Option<&'a FlowView> {
    let id = FlowId::parse(name_or_id).ok();
    let named = || flows.iter().filter(|flow| flow.name == name_or_id);
    flows
        .iter()
        .find(|flow| Some(flow.id) == id)
        .or_else(|| {
            named()
                .filter(|flow| !flow.is_finished())
                .max_by_key(|flow| flow.changed_at)
        })
        .or_else(|| named().max_by_key(|flow| flow.changed_at))
}

/// The state the last of `kinds` that says one puts the master in: Working, Delegated,
/// Waiting, Idle, Blocked or Ended; None when none says one (Answer, Session, Phase, ...).
pub fn master_state(kinds: &[EventKind]) -> Option<State> {
    kinds.iter().rev().find_map(|kind| match kind {
        EventKind::Working => Some(State::Working),
        EventKind::Delegated { .. } => Some(State::Delegated),
        EventKind::Waiting { .. } => Some(State::Waiting),
        EventKind::Idle { .. } => Some(State::Idle),
        EventKind::Blocked { .. } => Some(State::Blocked),
        EventKind::Ended => Some(State::Ended),
        _ => None,
    })
}

#[derive(Debug)]
struct Folding {
    view: FlowView,
    phases: Vec<Phase>,
    /// By position in phases.
    durations: Vec<Option<u64>>,
    entered: Vec<bool>,
    phase_since: u64,
    stopped_at: Option<u64>,
    /// An Ended event occurred; later forge updates cannot revive the worker.
    ended: bool,
    /// The turn the current phase began in has ended: the person had the flow back since.
    turn_ended: bool,
    pending_permission: Option<(u64, String)>,
    /// The worker itself said it works: a new flow folds as Working before it says anything.
    reported_working: bool,
}

impl Folding {
    /// From the flow's started event.
    fn new(id: FlowId, started: &EventKind, at: u64) -> Folding {
        let EventKind::Started {
            name,
            request,
            mode,
            phases,
            kind,
            workflow,
            prompt,
            merges,
        } = started
        else {
            unreachable!("a flow folds from its started event");
        };
        let mode = *mode;
        let view = FlowView {
            id,
            name: name.clone(),
            request: request.clone(),
            mode,
            kind: kind.clone(),
            workflow: workflow.clone(),
            prompt: prompt.clone(),
            merges: *merges,
            phase: None,
            // A plain session opens at an empty prompt; a flow's agent starts on its request.
            state: if mode == Mode::Plain {
                State::Idle
            } else {
                State::Working
            },
            blocker: None,
            delegate: None,
            tasks: None,
            review: None,
            merge_request: None,
            merged: false,
            merged_into: None,
            decisions: Vec::new(),
            steps: Vec::new(),
            timeline: vec![entry(at, "started".to_string(), Tone::Neutral)],
            started_at: at,
            changed_at: at,
            workspace: None,
            answer: None,
            session: None,
            questions: Vec::new(),
            permission: false,
            services: None,
            turn: None,
            setup: None,
            call: None,
            context: None,
        };
        let phases = match (workflow, phases) {
            (Some(workflow), _) => workflow.phases(),
            (None, Some(phases)) => phases.clone(),
            (None, None) => Workflow::builtin().phases(),
        };
        Folding {
            view,
            durations: vec![None; phases.len()],
            entered: vec![false; phases.len()],
            phases,
            phase_since: at,
            stopped_at: None,
            ended: false,
            turn_ended: false,
            pending_permission: None,
            reported_working: false,
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one flat match over every event kind"
    )]
    fn apply(&mut self, event: &Event) {
        // A merge fixes the final workflow phase, though the worker can still ask or work.
        if self.view.merged && matches!(event.kind, EventKind::Phase { .. }) {
            return;
        }
        // An ended worker cannot restart through a late hook. Forge metadata may still change.
        if self.ended
            && matches!(
                event.kind,
                EventKind::Phase { .. }
                    | EventKind::Working
                    | EventKind::Delegated { .. }
                    | EventKind::Waiting { .. }
                    | EventKind::PermissionPending { .. }
                    | EventKind::Idle { .. }
                    | EventKind::Blocked { .. }
                    | EventKind::Setup { .. }
                    | EventKind::Edited { .. }
            )
        {
            return;
        }
        let before = (
            self.view.state,
            self.view.phase.clone(),
            self.view.blocker.clone(),
        );
        let at = event.at;
        match &event.kind {
            EventKind::Started { .. } => {}
            EventKind::Phase { phase } => {
                if let Some(position) = self.position(phase)
                    && self.view.phase.as_ref() != Some(&self.phases[position])
                {
                    // A skill after the merge request opened works on: the clock runs again.
                    self.resume(at);
                    self.enter(position, at);
                    // A delegate can start the phase itself, as a review in a fresh agent does.
                    if self.view.state != State::Delegated {
                        self.view.state = State::Working;
                        self.view.delegate = None;
                    }
                    let text = format!("phase: {}", self.phases[position].name());
                    self.note(at, text, Tone::Progress);
                }
            }
            EventKind::Working => {
                self.pending_permission = None;
                if self.view.phase.is_none() && self.starts_unasked() {
                    self.enter(0, at);
                    let text = format!("phase: {}", self.phases[0].name());
                    self.note(at, text, Tone::Progress);
                }
                // A flow that merges nothing works again on a follow-up: its phase's clock too.
                if self.view.state == State::Done && !self.view.merges {
                    self.resume(at);
                }
                if matches!(self.view.state, State::Waiting | State::Blocked) {
                    self.note(at, "answered".to_string(), Tone::Progress);
                }
                self.view.state = State::Working;
                self.view.delegate = None;
                self.reported_working = true;
            }
            EventKind::Delegated { description } => {
                self.reported_working = true;
                self.view.state = State::Delegated;
                self.view.delegate = Some(description.clone());
            }
            EventKind::Waiting {
                question,
                questions,
                permission,
            } => {
                self.pending_permission = None;
                self.view.questions.clone_from(questions);
                self.view.permission = *permission;
                self.stop_for(State::Waiting, question, at, "waiting", Tone::Attention);
            }
            EventKind::PermissionPending { question } => {
                self.pending_permission = Some((at, question.clone()));
            }
            EventKind::Idle { note } if !self.view.merges => {
                self.pending_permission = None;
                if self.view.state != State::Done {
                    self.view.changed_at = at;
                    self.view.state = State::Done;
                    self.view.delegate = None;
                    self.stopped_at.get_or_insert(at);
                    self.note(at, format!("answered: {note}"), Tone::Success);
                }
            }
            EventKind::Idle { note } => {
                self.pending_permission = None;
                let text = format!("idle: {note}");
                let same = self.view.state == State::Idle
                    && self.view.timeline.last().map(|entry| &entry.text) == Some(&text);
                if !same {
                    self.view.changed_at = at;
                    self.view.state = State::Idle;
                    self.view.delegate = None;
                    self.note(at, text, Tone::Neutral);
                }
            }
            EventKind::Blocked { reason } => {
                self.pending_permission = None;
                self.stop_for(State::Blocked, reason, at, "blocked", Tone::Problem);
            }
            EventKind::Decision { text } => {
                if !self.view.decisions.contains(text) {
                    self.view.decisions.push(text.clone());
                    self.note(at, format!("decided: {text}"), Tone::Neutral);
                }
            }
            EventKind::Tasks { done, total } => {
                self.view.tasks = Some(Tasks {
                    done: *done,
                    total: *total,
                });
            }
            EventKind::Review { fixed, open } => {
                let review = ReviewCount {
                    fixed: *fixed,
                    open: *open,
                };
                self.view.review = Some(review);
                let tone = if *open > 0 {
                    Tone::Attention
                } else {
                    Tone::Progress
                };
                self.note(at, format!("review: {review}"), tone);
            }
            EventKind::MergeRequest { url } => {
                self.pending_permission = None;
                self.open_merge_request(url, at);
                self.note(at, "MR opened".to_string(), Tone::Success);
            }
            EventKind::Merged { url, into } => {
                self.open_merge_request(url, at);
                self.view.merged = true;
                self.view.merged_into.clone_from(into);
                self.note(
                    at,
                    format!("{} merged", text::merge_request(url)),
                    Tone::Success,
                );
            }
            EventKind::MergeRequestClosed { url } => {
                if self.view.merge_request.as_ref() == Some(url) && !self.view.merged {
                    self.view.merge_request = None;
                    self.view.changed_at = at;
                    if self.view.state == State::Done {
                        self.view.state = if self.ended {
                            State::Ended
                        } else {
                            self.stopped_at = None;
                            State::Idle
                        };
                    }
                    let text = format!("{} closed", text::merge_request(url));
                    self.note(at, text, Tone::Attention);
                }
            }
            EventKind::Workspace {
                path,
                branch,
                slot,
                window,
                agent,
                base,
            } => {
                self.view.workspace = Some(Workspace {
                    path: path.clone(),
                    branch: branch.clone(),
                    slot: *slot,
                    window: window.clone(),
                    agent: agent.clone(),
                    base: base.clone(),
                });
            }
            EventKind::BaseMerged { base, onto } => {
                if let Some(space) = &mut self.view.workspace {
                    space.base = Some(onto.clone());
                }
                self.note(
                    at,
                    format!("base {base} merged, now on {onto}"),
                    Tone::Attention,
                );
            }
            EventKind::Message { text } => {
                self.note(at, format!("master: {text}"), Tone::Neutral);
            }
            EventKind::Typed { text } => {
                self.note(at, format!("master typed: {text}"), Tone::Neutral);
            }
            EventKind::Answer { text } => {
                self.view.answer = Some(text.clone());
            }
            EventKind::Session { id, transcript } => {
                self.view.session = Some(Session {
                    id: *id,
                    transcript: transcript.clone(),
                });
            }
            EventKind::Services { status, reason } => {
                let failed = match status {
                    ServiceStatus::PauseFailed => Some("pause failed"),
                    ServiceStatus::ResumeFailed => Some("resume failed"),
                    _ => None,
                };
                if let Some(label) = failed {
                    let why = reason.as_deref().unwrap_or("no reason given");
                    self.note(at, format!("{label}: {why}"), Tone::Problem);
                }
                self.view.services = Some(Services {
                    status: *status,
                    since: at,
                    reason: reason.clone(),
                });
            }
            EventKind::TurnWaiting { command, holder } => {
                self.view.turn = Some(TurnWait {
                    command: command.clone(),
                    holder: holder.clone(),
                    since: at,
                });
            }
            EventKind::TurnTaken | EventKind::Prompted => self.view.turn = None,
            EventKind::Setup { failed, log } => self.set_up(failed.as_ref(), log, at),
            EventKind::Edited { path } => {
                if let Some(build) = self.build_to_go_back_to(path) {
                    self.enter(build, at);
                    self.view.state = State::Working;
                    self.view.delegate = None;
                    let text = format!("phase: {} (back)", self.phases[build].name());
                    self.note(at, text, Tone::Progress);
                }
            }
            EventKind::Ended => {
                self.pending_permission = None;
                self.ended = true;
                self.view.state = State::Ended;
                self.view.delegate = None;
                self.stopped_at.get_or_insert(at);
                self.note(at, "ended".to_string(), Tone::Neutral);
            }
        }
        if matches!(
            event.kind,
            EventKind::Idle { .. }
                | EventKind::Waiting {
                    permission: false,
                    ..
                }
                | EventKind::Blocked { .. }
        ) {
            self.turn_ended = true;
        }
        // A call that waited for its turn is over once the turn stopped.
        if matches!(
            event.kind,
            EventKind::Idle { .. }
                | EventKind::Waiting { .. }
                | EventKind::Blocked { .. }
                | EventKind::Ended
        ) {
            self.view.turn = None;
        }
        if self.view.state != State::Waiting {
            self.view.questions.clear();
            self.view.permission = false;
        }
        if !matches!(self.view.state, State::Waiting | State::Blocked) {
            self.view.blocker = None;
        }
        if before
            != (
                self.view.state,
                self.view.phase.clone(),
                self.view.blocker.clone(),
            )
        {
            self.view.changed_at = at;
        }
    }

    /// Record the PR and finish the workflow; preserve a live question or ended session.
    fn open_merge_request(&mut self, url: &str, at: u64) {
        if let Some(last) = self.phases.len().checked_sub(1)
            && self.view.phase.as_ref() != self.phases.last()
        {
            self.enter(last, at);
        }
        if self.view.merge_request.is_none() && !self.ended {
            self.view.state = State::Done;
            self.view.delegate = None;
        }
        self.view.merge_request = Some(url.to_string());
        self.stopped_at.get_or_insert(at);
    }

    /// The recorded workflow's first phase has no skill to start it: the first turn enters it.
    fn starts_unasked(&self) -> bool {
        self.view
            .workflow
            .as_ref()
            .is_some_and(|workflow| workflow.starts_unasked(0))
    }

    /// The build phase a change to `path` sends the flow back to: when the flow stands past it,
    /// the person had the flow back since its phase began, no merge request is open and `path` is
    /// in its worktree. A change in the turn that began the phase is part of that phase.
    fn build_to_go_back_to(&self, path: &str) -> Option<usize> {
        let build = self.phases.iter().position(Phase::is_build)?;
        let current = self
            .view
            .phase
            .as_ref()
            .and_then(|phase| self.position(phase))?;
        let worktree = self.view.workspace.as_ref()?;
        let inside = Path::new(path).starts_with(&worktree.path);
        (current > build && self.turn_ended && self.view.merge_request.is_none() && inside)
            .then_some(build)
    }

    /// Where `phase` stands in the flow's phases; None when it has none.
    fn position(&self, phase: &Phase) -> Option<usize> {
        self.phases.iter().position(|known| known == phase)
    }

    fn enter(&mut self, position: usize, at: u64) {
        self.close_phase(at);
        self.view.phase = Some(self.phases[position].clone());
        self.entered[position] = true;
        self.phase_since = at;
        self.turn_ended = false;
    }

    /// The flow works again after it stopped: the phase it stopped in counts until the stop.
    fn resume(&mut self, at: u64) {
        if let Some(stopped) = self.stopped_at.take() {
            self.close_phase(stopped);
            self.phase_since = at;
        }
    }

    fn close_phase(&mut self, until: u64) {
        if let Some(current) = self
            .view
            .phase
            .as_ref()
            .and_then(|phase| self.position(phase))
        {
            let spent = until.saturating_sub(self.phase_since);
            let total = &mut self.durations[current];
            *total = Some(total.unwrap_or(0) + spent);
        }
    }

    /// Keeps the run; a failure blocks the flow, a pass after one says so and lets go of a flow
    /// still blocked on it.
    fn set_up(&mut self, failed: Option<&String>, log: &str, at: u64) {
        let before = self.view.setup_problem();
        self.view.setup = Some(SetupRun {
            failed: failed.cloned(),
            log: log.to_string(),
            at,
        });
        if let Some(problem) = self.view.setup_problem() {
            let mid_turn = matches!(self.view.state, State::Working | State::Delegated);
            if mid_turn && self.reported_working {
                self.note(at, problem, Tone::Problem);
            } else {
                self.stop_for(State::Blocked, &problem, at, "blocked", Tone::Problem);
            }
        } else if let Some(problem) = before {
            self.note(at, "setup passed".to_string(), Tone::Progress);
            if self.view.state == State::Blocked && self.view.blocker.as_deref() == Some(&problem) {
                self.view.state = State::Idle;
                self.view.blocker = None;
            }
        }
    }

    fn stop_for(&mut self, state: State, text: &str, at: u64, label: &str, tone: Tone) {
        if self.view.state == state && self.view.blocker.as_deref() == Some(text) {
            return;
        }
        self.view.state = state;
        self.view.blocker = Some(text.to_string());
        self.view.delegate = None;
        self.note(at, format!("{label}: {text}"), tone);
    }

    fn note(&mut self, at: u64, text: String, tone: Tone) {
        self.view.timeline.push(entry(at, text, tone));
    }

    fn finish(mut self, now: u64) -> FlowView {
        if let Some((at, question)) = self.pending_permission.take()
            && now >= at.saturating_add(PERMISSION_GRACE_MS)
            && !self.ended
        {
            let due = at.saturating_add(PERMISSION_GRACE_MS);
            self.stop_for(State::Waiting, &question, due, "waiting", Tone::Attention);
            self.view.permission = true;
            self.view.changed_at = due;
        }
        self.close_phase(self.stopped_at.unwrap_or(now));
        if self.view.is_plain() {
            return self.view;
        }
        let current = self
            .view
            .phase
            .as_ref()
            .and_then(|phase| self.position(phase));
        let at_last = current.is_some_and(|current| current + 1 == self.phases.len());
        let is_done = self.view.merged
            || (self.view.merge_request.is_some() && at_last)
            || (!self.view.merges && self.view.state == State::Done);
        self.view.steps = self
            .phases
            .iter()
            .enumerate()
            .map(|(position, phase)| {
                let status = if is_done {
                    StepStatus::Done
                } else if current == Some(position) {
                    StepStatus::Current
                } else if current.is_some_and(|current| position < current) {
                    StepStatus::Done
                } else if self.entered[position] {
                    StepStatus::Stale
                } else {
                    StepStatus::Open
                };
                Step {
                    phase: phase.clone(),
                    status,
                    duration_ms: self.durations[position],
                }
            })
            .collect();
        self.view
    }
}

fn entry(at: u64, text: String, tone: Tone) -> TimelineEntry {
    TimelineEntry { at, text, tone }
}

#[cfg(test)]
mod tests;

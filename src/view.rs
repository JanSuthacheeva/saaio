//! The derived types, `Board` and `FlowView` and their parts: the `--json` contract

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::event::{EventKind, Mode, Question, ServiceStatus};
use crate::id::{FlowId, SessionId};
use crate::text::{LIST_TEXT_LIMIT, truncated};
use crate::workflow::{Phase, Workflow};

pub const VIEW_VERSION: u32 = 5;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Board {
    pub version: u32,
    pub now: u64,
    pub count: usize,
    pub needs_you: usize,
    pub flows: Vec<FlowView>,
}

fn merges() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FlowView {
    pub id: FlowId,
    pub name: String,
    pub request: String,
    pub mode: Mode,
    /// Its kind of flow: "fix"; None for a plain session and flows from before kinds.
    pub kind: Option<String>,
    /// The workflow its started line recorded; None for older flows.
    #[serde(skip)]
    pub workflow: Option<Workflow>,
    /// Its first prompt's template, as recorded; None for older flows.
    #[serde(skip)]
    pub prompt: Option<String>,
    /// false: nothing to merge, done once it answered.
    #[serde(default = "merges")]
    pub merges: bool,
    pub phase: Option<Phase>,
    pub state: State,
    pub blocker: Option<String>,
    pub delegate: Option<String>,
    pub tasks: Option<Tasks>,
    pub review: Option<ReviewCount>,
    pub merge_request: Option<String>,
    /// The merge request was merged.
    pub merged: bool,
    /// The branch it merged into, when the forge said; for the flows stacked on this one.
    #[serde(skip)]
    pub merged_into: Option<String>,
    pub decisions: Vec<String>,
    pub steps: Vec<Step>,
    pub timeline: Vec<TimelineEntry>,
    pub started_at: u64,
    pub changed_at: u64,
    pub workspace: Option<Workspace>,
    /// The last turn's whole closing message.
    pub answer: Option<String>,
    /// The harness's own session, when it picks its id itself.
    pub session: Option<Session>,
    /// The questions of the dialog the flow waits on; empty when it waits on none.
    pub questions: Vec<Question>,
    /// The flow waits on a permission prompt in its pane; blocker names the tool call.
    pub permission: bool,
    /// Where its services stand; None until saaio first pauses them.
    pub services: Option<Services>,
    /// The tool call that waits for the project's turn; None when none waits.
    #[serde(default)]
    pub turn: Option<TurnWait>,
    /// The last setup run: None when the repo has no .saaio/setup or the flow predates this.
    #[serde(default)]
    pub setup: Option<SetupRun>,
    /// The tool call its session runs: "running cargo test"; None when none runs.
    #[serde(default)]
    pub call: Option<String>,
    /// How full its session's context is; None until its harness said.
    #[serde(default)]
    pub context: Option<ContextUse>,
}

/// How full a session's context is: `percent` of the point where its harness compacts by itself,
/// else of the model's window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextUse {
    pub percent: u8,
    pub tokens: u64,
}

/// How pressing a context use is: below 50 percent, below 80, below 90, from 90.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Low,
    Mid,
    High,
    Critical,
}

impl ContextUse {
    pub fn level(&self) -> Level {
        match self.percent {
            0..50 => Level::Low,
            50..80 => Level::Mid,
            80..90 => Level::High,
            _ => Level::Critical,
        }
    }
}

/// A run of the repo's .saaio/setup: why it failed (None when it passed), where its whole output
/// is, and when it ran.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetupRun {
    pub failed: Option<String>,
    pub log: String,
    pub at: u64,
}

/// A tool call waiting for the project's turn: the listed command it runs, the flow that has the
/// turn and since when.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnWait {
    pub command: String,
    pub holder: String,
    pub since: u64,
}

/// Where a flow's services stand since saaio first paused them, since when, and why a pause or
/// resume failed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Services {
    pub status: ServiceStatus,
    pub since: u64,
    pub reason: Option<String>,
}

/// A harness session: the id it resumes by and the transcript it writes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Session {
    pub id: SessionId,
    pub transcript: Option<String>,
}

/// Where a started flow's worker runs: its worktree, branch, port slot, window (saaio-ui once
/// saaio ui opened it; a tmux window id from before), agent and base.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Workspace {
    pub path: String,
    pub branch: Option<String>,
    pub slot: Option<u8>,
    pub window: Option<String>,
    pub agent: String,
    /// The branch the worktree started from and its merge request targets; None for one that
    /// started from what the repository had checked out.
    pub base: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum State {
    Working,
    Delegated,
    Waiting,
    /// The turn ended without a question: nothing to do for the person.
    Idle,
    Blocked,
    NotResponding,
    Done,
    Ended,
}

impl State {
    /// The name the JSON and TOON output use: working, not-responding, ...
    pub fn name(self) -> &'static str {
        match self {
            State::Working => "working",
            State::Delegated => "delegated",
            State::Waiting => "waiting",
            State::Idle => "idle",
            State::Blocked => "blocked",
            State::NotResponding => "not-responding",
            State::Done => "done",
            State::Ended => "ended",
        }
    }
}

/// Where the master's turn stands, as its hooks last said, and since when.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MasterTurn {
    pub state: State,
    pub at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Step {
    pub phase: Phase,
    pub status: StepStatus,
    pub duration_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StepStatus {
    Done,
    Current,
    Open,
    /// Done before, but the flow went back to an earlier phase since: it runs again.
    Stale,
}

impl StepStatus {
    /// The name the JSON and TOON output use.
    pub fn name(self) -> &'static str {
        match self {
            StepStatus::Done => "done",
            StepStatus::Current => "current",
            StepStatus::Open => "open",
            StepStatus::Stale => "stale",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tasks {
    pub done: u32,
    pub total: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewCount {
    pub fixed: u32,
    pub open: u32,
}

/// What `saaio start` and `saaio server` append when a flow gets or reopens its workspace.
impl From<Workspace> for EventKind {
    fn from(space: Workspace) -> EventKind {
        EventKind::Workspace {
            path: space.path,
            branch: space.branch,
            slot: space.slot,
            window: space.window,
            agent: space.agent,
            base: space.base,
        }
    }
}

/// 4/9
impl fmt::Display for Tasks {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}/{}", self.done, self.total)
    }
}

/// 2 fixed, 1 open
impl fmt::Display for ReviewCount {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{} fixed, {} open", self.fixed, self.open)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimelineEntry {
    pub at: u64,
    pub text: String,
    pub tone: Tone,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Tone {
    Neutral,
    Progress,
    Attention,
    Problem,
    Success,
}

impl Board {
    /// Pretty JSON with camelCase keys, `version` first, nothing truncated.
    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).expect("a board always serialises")
    }
}

/// What `saaio status --all --json` prints: a board per project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Projects {
    pub version: u32,
    pub now: u64,
    pub projects: Vec<Project>,
}

/// One registered store: its project name, its folder and its flows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Project {
    pub name: String,
    pub root: String,
    pub board: Board,
}

impl Projects {
    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).expect("projects always serialise")
    }
}

impl FlowView {
    /// "setup failed: <why> (full output: <log>)" while the last setup run failed.
    pub fn setup_problem(&self) -> Option<String> {
        self.setup_line(true)
    }

    /// `setup_problem` for a list: the reason cut to LIST_TEXT_LIMIT unless `full`, the log's
    /// path always whole.
    pub fn setup_line(&self, full: bool) -> Option<String> {
        let run = self.setup.as_ref()?;
        let why = truncated(run.failed.as_deref()?, LIST_TEXT_LIMIT, full);
        Some(format!("setup failed: {why} (full output: {})", run.log))
    }

    /// Waiting, blocked or not responding.
    pub fn needs_you(&self) -> bool {
        matches!(
            self.state,
            State::Waiting | State::Blocked | State::NotResponding
        )
    }

    /// The worker session ended; opening a PR alone leaves it reachable.
    pub fn is_finished(&self) -> bool {
        self.state == State::Ended
    }

    /// What saaio clear takes: an ended flow, or a done one that merges nothing.
    pub fn is_clearable(&self) -> bool {
        self.is_finished() || (self.state == State::Done && !self.merges)
    }

    /// Started with --plain: no phases, no master.
    pub fn is_plain(&self) -> bool {
        self.mode == Mode::Plain
    }

    pub fn group(&self) -> Group {
        if self.needs_you() {
            Group::NeedsYou
        } else if self.state == State::Idle {
            Group::Ready
        } else if matches!(self.state, State::Done | State::Ended) {
            Group::Done
        } else {
            Group::Running
        }
    }
}

/// What a flow needs, in the order the board and the sidebar list flows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Group {
    NeedsYou,
    Ready,
    Running,
    Done,
}

impl Group {
    /// The sidebar's heading for the group.
    pub fn label(self) -> &'static str {
        match self {
            Group::NeedsYou => "NEEDS YOU",
            Group::Ready => "READY",
            Group::Running => "RUNNING",
            Group::Done => "DONE",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_states_and_steps_as_the_json_does() {
        let states = [
            State::Working,
            State::Delegated,
            State::Waiting,
            State::Idle,
            State::Blocked,
            State::NotResponding,
            State::Done,
            State::Ended,
        ];
        for state in states {
            assert_eq!(serde_json::to_value(state).unwrap(), state.name());
        }
        for status in [
            StepStatus::Done,
            StepStatus::Current,
            StepStatus::Open,
            StepStatus::Stale,
        ] {
            assert_eq!(serde_json::to_value(status).unwrap(), status.name());
        }
    }

    const ID: &str = "27bfad67-de17-45c0-88b9-8f75f3946781";

    #[test]
    fn writes_the_id_as_its_text() {
        let json = serde_json::to_string(&flow(State::Working)).unwrap();

        assert!(json.starts_with(&format!("{{\"id\":\"{ID}\",")), "{json}");
        assert_eq!(
            serde_json::from_str::<FlowView>(&json).unwrap().id,
            flow(State::Working).id
        );
    }

    fn flow(state: State) -> FlowView {
        FlowView {
            id: FlowId::parse(ID).unwrap(),
            name: "shop-221".into(),
            request: "SHOP-221 add CSV export".into(),
            mode: Mode::Auto,
            kind: Some("feature".into()),
            workflow: None,
            prompt: None,
            merges: true,
            phase: Some(Phase::of("merge-request")),
            state,
            blocker: None,
            delegate: None,
            tasks: Some(Tasks { done: 4, total: 9 }),
            review: None,
            merge_request: None,
            merged: false,
            merged_into: None,
            decisions: vec![],
            steps: vec![Step {
                phase: Phase::of("plan"),
                status: StepStatus::Done,
                duration_ms: Some(540_000),
            }],
            timeline: vec![TimelineEntry {
                at: 1,
                text: "started".into(),
                tone: Tone::Neutral,
            }],
            started_at: 1,
            changed_at: 2,
            workspace: Some(Workspace {
                path: "/repo/.saaio/worktrees/shop-221".into(),
                branch: Some("flow/shop-221".into()),
                slot: Some(1),
                window: Some("@14".into()),
                agent: "claude".into(),
                base: None,
            }),
            answer: None,
            session: None,
            questions: Vec::new(),
            permission: false,
            services: None,
            turn: None,
            setup: None,
            call: None,
            context: None,
        }
    }

    #[test]
    fn serialises_the_board_with_version_first_and_camel_case_keys() {
        let board = Board {
            version: VIEW_VERSION,
            now: 9,
            count: 1,
            needs_you: 1,
            flows: vec![flow(State::NotResponding)],
        };

        let json = board.to_json();
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();

        assert!(
            json.trim_start().starts_with("{\n  \"version\": 5,"),
            "{json}"
        );
        assert_eq!(value["needsYou"], 1);
        let flow = &value["flows"][0];
        assert_eq!(flow["state"], "not-responding");
        assert_eq!(flow["phase"], "merge-request");
        assert_eq!(flow["mergeRequest"], serde_json::Value::Null);
        assert_eq!(flow["call"], serde_json::Value::Null);
        assert_eq!(flow["context"], serde_json::Value::Null);
        assert_eq!(flow["merged"], false);
        assert_eq!(flow["startedAt"], 1);
        assert_eq!(flow["tasks"]["total"], 9);
        assert_eq!(flow["steps"][0]["durationMs"], 540_000);
        assert_eq!(flow["steps"][0]["status"], "done");
        assert_eq!(flow["timeline"][0]["tone"], "neutral");
        assert_eq!(flow["workspace"]["branch"], "flow/shop-221");
        assert_eq!(flow["workspace"]["window"], "@14");
        assert_eq!(flow["permission"], false);
        assert_eq!(flow["services"], serde_json::Value::Null);
        assert_eq!(flow["setup"], serde_json::Value::Null);
        assert_eq!(flow["kind"], "feature");
        assert_eq!(flow["merges"], true);
        for skipped in ["workflow", "prompt"] {
            assert!(flow.get(skipped).is_none(), "{skipped} is saaio's own");
        }
    }

    #[test]
    fn names_a_failed_setup_and_its_log_in_json() {
        let mut flow = flow(State::Working);
        flow.setup = Some(SetupRun {
            failed: Some("Please run composer update".into()),
            log: "/store/hooks/a/setup.log".into(),
            at: 5,
        });

        let value = serde_json::to_value(&flow).unwrap();

        assert_eq!(value["setup"]["failed"], "Please run composer update");
        assert_eq!(value["setup"]["log"], "/store/hooks/a/setup.log");
        assert_eq!(value["setup"]["at"], 5);
        assert_eq!(
            flow.setup_problem().as_deref(),
            Some(
                "setup failed: Please run composer update (full output: /store/hooks/a/setup.log)"
            )
        );
        flow.setup.as_mut().unwrap().failed = None;
        assert_eq!(flow.setup_problem(), None);
    }

    #[test]
    fn needs_you_while_waiting_blocked_or_silent() {
        let needing: Vec<State> = [
            State::Working,
            State::Delegated,
            State::Waiting,
            State::Blocked,
            State::NotResponding,
            State::Done,
            State::Ended,
        ]
        .into_iter()
        .filter(|state| flow(*state).needs_you())
        .collect();

        assert_eq!(
            needing,
            vec![State::Waiting, State::Blocked, State::NotResponding]
        );
    }

    #[test]
    fn is_finished_only_when_ended() {
        assert!(!flow(State::Done).is_finished());
        assert!(flow(State::Ended).is_finished());
        assert!(!flow(State::Blocked).is_finished());
        assert!(!flow(State::Working).is_finished());
    }

    #[test]
    fn clears_an_ended_flow_or_a_done_one_that_merges_nothing() {
        let research = |state| FlowView {
            merges: false,
            ..flow(state)
        };

        assert!(flow(State::Ended).is_clearable());
        assert!(
            !flow(State::Done).is_clearable(),
            "its merge request is open"
        );
        assert!(research(State::Done).is_clearable());
        assert!(research(State::Ended).is_clearable());
        assert!(!research(State::Idle).is_clearable());
        assert!(!research(State::Waiting).is_clearable());
    }

    #[test]
    fn is_plain_only_in_plain_mode() {
        let mut plain = flow(State::Working);
        assert!(!plain.is_plain());
        plain.mode = Mode::Plain;
        assert!(plain.is_plain());
    }
}

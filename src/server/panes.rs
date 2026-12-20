//! Which panes are open: refresh, reconcile, open, resume and close

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use semver::Version;

use super::host::HostEvent;
use super::master::{Harness, Instructions, Start};
use super::reconcile::{self, Facts, Wanted};
use super::{ConnId, Event, Server};
use crate::adapter::Adapter;
use crate::config::Agent;
use crate::event::{Event as LogEvent, EventKind};
use crate::fold;
use crate::id::{FlowId, SessionId};
use crate::identity;
use crate::launch::pane::{self, HOSTED, PROOF_ENV, PaneSpec};
use crate::launch::worktree;
use crate::proto::{PaneKey, PaneStatus, ServerMsg};
use crate::server_log;
use crate::store::{Busy, Waiter};
use crate::system;
use crate::threads;
use crate::view::{FlowView, Workspace};
use crate::workspace::git;

/// Claude Code's program, the only one the server asks for its version.
const CLAUDE: &str = "claude";
/// How long the server waits for an agent's `--version`.
const VERSION_WAIT: Duration = Duration::from_secs(1);

impl Server {
    /// Whether the person trusts the repository of a flow's workspace, so Codex or agy may trust it too.
    fn trusts(&self, space: &Workspace) -> bool {
        self.trust
            .as_ref()
            .is_some_and(|trust| trust.covers(&trust_root(space)))
    }

    /// Whether the harness kept `session`'s conversation, so it can resume; an agent without an
    /// adapter resumes as it always did.
    fn conversation(&self, adapter: Option<Adapter>, session: SessionId) -> bool {
        adapter.is_none_or(|adapter| adapter.conversation(&self.homes, session))
    }

    /// The version of a Claude Code agent's program, so a resume passes only flags it knows: the
    /// server's start probe for `claude`, else `--version` of a program whose file is named
    /// `claude`, read once within 1 s and kept for the server's life; a wrapper of another name is
    /// never run for it. None for any other adapter or program, or when the probe failed, which is
    /// logged once.
    fn agent_version(&self, agent: &Agent) -> Option<Version> {
        if agent.adapter != Some(Adapter::ClaudeCode) {
            return None;
        }
        let program = agent.command.first()?;
        self.versions.of(program, || {
            if Path::new(program).file_name()? != CLAUDE {
                return None;
            }
            let probe = system::version(program, Instant::now() + VERSION_WAIT);
            let version = system::semver(&probe);
            if version.is_none() {
                server_log::write(
                    (self.clock)(),
                    &format!(
                        "could not read {program}'s version ({}), so this resume keeps its first instructions",
                        probe.text()
                    ),
                );
            }
            version
        })
    }

    /// Re-folds when the store changed, reconciles, sends Board and Panes to the attached UI.
    pub(super) fn refresh(&mut self) {
        self.refreshed_at = Instant::now();
        self.reload_config();
        self.send_master();
        let now = (self.clock)();
        match self.watch.changed(&self.store, now) {
            Ok(true) => {}
            Ok(false) => return,
            Err(error) => {
                server_log::write(
                    (self.clock)(),
                    &format!("could not look at the flows: {error:#}"),
                );
                return;
            }
        }
        let (logs, warnings) = self.store.logs();
        for warning in warnings {
            server_log::write(now, &warning);
        }
        self.board = fold::board(fold::views(&logs, now), now);
        let open: Vec<PaneKey> = self.host.keys().copied().collect();
        let wanted = reconcile::reconcile(
            &self.board.flows,
            &open,
            &self.known,
            &self.config,
            &self.env,
            &Facts {
                trusted: &|space| self.trusts(space),
                conversation: &|adapter, session| self.conversation(adapter, session),
                version: &|agent| self.agent_version(agent),
            },
        );
        let panes_change = wanted != Wanted::default();
        self.apply(wanted);
        self.send_board();
        if panes_change {
            self.send_panes();
        }
    }

    /// Takes config.toml again when it changed; a broken one keeps the last and is logged.
    fn reload_config(&mut self) {
        match self.configs.changed() {
            None => {}
            Some(Ok(config)) => {
                self.config = config;
                server_log::write((self.clock)(), "config.toml read again");
            }
            Some(Err(error)) => server_log::write((self.clock)(), &format!("config: {error:#}")),
        }
    }

    /// Opens and closes what reconcile asked for; marks new workers HOSTED in their log; Host::fail for failed.
    fn apply(&mut self, wanted: Wanted) {
        for key in &wanted.close {
            self.host.close(key);
        }
        for (key, reason) in wanted.failed {
            if let PaneKey::Flow(id) = key {
                self.known.insert(id);
            }
            self.host.fail(key, reason);
        }
        for spec in wanted.open {
            self.open_worker(spec);
        }
    }

    pub(super) fn open_master(&mut self, start: Start) {
        self.open_master_as(start, false);
    }

    /// Opens the master; `assumed` takes its conversation as kept without looking and arms no
    /// retry, for a fresh start that failed at once, so a resume that fails then ends there.
    fn open_master_as(&mut self, start: Start, assumed: bool) {
        let Some((name, agent)) = self.config.master_agent() else {
            let missing = self
                .config
                .master
                .agent
                .as_ref()
                .unwrap_or(&self.config.worker.agent);
            let reason = format!("no agent named {missing}");
            self.host.fail(PaneKey::Master, reason);
            return;
        };
        if start == Start::Fresh
            && let Err(error) = self.store.forget_master_session()
        {
            server_log::write((self.clock)(), &format!("{error:#}"));
        }
        let text = fs::read_to_string(&self.instructions).unwrap_or_else(|error| {
            let file = self.instructions.display();
            server_log::write((self.clock)(), &format!("could not read {file}: {error}"));
            String::new()
        });
        let instructions = Instructions {
            path: self.instructions.clone(),
            text,
        };
        let session = self.store.master_session();
        let kept =
            assumed || self.conversation(agent.adapter, session.unwrap_or(self.record.session));
        let version = (start == Start::Resume)
            .then(|| self.agent_version(agent))
            .flatten();
        let harness = Harness {
            session,
            conversation: kept,
            version: version.as_ref(),
        };
        match self
            .record
            .spec(start, agent, &self.env, &instructions, harness)
        {
            Some(spec) => {
                let (resumes, unresumed) = (spec.resumes, spec.unresumed);
                match self.open_pane(spec) {
                    Ok(()) if !assumed => self.arm(&PaneKey::Master, resumes, unresumed),
                    Ok(()) => {}
                    Err(error) => server_log::write(
                        (self.clock)(),
                        &format!("could not start the master: {error:#}"),
                    ),
                }
            }
            None => self.host.fail(
                PaneKey::Master,
                format!("agent {name} cannot resume a session"),
            ),
        }
    }

    /// Arms the retry of a start that fails within `Timing::resume_grace`: a resume starts fresh, and a
    /// fresh start in place of a resume resumes after all.
    fn arm(&mut self, key: &PaneKey, resumes: bool, unresumed: bool) {
        let now = Instant::now();
        let pane = self.pane_mut(key);
        pane.resumed = resumes.then_some(now);
        pane.unresumed = unresumed.then_some(now);
    }

    /// Opens a pane, forgetting the busy mark (and the master's turn) an earlier process of it may
    /// have left: one killed mid-turn never reached its Stop, and a new process runs no turn yet;
    /// keeps when it opened and, for a flow, its agent's pid. Err before it starts when a file its
    /// harness needs cannot be written: without it the session would run unseen.
    fn open_pane(&mut self, mut spec: PaneSpec) -> anyhow::Result<()> {
        let waiter = waiter_of(&spec.key);
        self.hand_key(&mut spec)?;
        if let Err(error) = self.write_files(spec.adapter) {
            self.host.fail(spec.key, format!("{error:#}"));
            return Err(error);
        }
        // A first prompt on the command line is as good as typed: what else there is to say waits for
        // its turn.
        let typed = spec.prompted && spec.adapter.is_some();
        let busy = if typed { Busy::Typed } else { Busy::Idle };
        if let Err(error) = self.store.set_busy(&waiter, busy) {
            server_log::write((self.clock)(), &format!("{error:#}"));
        }
        if spec.key == PaneKey::Master {
            if let Err(error) = self.store.forget_master_turn() {
                server_log::write((self.clock)(), &format!("{error:#}"));
            }
            if let Err(error) = self.store.forget_master_context() {
                server_log::write((self.clock)(), &format!("{error:#}"));
            }
        }
        let key = spec.key;
        let adapter = spec.adapter;
        let pid = self.host.open(&spec)?;
        if let PaneKey::Flow(id) = key
            && let Err(error) = self.store.set_agent(id, pid)
        {
            server_log::write((self.clock)(), &format!("{error:#}"));
        }
        let pane = self.pane_mut(&key);
        pane.adapter = adapter;
        let now = Instant::now();
        pane.opened_at = Some(now);
        pane.line_at = typed.then_some(now);
        pane.status = None;
        pane.rested = false;
        pane.began = false;
        pane.waits_at_start = false;
        pane.dialog = None;
        Ok(())
    }

    /// Writes the files an adapter's harness needs; one the person edited stays as it is.
    fn write_files(&self, adapter: Option<Adapter>) -> anyhow::Result<()> {
        for (path, file) in adapter
            .map(|adapter| adapter.files(&self.homes))
            .unwrap_or_default()
        {
            file.ensure(&path)?;
        }
        Ok(())
    }

    /// A fresh key for the pane `spec` opens: its digest in the store, the key in spec.env;
    /// Err when the pane already runs (its key stays) or the digest cannot be written.
    fn hand_key(&mut self, spec: &mut PaneSpec) -> anyhow::Result<()> {
        if self.host.is_running(&spec.key) {
            anyhow::bail!("{} is already running", spec.key);
        }
        let key = identity::new_key().context("could not make a key for the pane")?;
        self.store
            .set_key(&waiter_of(&spec.key), &identity::digest(&key))?;
        spec.env.push((PROOF_ENV.to_string(), key));
        Ok(())
    }

    /// Marks the worker HOSTED in its log before its agent starts, so a server that dies right
    /// after the start leaves a worker the next one resumes, not one it starts again fresh; takes
    /// the mark back when the agent could not start, since there is no session to resume.
    fn open_worker(&mut self, spec: PaneSpec) {
        let key = spec.key;
        let PaneKey::Flow(id) = key else {
            return;
        };
        self.known.insert(id);
        let Some(space) = self.flow(id).and_then(|flow| flow.workspace.clone()) else {
            return;
        };
        let (resumes, unresumed) = (spec.resumes, spec.unresumed);
        let recorded = space.window.as_deref() != Some(HOSTED);
        if recorded {
            let hosted = EventKind::from(Workspace {
                window: Some(HOSTED.to_string()),
                ..space.clone()
            });
            if let Err(error) = self
                .store
                .append(id, &LogEvent::new((self.clock)(), hosted))
            {
                self.host
                    .fail(key, format!("could not record its start: {error:#}"));
                return;
            }
        }
        match self.open_pane(spec) {
            Ok(()) => self.arm(&key, resumes, unresumed),
            Err(error) => {
                if recorded
                    && let Err(error) = self
                        .store
                        .append(id, &LogEvent::new((self.clock)(), EventKind::from(space)))
                {
                    server_log::write((self.clock)(), &format!("{error:#}"));
                }
                self.block(id, &error);
            }
        }
    }

    /// Blocks a flow whose pane could not open, with the reason, so the board says why.
    fn block(&mut self, id: FlowId, error: &anyhow::Error) {
        let blocked = EventKind::Blocked {
            reason: format!("could not start the agent: {error:#}"),
        };
        if let Err(error) = self
            .store
            .append(id, &LogEvent::new((self.clock)(), blocked))
        {
            server_log::write((self.clock)(), &format!("{error:#}"));
        }
    }

    /// Resumes an unfinished worker on the board whose pane exited or never opened.
    pub(super) fn reopen_worker(&mut self, id: FlowId) {
        let key = PaneKey::Flow(id);
        let on_board = self.board.flows.iter().any(|flow| flow.id == id);
        if !on_board || self.host.status(&key) == Some(&PaneStatus::Running) {
            return;
        }
        let flow = match self.current_flow(id) {
            Ok(flow) => flow,
            Err(error) => {
                self.host
                    .fail(key, format!("could not check flow: {error:#}"));
                return;
            }
        };
        if flow.is_finished() {
            self.host.fail(
                key,
                "finished flow cannot reopen; start a new flow".to_string(),
            );
            return;
        }
        let Some(space) = &flow.workspace else {
            return;
        };
        let Some((name, agent)) = self.config.agent(Some(&space.agent)) else {
            self.host
                .fail(key, format!("no agent named {}", space.agent));
            return;
        };
        let kept = self.conversation(agent.adapter, pane::resume_session(&flow));
        let version = space
            .window
            .as_ref()
            .and_then(|_| self.agent_version(agent));
        let trusted = self.trusts(space);
        match pane::worker_spec(&flow, agent, &self.env, trusted, kept, version.as_ref()) {
            Some(spec) => self.open_worker(spec),
            None => self.host.fail(key, reconcile::unopenable(name)),
        }
    }

    /// Opens a pane once more with the agent's first command: its resume failed before the agent
    /// ever saved the session.
    pub(super) fn open_fresh(&mut self, key: &PaneKey) {
        let PaneKey::Flow(id) = *key else {
            server_log::write(
                (self.clock)(),
                &format!("resuming {key} failed, starting it fresh"),
            );
            self.open_master(Start::Fresh);
            return;
        };
        let mut flow = match self.current_flow(id) {
            Ok(flow) => flow,
            Err(error) => {
                self.host
                    .fail(*key, format!("could not check flow: {error:#}"));
                return;
            }
        };
        if flow.is_finished() {
            return;
        }
        server_log::write(
            (self.clock)(),
            &format!("resuming {key} failed, starting it fresh"),
        );
        let Some(space) = flow.workspace.as_mut() else {
            return;
        };
        space.window = None;
        let trusted = self.trusts(space);
        let spec = self
            .config
            .agent(Some(&space.agent))
            .and_then(|(_, agent)| {
                let kept = self.conversation(agent.adapter, pane::resume_session(&flow));
                pane::worker_spec(&flow, agent, &self.env, trusted, kept, None)
            });
        if let Some(spec) = spec
            && let Err(error) = self.open_pane(spec)
        {
            self.block(id, &error);
        }
    }

    /// Opens a pane once more with the agent's resume command: it started fresh for want of a
    /// conversation to resume and failed at once, as Claude Code refuses a session id it already
    /// used when it keeps its transcripts outside the server's Claude home. Arms no retry.
    pub(super) fn open_resumed(&mut self, key: &PaneKey) {
        server_log::write(
            (self.clock)(),
            &format!("starting {key} fresh failed, resuming it"),
        );
        let PaneKey::Flow(id) = *key else {
            self.open_master_as(Start::Resume, true);
            return;
        };
        let flow = match self.current_flow(id) {
            Ok(flow) => flow,
            Err(error) => {
                self.host
                    .fail(*key, format!("could not check flow: {error:#}"));
                return;
            }
        };
        let Some(space) = flow.workspace.as_ref().filter(|_| !flow.is_finished()) else {
            return;
        };
        let trusted = self.trusts(space);
        let spec = self
            .config
            .agent(Some(&space.agent))
            .and_then(|(_, agent)| {
                let version = self.agent_version(agent);
                pane::worker_spec(&flow, agent, &self.env, trusted, true, version.as_ref())
            });
        if let Some(spec) = spec
            && let Err(error) = self.open_pane(spec)
        {
            self.block(id, &error);
        }
    }

    /// Hangs up a flow's pane for `saaio remove` or `saaio clear`; the connection hears Closed once
    /// it exited, NotOpen when there is no pane. Only a flow on the board, or one whose log was
    /// written since the last refresh, is kept from opening again; any other id is let go.
    pub(super) fn close_flow(&mut self, conn: ConnId, id: FlowId) {
        let on_board = self.board.flows.iter().any(|flow| flow.id == id);
        let logged = self.store.events(id).is_ok();
        if !on_board && !logged {
            self.send_to(conn, &ServerMsg::NotOpen(id));
            return;
        }
        let key = PaneKey::Flow(id);
        self.known.insert(id);
        let Some(running) = self
            .host
            .status(&key)
            .map(|status| *status == PaneStatus::Running)
        else {
            self.send_to(conn, &ServerMsg::NotOpen(id));
            return;
        };
        self.pane_mut(&key).closing.push(conn);
        self.host.close(&key);
        if !running {
            self.tell_closed(&key);
        }
    }

    /// Tells everyone waiting for this pane that it is gone, once it is.
    pub(super) fn tell_closed(&mut self, key: &PaneKey) {
        if self.host.status(key).is_some() {
            return;
        }
        let waiting = self
            .panes
            .get_mut(key)
            .map(|pane| std::mem::take(&mut pane.closing))
            .unwrap_or_default();
        if waiting.is_empty() {
            return;
        }
        if let PaneKey::Flow(id) = key {
            for conn in waiting {
                self.send_to(conn, &ServerMsg::Closed(*id));
            }
        }
        self.send_panes();
    }

    /// An Ended event for every unfinished flow with a worker, so the next start opens none of them.
    pub(super) fn end_flows(&mut self) {
        let now = (self.clock)();
        let unfinished: Vec<FlowId> = self
            .board
            .flows
            .iter()
            .filter(|flow| flow.workspace.is_some() && !flow.is_finished())
            .map(|flow| flow.id)
            .collect();
        for id in unfinished {
            if let Err(error) = self.store.append(id, &LogEvent::new(now, EventKind::Ended)) {
                server_log::write((self.clock)(), &format!("{error:#}"));
            }
        }
    }

    fn flow(&self, id: FlowId) -> Option<&FlowView> {
        self.board.flows.iter().find(|flow| flow.id == id)
    }

    /// Re-folds the current log before a launch, since the board refresh may not have run yet.
    fn current_flow(&self, id: FlowId) -> Result<FlowView> {
        let events = self.store.events(id)?;
        fold::fold(id, &events, None, (self.clock)()).context("flow has no start event")
    }
}

/// Whose wait a pane's session is.
pub(super) fn waiter_of(key: &PaneKey) -> Waiter {
    match key {
        PaneKey::Master => Waiter::Master,
        PaneKey::Flow(id) => Waiter::Flow(*id),
    }
}

pub(super) fn forward_host_events(events: Sender<Event>) -> Result<Sender<HostEvent>> {
    let (host_events, inbox) = mpsc::channel();
    threads::spawn("host events", move || {
        for event in inbox {
            if events.send(Event::Host(event)).is_err() {
                break;
            }
        }
    })
    .context("could not start the thread that forwards the panes' output")?;
    Ok(host_events)
}

/// The folder trust is kept for: a worktree's repository, else the repository a plain session's
/// folder is in, else that folder, as `saaio trust` records it.
fn trust_root(space: &Workspace) -> PathBuf {
    worktree::repo_of(space).unwrap_or_else(|| git::root_or_folder(Path::new(&space.path)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launch::worktree::{folder_workspace, workspace_for};
    use crate::workspace::fixtures::repo;

    #[test]
    fn keeps_trust_for_the_repository_a_session_works_in() {
        let (_dir, repo) = repo();
        let sub = repo.join("docs");
        std::fs::create_dir(&sub).unwrap();
        let elsewhere = tempfile::TempDir::new().unwrap();
        let worktree = workspace_for(&repo, "shop-217", Some("flow/shop-217".into()), 1, "claude");

        assert_eq!(trust_root(&worktree), repo);
        assert_eq!(trust_root(&folder_workspace(&sub, "codex")), repo);
        let plain = folder_workspace(elsewhere.path(), "codex");
        assert_eq!(trust_root(&plain), elsewhere.path());
    }
}

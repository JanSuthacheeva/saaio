//! `saaio start`: a flow, a slot, a worktree, the setup hook and the agent saaio ui opens

mod plain;

use std::path::{Path, PathBuf};

use super::{check_request, pick_kind, setup, views};
use crate::adapter::Adapter;
use crate::branching::{self, Branching};
use crate::cli::context::{Context, Opened};
use crate::cli::output::start::{self, Opening};
use crate::cli::output::{self, Document, Failure};
use crate::client::Client;
use crate::config::kind::Kind;
use crate::config::{Agent, Config};
use crate::event::{Event, EventKind, Mode};
use crate::fold;
use crate::id::FlowId;
use crate::launch::{name, worktree};
use crate::proto::Role;
use crate::registry::Registry;
use crate::repo_config::{self, RepoConfig};
use crate::skills::ClaudeSkills;
use crate::slots::{self, Claim, Slots};
use crate::store::Store;
use crate::trust::Trust;
use crate::view::{FlowView, Workspace};
use crate::workspace;
use crate::workspace::git::{self, StartPoint};
use crate::workspace::hooks;

#[derive(Debug, clap::Args)]
pub struct Args {
    /// What to build, e.g. "SHOP-217 add CSV export"
    #[arg(required_unless_present = "plain")]
    request: Option<String>,
    /// Open the agent in this folder instead: no worktree, branch, slot or prompt
    #[arg(
        long,
        value_name = "FOLDER",
        conflicts_with_all = ["request", "mode", "kind", "branch_type"]
    )]
    plain: Option<PathBuf>,
    /// Flow name [default: from the ticket key or the first words]
    #[arg(long)]
    name: Option<String>,
    #[arg(long, value_enum, default_value_t)]
    mode: Mode,
    /// Agent from the config [default: the config's agent, claude]
    #[arg(long)]
    agent: Option<String>,
    /// Kind of flow from the config: feature, fix, research [default: the config's, feature]
    #[arg(long)]
    kind: Option<String>,
    /// Branch type from the repo's .saaio/config.toml [default: the kind's, else its first]
    #[arg(long = "type")]
    branch_type: Option<String>,
    /// Branch the worktree starts from and the merge request targets [default: what the repo has checked out]
    #[arg(long, value_name = "BRANCH", conflicts_with = "plain")]
    base: Option<String>,
}

/// Starts a worker: a flow, a worktree, the setup hook, and the agent saaio ui opens; with --plain,
/// plain::open.
pub fn run(args: &Args, ctx: &Context) -> Result<Document, Failure> {
    let Opened { store, registry } = ctx.open()?;
    let config = ctx.env.config()?;
    let cwd = std::env::current_dir()?;
    let now = ctx.now();
    let socket = ctx.env.socket(&store);
    if let Some(folder) = &args.plain {
        return plain::open(folder, args, &store, &config, &cwd, ctx.env, now);
    }
    let request = args
        .request
        .as_deref()
        .expect("clap requires a request without --plain");
    check_request(request)?;
    let (kind_name, kind) = pick_kind(&config, args.kind.as_deref())?;
    let (agent_name, agent) = pick_agent(&config, args.agent.as_deref())?;
    let repo = git::repo_root(&cwd).map_err(|_| {
        Failure::error(
            "saaio start needs a git repository",
            ["Run it inside the repository the flow works on"],
        )
    })?;
    let trust = Trust::at(&registry);
    refuse_untrusted(&trust, &repo, &config, agent_name)?;
    let branching = RepoConfig::load(&repo)?.branch;
    let branch_type = pick_branch_type(
        branching.as_ref(),
        (kind_name, kind),
        args.branch_type.as_deref(),
    )?;
    let from = pick_base(&repo, args.base.as_deref())?;
    let (flows, _) = views(&store, now);
    let name = name::choose(args.name.as_deref(), request, &live_names(&flows));
    let missing_skill = missing_skill(
        kind,
        agent,
        &ClaudeSkills::new(ctx.env.claude_home(), repo.clone()),
    );
    let first = Event::new(
        now,
        EventKind::Started {
            name: name.clone(),
            request: request.to_string(),
            mode: args.mode,
            phases: None,
            kind: Some(kind_name.to_string()),
            workflow: Some(kind.phases.clone()),
            prompt: Some(kind.prompt_for(agent, missing_skill.is_none())),
            merges: kind.branch,
        },
    );
    let id = store.create(&first)?;
    let mut rollback = Rollback::new(&store, &registry, id);

    // Claimed before the worktree and setup, so a second start cannot take the same slot meanwhile.
    let claim = Claim {
        store: store.root().to_path_buf(),
        flow: id,
    };
    let slot = claim_slot(&registry, &claim, &flows, now)?;
    rollback.slot = Some((slot, claim));
    let branch = kind.branch.then(|| {
        let wanted =
            branching::branch_name(branching.as_ref(), branch_type.as_deref(), request, &name);
        free_branch(&repo, &wanted)
    });
    let space = Workspace {
        base: args.base.clone(),
        ..worktree::workspace_for(&repo, &name, branch, slot, agent_name)
    };
    workspace::create_worktree(&repo, &space, from.as_ref())?;
    rollback.disarm();

    let setup = setup::run_setup(&store, &trust, &repo, id, &name, &space, now)?;

    // Only now, so saaio server opens the worker once setup is done.
    append_workspace(&store, id, &space, now)?;

    let events = store.events(id)?;
    let flow = fold::fold(id, &events, None, now).expect("a started flow folds");
    Ok(start::started(
        &flow,
        &space,
        &setup,
        missing_skill,
        opening(&socket),
    ))
}

/// Fails before anything is created when the repo has hooks, or the agent is Codex or agy, and the
/// person has not trusted it yet.
fn refuse_untrusted(
    trust: &Trust,
    repo: &Path,
    config: &Config,
    agent: &str,
) -> Result<(), Failure> {
    let hooks = hooks::present(repo);
    let harness = config
        .agent(Some(agent))
        .and_then(|(_, agent)| agent.adapter?.trusts_worktrees());
    if (hooks.is_empty() && harness.is_none()) || trust.covers(repo) {
        return Ok(());
    }
    Err(output::trust::untrusted(repo, &hooks, harness))
}

/// The kind's skill when the agent is Claude Code, its first prompt would call the skill, and it
/// lacks it; Claude Code answers an unknown command without a turn, while Codex passes an unknown
/// skill to the model as text.
fn missing_skill<'a>(kind: &'a Kind, agent: &Agent, skills: &ClaudeSkills) -> Option<&'a str> {
    let skill = kind.skill.as_deref()?;
    let calls = kind.prompt_for(agent, true) != kind.prompt_for(agent, false);
    (agent.adapter == Some(Adapter::ClaudeCode) && calls && !skills.has(skill)).then_some(skill)
}

/// The names unfinished flows hold; a new flow takes another.
fn live_names(flows: &[FlowView]) -> Vec<String> {
    flows
        .iter()
        .filter(|flow| !flow.is_finished())
        .map(|flow| flow.name.clone())
        .collect()
}

/// The config's agent `asked` names (or its default); the failure lists the agents.
fn pick_agent<'a>(
    config: &'a Config,
    asked: Option<&str>,
) -> Result<(&'a str, &'a Agent), Failure> {
    config.agent(asked).ok_or_else(|| {
        let known: Vec<&str> = config.agents.keys().map(String::as_str).collect();
        Failure::error(
            format!("no agent named {}", asked.unwrap_or(&config.worker.agent)),
            [format!("Agents: {}", known.join(", "))],
        )
    })
}

/// Whether saaio ui opens the new agent now or once it runs.
fn opening(socket: &Path) -> Opening {
    match Client::connect(socket, Role::Control) {
        Ok(None) => Opening::WhenUiRuns,
        Ok(Some(_)) | Err(_) => Opening::Running,
    }
}

/// The branch type for a start: the one asked for, else the kind's the repo lists, else the repo's
/// first, if the repo has types; none for a kind without a branch.
fn pick_branch_type(
    rules: Option<&Branching>,
    (name, kind): (&str, &Kind),
    asked: Option<&str>,
) -> Result<Option<String>, Failure> {
    if !kind.branch {
        return match asked {
            Some(_) => Err(Failure::error(
                format!("a {name} flow has no branch, so no branch type"),
                ["Leave out --type"],
            )),
            None => Ok(None),
        };
    }
    match rules {
        Some(rules) => rules.pick_type(asked, &kind.branch_types),
        None if asked.is_some() => Err(anyhow::anyhow!(
            "this repo has no {}, so no branch types",
            repo_config::CONFIG_FILE
        )),
        None => Ok(None),
    }
    .map_err(|error| {
        Failure::error(
            format!("{error:#}"),
            [format!(
                "Name the types in {}: [branch] types = [\"feature\", \"bugfix\"]",
                repo_config::CONFIG_FILE
            )],
        )
    })
}

/// The start point --base names, before anything is created; the failure says how to make it
/// exist.
fn pick_base(repo: &Path, asked: Option<&str>) -> Result<Option<StartPoint>, Failure> {
    let Some(base) = asked else {
        return Ok(None);
    };
    git::start_point(repo, base).map(Some).map_err(|error| {
        let help = if git::is_branch_name(repo, base) {
            vec![
                "Run `git branch -a` to see the branches",
                "Push it first when it lives in another clone",
            ]
        } else {
            vec!["Name a branch, e.g. --base flow/shop-216"]
        };
        Failure::error(format!("{error:#}"), help)
    })
}

/// The lowest slot no unfinished flow in any project holds, claimed for this start.
fn claim_slot(
    registry: &Registry,
    claim: &Claim,
    flows: &[FlowView],
    now: u64,
) -> Result<u8, Failure> {
    let mut held = held_slots(registry, now);
    held.extend(slots::taken(flows));
    Slots::at(registry)
        .claim(claim, &held, |claim| claim_is_live(claim, now))?
        .ok_or_else(|| {
            Failure::error(
                format!("all {} slots are in use", slots::MAX_SLOTS),
                [
                    "Run `saaio status --all` to see which flows hold them",
                    "Run `saaio clear` in projects with finished flows",
                ],
            )
        })
}

/// The slots unfinished flows hold in every registered store, claimed or not (flows started before
/// claims existed).
fn held_slots(registry: &Registry, now: u64) -> Vec<u8> {
    registry
        .stores()
        .iter()
        .flat_map(|store| slots::taken(&views(store, now).0))
        .collect()
}

/// Whether a claim's flow is still unfinished in its store.
fn claim_is_live(claim: &Claim, now: u64) -> bool {
    Store::at(claim.store.clone())
        .events(claim.flow)
        .ok()
        .and_then(|events| fold::fold(claim.flow, &events, None, now))
        .is_some_and(|flow| !flow.is_finished())
}

/// `wanted`, or wanted-2, wanted-3, ... when the repo has that branch already.
#[expect(
    clippy::maybe_infinite_iter,
    reason = "find over (2..) ends: the branches taken are finite"
)]
fn free_branch(repo: &Path, wanted: &str) -> String {
    std::iter::once(wanted.to_string())
        .chain((2..).map(|number| format!("{wanted}-{number}")))
        .find(|branch| !git::branch_exists(repo, branch))
        .expect("an unused suffix always exists")
}

/// Undoes a start that failed before its worktree existed: forgets the flow and gives its slot back.
#[derive(Debug)]
struct Rollback<'a> {
    store: &'a Store,
    slots: Slots,
    id: FlowId,
    slot: Option<(u8, Claim)>,
    armed: bool,
}

impl<'a> Rollback<'a> {
    fn new(store: &'a Store, registry: &Registry, id: FlowId) -> Rollback<'a> {
        Rollback {
            store,
            slots: Slots::at(registry),
            id,
            slot: None,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for Rollback<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if let Some((slot, claim)) = &self.slot {
            let _ = self.slots.release(*slot, claim);
        }
        let _ = self.store.remove(self.id);
    }
}

fn append_workspace(store: &Store, id: FlowId, space: &Workspace, now: u64) -> Result<(), Failure> {
    store
        .append(id, &Event::new(now, space.clone().into()))
        .map_err(Failure::from)
}

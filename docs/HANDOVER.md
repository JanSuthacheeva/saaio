# Handover: the flows system

The tool was renamed from flow to saaio on 2026-10-17; this record keeps the name it was written with.

Written 2026-10-14 at the end of the session that designed the system and built `flow`
core. Everything needed to continue is here; the conversation itself is not.

## Goal

Run several features in parallel, each as its own ship-feature flow in its own Claude
session and worktree, and keep track of all of them from one master session: phase, state
(exploring, delegated, implementing, reviewing, waiting, blocked, done), open blockers and
progress history. Small features should later run without stops and only be reviewed at the
end (auto mode).

The flow being tracked is the agent-skills chain in `~/projects/agent-skills`:
design-code -> implement-plan -> review-changes -> write-merge-request, run in order by a
ship-feature orchestrator skill (planned there, not written yet; see its plan page
`~/projects/agent-skills/.lavish/ship-feature-plan.html`). The skills stay agent-agnostic.

## The six pieces

| # | Piece | Where | Status |
| --- | --- | --- | --- |
| 1+2 | Event format + `flow` core (new, report, status, clear, home) | this repo | **done**, plan `.claude/plans/plan-flow-core.md` |
| 3 | Board viewer mod: tabbed board above the prompt | `~/projects/claude-code-mods` (new mod `flows`) | **retired** by flow ui (its sidebar and board replace it); was built (claude-code-mods main, marked experimental), plan `~/projects/claude-code-mods/.claude/plans/plan-flows-board.md` (local, gitignored there); design page `docs/design/board-implementation.html` |
| 4 | Adapter: a Claude Code worker reports into flow | this repo, `src/adapter/` | **rebuilt in flow** (plan `.claude/plans/plan-flow-adapters.md`): Claude Code's own hooks run `flow hook claude-code`; the flows mod and the skills' report lines are gone. Was the flows mod in claude-code-mods, plan `~/projects/claude-code-mods/.claude/plans/plan-flows-adapter.md` (local); page `docs/design/adapter-implementation.html`. Typed skills raise no skill.prompt, so phases also come from the submitted `/skill` prompt |
| 5 | `flow start`: worktree, slot, setup hook, worker; `flow clear` tears down | this repo | **built**, plan `.claude/plans/plan-flow-start.md`, page `docs/design/start-implementation.html`; since flow ui the worker opens there, the tmux path is gone |
| 7 | `flow ui`: session server owning every Claude session, master + workers, sidebar, peek, board, new flow, rail, restore | this repo | **built**, plan `.claude/plans/plan-flow-ui.md`, pages `docs/design/ui-approaches.html`, `docs/design/ui-implementation.html`, screens https://claude.ai/artifact/68Ff2wJP6BcYX6qy4hppXp |
| 8 | One flow per project: slots shared across every project's store, `flow status --all`, the board's `a` | this repo, `src/registry.rs`, `src/slots.rs` | **built**, plan `.claude/plans/plan-flow-per-project.md`, pages `docs/design/projects-approaches.html`, `docs/design/projects-implementation.html`. Each tmux project session sets its own `FLOW_HOME`; stores register in the default folder's `stores/`, `flow start` claims `slots/<n>` (1-20) under a flock before setup |
| 9 | Themes: theme.toml with extends (terminal, flow, flow-light, themes/<name>.toml), reloaded live; a Noctalia template in dotfiles-v2 | this repo, `src/ui/theme.rs`, `src/ui/theme_file.rs` | **built**, plan `.claude/plans/plan-flow-theme.md`, pages `docs/design/theme-*.html`. each key is checked against its own table (plan `.claude/plans/plan-flow-strict-theme-sections.md`); `[glyphs]` from the design is rejected until it is built |
| 10 | Branch names after a repo's convention: `.flow/config.toml` `[branch] name`/`types`, `flow start --type`, a type row in the new-flow dialog | this repo, `src/branching.rs` | **built**, plan `.claude/plans/plan-flow-branch-names.md`, page `docs/design/branch-implementation.html` |
| 11 | Codex as a second harness, for workers and the master | this repo, `src/adapter/codex.rs`, `src/server/news.rs` | **built**, plan `.claude/plans/plan-flow-codex.md`, pages `docs/design/codex-approaches.html`, `docs/design/codex-implementation.html` |
| 13 | Antigravity CLI (agy) as a third harness, for workers, the master and plain sessions | this repo, `src/adapter/agy.rs` | hooks and launch **built**, plans `.claude/plans/plan-flow-agy-hooks.md`, `.claude/plans/plan-flow-agy-launch.md`; its dialogs, Esc and peek **built**, plan `.claude/plans/plan-flow-agy-status.md` |
| 12 | A configurable workflow: `[[phases]]` (1-4 names, the skills that start each; default plan, implement, review, merge-request), recorded per flow in its `started` event; `[worker] prompt`; theme `[phase]` by name; `--json` version 3 | this repo, `src/workflow.rs` | **built**, plan `.claude/plans/plan-flow-configurable-workflow.md`, pages `docs/design/workflow-approaches.html`, `docs/design/workflow-implementation.html`. |
| 6 | Auto mode + optional report line in the skills, `flow setup` hook | `~/projects/agent-skills` (+ this repo for setup) | not designed |

Each piece gets its own design-code round (approaches page, implementation page, plan)
before building.

## Decisions and why

Round 1 (first approaches, a mod-only design, superseded):
- Workers are separate Claude sessions, one per worktree, not subagents of the master.
- The master starts the workers (later `flow start`).
- You answer a blocker in the worker itself; the board shows it and jumps you there. No
  answering from the master - one-way data, nothing lost when the master is closed.
- Status in Claude Code comes from observing engine events, not from the model remembering
  to report (we saw Claude skip the plan-progress tool once).

Round 2 (system structure), chosen **A: a `flow` CLI owns event files, the mod adapts and views**:
- `flow` is a Rust CLI so it works across harnesses; any harness reports through a shell
  command. Rejected: a `flow serve` daemon (process lifecycle, sockets, not needed for a
  2 s board) and `flow` driving the phases itself instead of ship-feature (cold context per
  phase, judgement moves out of the agent, duplicates the approved ship-feature plan; kept
  as the fallback if instructions prove unreliable at keeping order and stops).
- Append-only event log per flow: progress and history come for free.
- Auto mode lives in the skills, not in `flow` (see piece 6).

Round 3 (core structure), chosen **A: the CLI folds; readers use `flow status`**:
- The fold (events -> state, durations, tasks, timeline) exists once, in Rust. The log is
  private; the only contracts are the command line and `flow status --json`.
- Rejected: readers folding raw logs themselves (two folds drift), and snapshot files next
  to each log (second contract, crash consistency; a possible later optimisation if process
  starts every 2 s ever matter).

AXI (asked during review):
- `flow`'s main user is an agent, so it follows https://axi.md: TOON output by default, a
  home view with no arguments (`bin`, `description`, live data), `help[]` next steps on every
  output, structured errors on stdout, exit codes 0/1/2, idempotent mutations, no prompts,
  short default fields with `--full`, aggregates (`count`, `needs_you`), explicit empty
  states. `--json` stays for programs.

Answered open questions:
- Command surface: `flow`, `flow new`, `flow report <event>`, `flow status [<name>] [--json] [--full]`, `flow clear`; flow from `--flow <name|id>` or `$FLOW_ID`.
- Logs in `$FLOW_HOME`, else `$XDG_STATE_HOME/flow`, else `~/.local/state/flow`.
- `flow report` with no flow id answers `skipped: no flow id` and exits 0, so the skills'
  optional report line never derails a normal session.
- Ship mode: Claude builds `flow` with implement-plan (despite personal Rust defaulting to
  learn mode in `~/OPINIONS.md`).
- New repo `~/projects/flow` for the CLI (not inside claude-code-mods or agent-skills).

Earlier answers from round 1 that still hold for pieces 3-5:
- Only sessions started by the master appear on the board (recommended, not re-confirmed).
- ~~`flow start` outside tmux: refuse with a hint~~ - superseded: flow ui hosts the workers, no tmux.
- Finished flows stay until `flow clear` (implemented).
- Workers run in your default permission mode (recommended, not re-confirmed).

## What `flow` core does now

See `README.md` for the commands and output, `CLAUDE.md` for the module map, and the plan
for signatures, fold rules and call chains. Built in 14 commits, 46 unit and 13 integration
tests, installed with `cargo install --path .` at `~/.cargo/bin/flow`.

Changes made while building (all in the plan):
- `Phase::name()` added for timeline text and TOON output.
- The list of open questions and block reasons is `blockers[n]{name,blocker}`.
- Detail timeline rows are `{ago,text}`; absent values are left out, not `null`.
- `Store::at` is test-only.
- After `flow new` the first hint is `flow report --flow <name> ...`: in the end-to-end run
  an agent's shell did not keep an exported `FLOW_ID` between commands, so `--flow` is what
  agents actually use.

End-to-end results: two shells writing 200 reports each into one flow lost nothing (401
lines, all parse); a fresh agent told only "use `flow` to report your progress" found its
way from the home view and hints, created a flow, reported phase and tasks, and ended it.

## Verified facts the next pieces build on

Claude Code hooks (2.1.300, recorded):
- `Stop` carries `background_tasks`: `[{"id", "type": "subagent", "status": "running",
  "description", "agent_type"}]` while background work is in flight, `[]` otherwise (fixture
  `stop_background.json`). Publishing a claude.ai Artifact arms a live subscription that stays
  there as `{"type": "monitor", "status": "running", "description": "live updates for artifact
  <url> (auto-armed on publish)"}` (2.1.301; fixture `stop_artifact_watch.json`). saaio reads only
  its subagents (`type: "subagent"`, running or pending): a main-agent `Stop` beside them that asks
  nothing records its answer and `delegated <their descriptions>` and leaves the session busy
  (fixture `stop_subagents.json`, 2.1.339). Every other `Stop` ends the turn idle or waiting: a
  shell or monitor (a dev server, a PTY, an Artifact watch) may never finish, and a turn that asks
  waits for the person whatever runs. A subagent waiting on its own background shell is listed as
  that shell, so that `Stop` ends the turn; the hand-back turn after it works again.
- Since 2.1.339 (at the latest) the Agent tool runs every subagent in the background: its
  `tool_input` has no `run_in_background`, and PostToolUse returns `{"isAsync": true, "status":
  "async_launched", "agentId": ...}` at once, so `PreToolUse Agent`'s `delegated` lasts a second.
  `SubagentStart` and `SubagentStop` hooks exist (with `agent_id`); saaio does not listen to them,
  since each `Stop` lists what still runs.
- A subagent's hooks fire with `agent_id` set; a phase skill it starts (`review-changes` in a
  fresh agent) reaches PreToolUse Skill only when the skill exists (an unknown skill is refused
  before any hook).
- When a background agent finishes, the main agent resumes on its own: a main-agent
  `UserPromptSubmit` whose prompt is `<task-notification>...` or `<agent-message from=...>` (the
  hand-back) begins a turn, and its `Stop` lists what still runs; its tool calls in between record
  `working` again.
- OSC 7501 reports stay `state=working` from a turn's end while any background task runs (each
  task with its own `id=...:title=...` report and a `state=clear` at its end) and go to
  `state=done`, never `idle`, once all ended (2.1.339), so a busy session beside running subagents
  never looked like an Esc to the status report rule `server/program_status.rs` had until
  2026-12-09.
- Codex's `Stop` names no running agents (fixture `codex/stop.json`); `spawn_agent` returns at once
  and `wait_agent` waits. Whether a Codex turn can end beside running agents and resume on its own
  is not verified, so a Codex worker's turn always ends at its `Stop`.
- A command hook with `"asyncRewake": true` runs in the background; when it exits 2, its stderr
  wakes the session as a new turn, shown as "Stop hook feedback". Probed on 2.1.300: on `Stop`
  it woke an idle session at its prompt and is armed again at each turn end; on `SessionStart`
  it woke a fresh session that had no prompt yet. Its `timeout` (seconds) also bounds a
  background hook. `flow wait` is built on this.
- Since 2.1.333 asyncRewake wakes stop after 8 in a row; only a tool call resets the count. Then
  Claude Code shows "background hooks hit their wake limit" and holds the hook's output for the
  next prompt. `CLAUDE_CODE_STOP_HOOK_BLOCK_CAP` sets the limit (probed on 2.1.340: 8 wakes, then
  the notice; 28 wakes and no notice with a large cap). Workers and the master run with 100
  (`claude_code::WAKE_CAP`): finite, since `saaio wait` also exits 2 on a usage error, which would
  wake a session forever after a downgrade.
- The system prompt, `--append-system-prompt` included, is recorded on a conversation's first
  request and reused on `--resume` until a compaction (probed on 2.1.340: a resume with a new
  codeword in `--append-system-prompt` answered the old one). `--system-prompt-snapshot off`
  (since 2.1.257) uses the launch's own prompt; prompt caching still works with it. There is no
  setting or environment variable for it. Before 2.1.265 any system prompt flag turned recording
  off by itself. A resumed worker or master gets the flag when the server knows its Claude Code
  is 2.1.257 or later.
- An unknown flag ends Claude Code at once (`error: unknown option '--x'`, exit 1), so a flag newer
  than the installed version must be gated on `claude --version`.
- `claude/channel` MCP servers can push messages into a session, but 2.1.300 offers one only
  from an approved allowlist or with a development flag, and Team/Enterprise accounts have them
  off by default: not a base for flow.

Claude Code mods (2.1.296 / 2.1.299):
- A mod's `$.store` is shared live between simultaneous sessions (probe mod in two
  sessions: each read the other's writes at once; 2 x 200 concurrent writes to distinct keys,
  none lost). It is one file per plugin **and install source**
  (`~/.claude/plugins/store/<plugin>_<source>-<hash>.json`): marketplace install,
  `--plugin-dir` and a skills-dir symlink each get their own file.
- `$.session.send({ to: { sessionId } })` reaches another local session, and a
  `session.receive` hook there can consume it before the model sees it. The text arrives as
  `<cross-session-message from="uds:..." from-name="...">...</cross-session-message>`.
- `$.fs` reads and lists any absolute path; `$.process.run(argv, { cwd, env, timeoutMs })`
  inherits the host environment (so `TMUX` is visible to a master inside tmux).
- A worker's mod can observe: `skill.prompt` (which skill started; since 2.1.299 also its
  frontmatter, source and path), `tool.call` (Agent, AskUserQuestion, `mcp__plan-progress__report`,
  Bash), `turn.start` / `turn.complete` (with `agentId` for subagent loops), `agent.spawn`,
  `$.agent.list()`, `session.end`.
- `$.ui.open({ id, title, columns })`: a pane opened by something the person did is placed
  at any width; opened unasked it waits below 144 terminal columns (110 for an id the person
  opened before). In a docked pane's `ui.render`, `e.viewport.columns` is the transcript
  beside the dock, not the terminal: terminal = viewport + bodyColumns + 1.
- A width the person dragged is saved globally as `pluginPanes.dockColumns` in
  `~/.claude.json` and overrides every mod's `columns` request.
- There is no API for the dock's grey background yet (a recurring check watched for it).

Claude Code CLI:
- `claude -w <name> --session-id <uuid> -n <name> "<prompt>"` creates a worktree, fixes the
  session id (reuse the flow id) and names the session. `--tmux[=classic]` exists too.
- A new folder shows the workspace trust prompt first; a launcher that types a prompt blindly
  answers it "No, exit" (seen in the end-to-end run). `flow start` must handle that.

TOON: `serde_toon_format` 0.2 (crate name `serde_toon`) encodes tables, inline arrays and
quoting as the design expects.

## Gotchas learned

- **Old engines keep running.** Sessions run for days on the version they started with, but
  load mods from the repo folder on `/reload-plugins`. Switching plan-progress to the
  2.1.299-only `Text weight` prop blanked its pane in 2.1.296 sessions ("ui.render (Pane)
  refused: Text prop weight is not allowed"). Test mod renders under the oldest installed
  version too: `~/.local/share/claude/versions/<v> --plugin-dir <mod>` in a private tmux.
- **Never touch the default tmux server** in tests; use a private socket (`tmux -L ppshot`)
  and kill only your own session there.
- An open pane can be off screen (behind another pane's tab, or not placed); a toggle must
  check `isShown && isPlaced`, not just "is open" (fixed in plan-progress on branch
  `fix/plan-progress-toggle`).
- An agent's Bash calls do not share shell state; pass `--flow` or set `FLOW_ID` in the
  worker's environment at launch.

## Notes for the next pieces

**3 - board viewer (mod).** Designed 2026-10-14: a band above the prompt, not a pane - tab row (`All` + one tab per flow), cards with state pills on All, a hero card with timeline and decisions on a flow's tab, digits plus vim keys (h/l tabs, j/k, Enter, g, o). Off until `/flows`, remembered; stacks above skill-usage. Prototype findings: per-phase colours collapse in some themes (colour by progress instead), `Box` has no `flexBasis`, pill ends need a Nerd Font. The notes below were the pre-design starting point. Original notes: Start from plan-progress in `~/projects/claude-code-mods/plan-progress`:
store + 2 s poll + pure model (`hooks/pane.ts`) + drawing (`hooks/register.tsx`), dock at a
third of the terminal (`dockColumns`, `terminalColumnsBesideDock`). The board runs
`flow status --json` every 2 s while open (`$.process.run`), shows a clear "install flow"
state when the binary is missing, and draws one row per flow: name, state in its colour,
phase strip with durations, task bar, blocker, age; a row opens the flow's timeline. One mod
cannot import another, so shared helpers are copied. Mock of the intended look is in
`docs/design/system-approaches.html` ("The same in every approach").

**4 - adapter (mod).** In a worker, map engine events to `flow report` calls: a phase skill
starting (design-code -> design (now `plan`, and configurable: piece 12), implement-plan -> implement, review-changes -> review,
write-merge-request -> merge-request), Agent tool start/end (delegated / working), an
AskUserQuestion (waiting), a main-loop `turn.complete` (waiting), plan-progress reports
(tasks, blocked), `gh pr create` / `glab mr create` succeeding (merge-request), `session.end`
from `/exit` (ended; a hangup is not an end, so flow ui can resume the worker), and `heartbeat`
every 30 s. The flow id comes from `$FLOW_ID` set by `flow start`.
Background subagents should not count as delegated.

**5 - `flow start`.** `flow new`, then `tmux new-window -d -P -F '#{window_id}' -n <name> -c <repo> -- claude -w <name> --session-id <flow id> -n <name> "/ship-feature <request>"` with `FLOW_ID` in the
environment; record the window id (a new event or a side file) so the board can jump with
`tmux select-window`. Handle the trust prompt. Name from the ticket key (`SHOP-217` ->
`shop-217`) or the first words, `-2` when taken. Per-harness command templates come later.

**6 - auto mode (agent-skills).** ship-feature takes a mode (guided / auto). In auto,
design-code picks its recommended approach and writes the plan without review pages,
recording choices under `## Decisions`; implement-plan and review-changes run as today;
write-merge-request leads with the decisions so the one review at the end covers code and
choices. Guardrail: anything expensive to reverse (stored data, public surface,
user-visible behaviour) stops the flow even in auto. One optional, agent-agnostic line in the
skills: "if a `flow` command exists, report each phase, decision and stop". Needs evals that
prove auto picks sensibly and really stops on the expensive cases. A `flow setup` command can
install the ambient-context hook (AXI principle 7).

## flow ui (built 2026-10-14)

The vision below is built as `flow ui`, see README and `.claude/plans/plan-flow-ui.md`. Decisions:
- Our own multiplexer, not tmux or herdr: `flow server` (started by `flow ui`, a new session via
  setsid) owns every PTY and its terminal emulator (alacritty_terminal, kitty keyboard off so
  the prefix, C-space unless `[ui] prefix` sets another, stays one control byte); `flow ui` is a
  client over a Unix socket. Sessions survive the UI.
- The log is the only way a pane opens: the server reconciles every unfinished flow with a
  workspace; once opened it records `Workspace.window = "flow-ui"`, so later opens resume.
- One thread owns all server state; only the focused pane streams (changed rows, at most 60/s).
  Idle: about 0.15 % CPU and 3-5 MB each for server and UI.
- The master keeps its session across crashes (master.json), starts fresh after a stop, and runs
  the built-in `master` agent with `master.md` appended to its system prompt.
- The prefix then `Q` keeps or ends unfinished flows; ended flows keep branch and worktree until `flow clear`.
- Later: see Future improvements.

## The master and its workers talk (built 2026-10-15)

See README "The master and its workers" and `.claude/plans/plan-flow-talk.md`. Decisions:
- Messages are events in the flow's log (`message`), so the conversation is in `flow status`; the
  master is the only sender, a worker asks by ending its turn with the question.
- Delivery and waking use Claude Code's own hooks (`asyncRewake` `flow wait` on SessionStart and
  Stop), not typing into the PTY: it never mixes into what you are typing, works without flow ui,
  and the worker can tell the master's words from yours.
- The flow's mode decides who answers: auto -> the master when the code, plan or earlier decisions
  settle it; guided -> you, the master relays. `[master] wake = false` turns the master's waking
  off; its reporting hooks stay, for its row. The waiter is always wired and reads `wake` itself,
  so a change applies to a running master.
- One waiter per session (`waits/<key>.pid`, last claim wins); the master's `waits/master.seen`
  keeps what it was woken for, so nothing wakes it twice.

## Plain sessions (built 2026-10-16)

See README "Plain sessions" and `.claude/plans/plan-flow-plain-sessions.md`. Decisions:
- Plain is a third `Mode` (`plain`), not a `--mode` value: `flow start --plain <folder>` picks it,
  and refuses a request, `--mode` or `--type` with it. The dialog's mode row is auto, guided, plain.
- Its Workspace is the folder with `branch` and `slot` null, which made `VIEW_VERSION` and
  `PROTOCOL_VERSION` 2. The server did not change: it opens whatever the log records.
- It is the user's own: no first prompt, no worker system prompt, no `flow wait` hook; it never
  wakes the master and `flow send` refuses it. The reporting hooks stay, so its state shows.
- `repo_of` is None without a branch, so `flow remove` never tears down or checks a folder flow did
  not create, even one inside `.flow/worktrees`.

## Codex (built 2026-10-16, startup trust updated 2026-10-18)

See README "Agents", "How a worker reports" and `.claude/plans/plan-flow-codex.md` (its "Verified
Codex facts" list every source line). Decisions:
- **H1:** Hooks per launch use `-c hooks.<Event>=[...]` and a matching `-c hooks.state={...}`.
  saaio computes Codex's sha256 identity hash for its eight hooks, so Codex trusts only those hooks
  without writing `~/.codex`. Rejected: `--dangerously-bypass-hook-trust`, which also runs a
  cloned repository's unreviewed hooks, and installing into `~/.codex/hooks.json`.
- **F1:** A worker or plain Codex session passes
  `-c projects={"<worktree>"={trust_level="trusted"}}`. This applies to fresh and resumed starts;
  the master folder is left alone.
- **D1:** A running non-plain worker of either harness (any agent with an adapter) whose busy mark
  never said `turn` 30 seconds after launch becomes waiting with `no turn began after launch: see
  its pane` and the pane's last 12 rows (rules left out). The busy mark, which `saaio hook` sets
  on UserPromptSubmit for both harnesses, is the only proof a turn began: Claude Code reports
  `working` (OSC 7501) for an unknown first command too, and records no session of its own. The
  server latches it per pane (`PaneState.began`, reset when the pane opens) and refolds the log
  before it appends. Its first UserPromptSubmit puts it back to working. A `blocked` OSC 7501
  report before that (Codex 0.172; Claude Code 2.1.332 for its folder-trust question, `msg="trust
  this folder"`) makes it waiting at once with what the dialog needs and its message
  (`startup::dialog_question`); a login screen sends no report, so only the 30 s guess sees it.
  Codex 0.174 reports its startup dialogs only in child records of their own, the main record
  silent meanwhile (recorded, `program_status/fixtures/codex-0.174-startup.raw`):
  `state=blocked:app=codex:kind=permission:id=startup/trust`, `state=clear:id=startup/trust`,
  then `...:id=startup/hooks` (`startup/update` too, openai/codex#64384); Codex 0.172 reports
  nothing on them, and neither sends the `?` query. saaio reads `id=startup/<dialog>` as
  `program_status::Startup`, kept apart from the pane's main report; a blocked one before the
  first turn makes a working worker, or one waiting on what the server recorded since its pane
  opened (`PaneState::waits_at_start`), wait on it by name (`server/program_status.rs`
  `dialog_at_start`), since the hooks review follows the trust dialog; a resumed worker waiting
  on its own question keeps it. Every other `id` (Claude
  Code's per-task records) stays ignored. An `error` report right after working or blocked,
  while busy says a turn runs (only a harness that runs no hook on a failed turn,
  `Adapter::hooks_failed_turn`: Codex), blocks the flow with
  `turn failed: <error.message of the rollout's newest task_complete>`, else `see its pane`, and
  sets busy idle.
- Codex picks its own session id: a `session` event (`FlowView.session`, `PROTOCOL_VERSION` 4)
  records it and the rollout path; `{session}` resumes it. A Codex master keeps it in
  `waits/master.session`, forgotten when the master starts fresh. A session that never had a turn
  starts again instead of resuming.
- Codex cannot wake an idle session (no asyncRewake; an async hook's exit 2 is dropped), so:
  its synchronous Stop hook hands the news over (exit 2), and flow server types news into an idle
  pane as one bracketed paste after ten quiet seconds, only once the session had its first turn
  (`waits/<key>.busy` says idle). This is the one place flow writes into a PTY on its own.
- Instructions go through `Adapter::instruct`: Codex `-c developer_instructions=<toml string>`,
  Claude Code `--append-system-prompt` (the master too, instead of `-file`).
- `[master] agent` picks the master's agent; `[worker] agent` the worker's default (the top-level
  `agent` key is refused, naming it), the dialog's agent row the worker's.

Antigravity CLI (2026-12-16, agy 1.5.31; facts in `.claude/plans/plan-flow-agy-launch.md`): hooks
only load from files, so the server writes a global plugin when it opens an agy pane
(`Adapter::files`, a `DefaultFile`). Its one shell line needs `SAAIO_PROOF` and `SAAIO_EXE`, set
only in agy panes, and stops at `ANTIGRAVITY_AGENT`, set in agy's own shell tool, so no nested agy
reports as the worker. Rejected: a hooks file per worktree, a command that installs the plugin, a
published plugin. agy loses text pasted before its first idle report (OSC 7501), so news waits for
it (`Server::past_start`), and its sign-in report of about 30 ms at every start is ignored
(`Adapter::holds_start`).

What agy's hooks miss (2026-12-17, agy 1.5.32; facts in `.claude/plans/plan-flow-agy-status.md`): no
hook runs for a permission dialog, Esc, a refused permission, a denied subagent or a turn that fails
before its first step; only its status reports tell. A Stop hook finishes before the report that
follows it, so a report at rest while the busy mark still says turn is an end no hook told
(`Adapter::ends_unhooked`). A dialog is reported once, and the root's Stop can run while a subagent's
dialog stands, so the server shows it again on its tick (`server/dialogs.rs`). Text pasted beside the
first prompt joins its turn, so a pane opened with one counts as typed into (`PaneSpec::prompted`).

Verified on Codex 0.163.0 (recorded in `src/adapter/fixtures/codex/`):
- The subagent tool is `collaborationspawn_agent` (namespace + name) with an encrypted `message`;
  delegated shows its `task_name`. It returns at once, `collaborationwait_agent` waits.
- Bash's `tool_response` is the output string; PermissionRequest's input adds `description`.
- SessionEnd's reason is always "other": no `/exit` event, so a Codex flow never ends from a hook.
- `codex <-c hooks> resume <id>` keeps the id and fires SessionStart `source: "resume"`.
- Codex's hook-state key is `/<session-flags>/config.toml:<event_key>:0:0`; the hash is sha256 of
  compact sorted JSON naming the snake-case event, command, normalized timeout and `async: false`.
- The rollout's shell calls are code-mode `exec` scripts (`tools.exec_command({cmd:"..."})`).

Later: `codex queue --thread <id> --message` (0.163.0, experimental) starts a turn on an idle
thread, but only through Codex's shared daemon, and a session with `-c` overrides runs its own
embedded server, which queue refuses. Once the daemon takes per-session hooks, queue replaces the
server's typing.

## The master's row (built 2026-10-17)

See `.claude/plans/plan-flow-master-indicator.md`. Decisions:
- The master runs the worker's reporting hooks too (Claude Code since now, also with `[master] wake
  = false`; Codex already did). Its `flow hook` (`FLOW_MASTER=1`) appends to no log: it keeps one
  `MasterTurn { state, at }` in `waits/master.turn`, written when the state changes and at
  every rest (a turn `flow wait` wakes runs no UserPromptSubmit, so Idle can follow Idle), and
  forgotten when the server opens the master's pane.
- The server sends it with `ServerMsg::Master` (`PROTOCOL_VERSION` 5); whether you saw it is the
  UI's: a turn that ends, asks or wants permission while the master is not focused shows the
  waiting dot (an unseen Blocked the blocked dot) until its pane gets focus. The spinner turns
  while it works, focused or not. A new `flow ui` opens on the master, so it starts out seen.
- Row 0 draws the glyph a worker row draws, in the same column and `state_style` (the master has
  no phase, so phase_colors does not tint it), lit a moment on a change; the rail's 0 the same.
  Rejected: folding the master as a pseudo-flow (it would show in the Board, `--json` and status)
  and keeping "seen" in the server.
- An Esc in the master runs Claude Code's Interrupt hook (2.1.335), which sets `master.turn` idle,
  as Codex's Interrupt hook does; a StopFailure sets it blocked.

## Typing into a worker (built 2026-10-17)

See `.claude/plans/plan-flow-send-type.md`. Decisions:
- `flow send --type <flow> "<line>"` appends a `typed` event: the flow's log is the queue, and
  `waits/<id>.typed` counts the lines the server typed. It survives a server restart, and the
  protocol does not change. One line per call, a newline is refused.
- `Server::type_lines` (`server/typing.rs`) types the next line as one bracketed paste and Enter,
  once the session is idle, it had a turn (an answer), its pane has been open for ten seconds and
  nobody typed there for ten. Codex news goes through the same `type_into`.
- `waits/<key>.busy` holds `turn` (a hook or `flow wait` began a turn, or an empty file from an
  earlier flow) or `typed` (the server typed and no turn began yet), and is absent when idle. Both
  harnesses mark it now. A Claude Code Stop only marks idle, never hands news over (`flow wait`
  wakes it), and `flow wait` marks the turn it wakes, which runs no UserPromptSubmit.
- A line still `typed` after 30 seconds is let go, so a command that runs no hook (`/cost`) holds
  the queue only that long.
- Rejected: a server message from `flow send` (lost when no server runs, a protocol change), one
  call with several lines, typing into the master's pane.

Verified 2026-10-17 (Claude Code 2.1.302, Codex 0.163.0), hooks logged while lines were typed into
the pane (payloads in `src/adapter/fixtures/*/pre_compact.json`, `post_compact.json`):

| Typed | Claude Code | Codex |
| --- | --- | --- |
| a prompt | UserPromptSubmit, Stop | UserPromptSubmit, Stop |
| `/compact` | PreCompact, SessionStart (compact), PostCompact, no Stop | PreCompact, PostCompact, no Stop (SessionStart compact at the next prompt) |
| a skill such as `/commit` | UserPromptSubmit, UserPromptExpansion, tool hooks, Stop | |
| `/clear` | SessionEnd (reason clear), SessionStart (clear) | |
| `/cost` | no hook, opens a dialog that takes the next keys | |

- Both run `/compact` from a bracketed paste and `\r`.
- PreCompact begins a turn and PostCompact leaves the session idle (`Turn::Idle`, as an Esc in
  Codex). Codex runs no Stop after a compaction, so its hook hands no news over there.
- Claude Code 2.1.340 runs an asyncRewake hook on `Interrupt` but ignores its exit 2, while one on
  `StopFailure` wakes the session, as one on `SessionStart` still does after an Esc. So the waiter
  is armed on SessionStart, Stop and StopFailure, never on Interrupt: a waiter started there would
  take over from the one that wakes it (2026-12-09).
- An Esc runs Claude Code's `Interrupt` hook (2.1.335+), which appends
  `Idle { note: "interrupted" }`, the event Codex's Interrupt hook writes, and marks the session
  idle, so typed lines follow. Until 2026-12-09 the server read it from the OSC 7501 status report
  instead (idle right after working while busy said turn), which missed an Esc beside running
  background agents: the report stays working while they run. Codex's saaio hook trust is passed
  on each launch and resume.
- A worker pane that reaches no first turn in 30 seconds is shown as waiting with its screen; the
  user can answer its dialog in the pane. After the first prompt, its hooks return the flow to
  working.

## Exclusive runs: long PreToolUse holds (checked 2026-11-04)

Claude Code 2.1.318 and Codex 0.163.0, a PreToolUse hook with `timeout` 1980 that records its
ancestors and sleeps 170 s (past the 150 s saaio used before):
- Both accept the timeout and let the hook run past 150 s. Codex clamps only SessionEnd and
  Interrupt hooks (`normalize_command_hook` in codex-rs/hooks/src/engine/discovery.rs); any other
  event takes its `timeout` as given, 600 s when unset.
- The hook's parent is the agent: Claude Code runs it straight under `claude`, Codex under its
  native `codex` binary, whose parent is the `node` wrapper the pane started. So the pid the pane
  spawned is always an ancestor of the hook.
- Claude Code waits quietly: the Bash call stays pending and runs once the hook exits.
- An Esc in Claude Code while the hook waits interrupts the call and kills the hook, and no hook
  says so, so nothing follows the flow's `turn-waiting`. The next prompt's `prompted` event clears
  it, or the interrupted Idle of the Interrupt hook (2.1.335; the pane's status report until
  2026-12-09).
- Codex does not look patient. Its shell calls are code-mode `exec` scripts, which yield after
  about 30 s with "Script running with cell ID n" and no output. The model then polled with
  `wait`, issued the same command twice more (each a new hook waiting beside the first) and, after
  2.5 min, ended its turn saying the shell never answered; ending the turn cancelled every pending
  call and killed their hooks. With `echo hi` the model expected an instant answer; a test suite
  it expects to be slow, but the duplicates and the give-up are the risk.

## Context use and the running call (built 2026-12-18)

What each harness records about how full a session's context is, checked on Claude Code 2.1.348,
Codex 0.172 and agy 1.6.0:
- Claude Code: no hook payload carries tokens. Only the status line's input does:
  `context_window.used_percentage` (of the size at which it compacts on its own, null until the
  first reply), `total_input_tokens`, `context_window_size`. A `statusLine` in `--settings`
  replaces the user's, so a worker's is `saaio statusline`, which keeps the context use and then
  runs the user's own (the nearest of `.claude/settings.local.json`, `.claude/settings.json` and
  the Claude home's `settings.json`) with the same input, 5 s at most. The master gets the same
  wrapped status line (`waits/master.context`, sent on `ServerMsg::Master`, protocol 10 — older UI
  and newer server refuse each other, so run `saaio --stop`, then `saaio`).
  It runs the user's with `SAAIO_STATUSLINE=1` and does nothing itself when that is set: a user's
  status line that calls `saaio statusline` would start the next in a process group of its own,
  which the 5 s limit of the one above never kills, a chain without end (measured: about 450
  live processes for as long as it was let run).
- Codex: the rollout's `event_msg` lines of type `token_count` carry
  `info.last_token_usage.total_tokens` and `info.model_context_window`; `saaio hook` reads the
  newest at every hook (`transcript_path`). 100% is the whole window: Codex names no compaction
  point.
- agy: 1.6.x accepts `statusLine` per session in `--settings` without modifying
  `~/.gemini/antigravity-cli/settings.json`, passing `SAAIO_EXE`, `SAAIO_FLOW_ID`/`SAAIO_MASTER`,
  `SAAIO_HOME`, `SAAIO_PROOF` and `HOME` with `ANTIGRAVITY_AGENT` unset. Unlike Claude Code, agy
  sends `used_percentage: 0` with `current_usage: null` and `total_input_tokens: 0` before its
  first reply (ignored by `status_line::context`), and includes `email` (never recorded or logged).
  Status-line readings set `exact: true` on `live::Context` so `saaio hook` never overwrites them
  with the 256,000-token transcript fallback (`agy::live::CHECKPOINT_AT`), which stays active when
  no exact reading exists. User agy settings may carry `"enabled": false`, which `status_line::users`
  honors.
- The running call comes from the tool hooks of all three (`Adapter::call`: PreToolUse begins,
  PostToolUse ends, by the call's id). Claude Code (2.1.352) runs PostToolUseFailure in place of
  PostToolUse for a call that failed, such as a Read of a missing file, so that ends a call too;
  a call its sandbox or a denied permission stopped runs neither, and stays until the next call
  begins or the turn ends. Codex 0.172 and agy 1.6.0 run PostToolUse for a failed shell command
  too (checked 2026-12-18 with `ls` of a missing folder: the call was gone before the next began).
  Both facts are state, not history, so they live beside the log as `flows/<id>.call` and
  `flows/<id>.context`, replaced whole, and the fold lays them over the view (`fold::views`); a call left by an interrupted turn is forgotten when
  the turn ends and never shown outside working or delegated.

## Future improvements

- **Working across repos.** One flow ui already shows every repo's flows and the master can
  `cd` anywhere to `flow start`; three gaps remain:
  - the new-flow dialog takes the repo of the session in view; give it a repo field, prefilled
    and choosing from the repos flow has seen in its logs;
  - the sidebar and board do not say which repo a flow belongs to; show it on the flow's second
    line and on its card, grouped by repo once there are flows in more than one;
  - `flow start --repo <path>`, so the master and scripts need no `cd`.
- **The master asks a worker, the worker answers.** `flow ask <flow> "<question>"` stores the question;
  delivery needs no model decision: a busy worker gets it from its own `Stop` hook ("continue with
  this question from the master"), an idle one gets it typed into its prompt by flow server. The
  worker's next `Stop` carries its last message, which flow records as the answer. `flow ask` returns
  the answer to the master's Bash call, or "asked, no answer yet" after a timeout, the answer then
  arriving as a message in the master's session. The sidebar shows "asked by master", the timeline
  the exchange. To settle: a question arriving while you type in that pane,
  loops; start with master -> worker only.
- **A mascot.** A small character in a corner of flow ui (bottom right of the sidebar, or the bar
  when solo) that reacts to the board: idle, working while workers run, dancing when a flow opens
  its merge request, worried when one is blocked. Further on it becomes the master's face, a Jarvis
  that tells you what happened ("shop-221 needs a decision on the migration") from `flow status`,
  in a line beside it. Drawn in a few terminal rows with the theme's tokens, animated on the UI's
  existing tick; off with a setting.
- **A flow setup skill.** Built: `setup-flow` in agent-skills, linked from `docs/repository.md`.
- **The first prompt filled at `flow start`.** Today the server fills an agent's `prompt` from the
  config it loaded at its start, so a changed `[worker] prompt` needs a new flow ui while
  `[worker] agent` applies at once. `flow start` could fill the prompt and record it in the flow's
  events, so the server only reads it back.
- **`flow example config|theme`.** Prints the commented example `config.toml` or `theme.toml`
  (`config::EXAMPLE`, `default_file::THEME_EXAMPLE`), so a user who edited theirs can see every setting and
  default of the installed version, and an agent can read them without the docs. flow server writes
  the examples only when the files are missing or untouched (plan `plan-flow-release-docs.md`).
- **Extensions:** glab and ClickUp as data sources (ticket as the request, MR and pipeline status
  per flow); the new-flow dialog's "from ClickUp" list in the design waits for this.
  Decide whether both should match.
- **Notifications (built for 0.2.0, `plan-flow-desktop-notifications.md`).** When a flow turns
  waiting or blocked out of sight (another pane in view, or the terminal unfocused, from focus
  reporting saaio keeps on), the UI writes one sequence picked from the environment: OSC 9, OSC 777
  for foot, rxvt and VTE, the bell for Alacritty and Terminal.app; through tmux's passthrough inside
  tmux. `[ui] notify`.
- **Subagents in the sidebar.** `delegated` names the background subagents a Claude Code turn
  ended beside; while the turn runs they are not counted, so a worker running three in parallel
  looks merely working. Count every running subagent from the harness's start and stop hooks
  (Claude Code's subagent hooks, Codex's equivalents), show the count beside the state glyph (`◐ 3`)
  while any run, and list their tasks in the board's detail view.
- **No messages between workers (decided 2026-10-16).** Each flow keeps its own branch so its work
  stays independent and reviewable; workers sending each other messages would couple flows through
  conversations nobody reviews, allow loops (A asks B, B asks A) and hide who decided what. A worker
  may read other flows (`flow status --all`, their plans), like any node reading a CAN bus; whatever
  it needs from another flow it says at the end of its turn, and the master (later `flow ask`) passes
  it on.
- **No real bus for now (decided 2026-10-16).** flow is a publish/subscribe log with one supervisor:
  status works like CAN (workers report unasked into the logs, each reader filters, `fold::changes`
  drops what changes nothing), control like LIN (only the master sends, one flow per message), except
  that the master is woken instead of polling. flow server and `flow wait` poll the store every
  500 ms. A hub over the server's socket, with hooks pushing to it, would still have to write the logs
  (they survive crashes, and reporting works without flow ui), still could not wake Codex, and would
  gain at most half a second. Revisit when flow spans machines or needs sub-second reactions.

## Long-term vision: `flow` as its own TUI

Jan's picture (2026-10-14): `flow` becomes a terminal UI of its own - one big master pane
with the worker sessions as small tabs, integrated with glab and ClickUp - instead of a
board inside Claude Code plus tmux windows.

Why the current design carries over:
- The board is just another reader. Every flow's state is already in the event logs and
  `flow status --json`; a full-screen `flow` UI reads the same data the Claude Code band
  reads, so nothing in pieces 1-5 is wasted.
- Starting sessions is already planned. `flow start` (piece 5) launches workers; in the TUI
  it would start them inside `flow` instead of in tmux windows.

What it would take, in Rust:
- A TUI layer, such as `ratatui`.
- Pseudo-terminals for the Claude sessions, such as `portable-pty`.
- Terminal emulation to draw each session inside a tab, such as `vt100` or `wezterm-term`.

That is a small tmux of its own: the master pane, the other sessions as tabs, focus
switching and input routing. Embedding a full TUI like Claude Code is the hard part:
resizing, scrollback, mouse and key handling.

Alternatives to weigh before building it:
- tmux as the engine, `flow` as the brain: `flow` drives tmux in control mode and draws
  its dashboard around it. Less to build, less design control.
- Headless sessions through the Agent SDK: `flow` renders the conversations itself. Full
  design control, but the workers lose Claude Code's own UI and the mods.

Integrations as data sources:
- ClickUp tickets become the flow request ("ship SHOP-217" already plans to read the
  ticket). `~/projects/clickup-cli` is a Go CLI (a clone of `iamcommee/clickup-cli`) that
  lists assigned tasks and shows task details, with a Claude Code skill; `flow` could call
  it or talk to the ClickUp API directly.
- glab / gh give each flow its merge request and pipeline status, as the merge-status mod
  does today (`~/projects/claude-code-mods/merge-status`).

## Where things are

- This repo: `~/projects/flow`, private on GitHub at https://github.com/JanSuthacheeva/flow. Plans: `.claude/plans/plan-flow-core.md`, `plan-flow-start.md`, `plan-flow-ui.md` (branch `flow-ui`).
  Design pages: `docs/design/` (system approaches round 2, core approaches, core
  implementation) - open them in a browser or with `npx -y lavish-axi <file>`.
- Mods: `~/projects/claude-code-mods` (plan-progress, skill-usage, merge-status), installed
  from its folder marketplace. Branch `fix/plan-progress-toggle` is unpushed: the toggle fix
  and the revert of the `weight` change, which `origin/main` still has.
- Skills: `~/projects/agent-skills` (design-code, implement-plan, review-changes,
  write-merge-request; ship-feature planned).
- Claude memory for the mods project: `~/.claude/projects/-Users-jansuthacheeva-projects-claude-code-mods/memory/`
  (`flows-system.md`, `mods-old-engine-compat.md`).

# Plan: agy-launch - agy as a harness for workers, the master and plain sessions

Part 2 of 3 of agy as saaio's third harness. Part 1: `plan-flow-agy-hooks.md`. Permission dialogs
by OSC 7501, Esc and the transcript peek are flow agy-status.

- Implementation page: https://claude.ai/artifact/4JUteqqUuPJsAiXaWaVgYL
- Approaches page: https://claude.ai/artifact/JBNEUFrd8GgCP9jjYdobMv
- The three-flow plan: https://claude.ai/artifact/W8pbpPmiuECGezdPh8F5pa

## Decision

- Approach A (Jan, through the master, 2026-12-16): the server writes the global saaio plugin,
  `~/.gemini/config/plugins/saaio/{plugin.json,hooks.json}`, when it opens an agy pane, as a
  `DefaultFile`: an edited file is never overwritten. Docs and changelog say so.
- agy's sign-in report at every start is ignored.
- News is held until an agy pane is past its start, by agy's own idle report. agy only; Codex
  keeps its rule.
- Later choices: the recommended option, without asking, unless destructive, a change of scope or
  without a clear recommendation.

## Verified with agy 1.5.31 (2026-12-16, scratch folders)

- Two plain files in the global plugin folder load (no manifest, no install step). The same plugin
  in a project's `.agents/plugins/` ran every hook. Hooks run through `sh -c` in the plugin folder
  and see the pane's environment. `agy plugin disable saaio` stops it from loading.
- `--settings '{"trustedWorkspaces":[<folder>]}'` opens a new folder without a dialog and saves
  nothing.
- `-i=<prompt>` takes a prompt of any text, several lines included; `-i=` (empty) opens an empty
  prompt; a later `-i <text>` wins over an earlier `-i=`.
- `--conversation <id>` resumes without SessionStart; the first launch's instructions stay in the
  conversation. An unknown id opens an empty conversation and does not exit. A conversation is
  `~/.gemini/antigravity-cli/conversations/<id>.db`.
- At a start agy reports `blocked:kind=auth` for about 30 ms, then `idle`, or, in an untrusted
  folder, `blocked:kind=permission` "Trust this folder?" with no idle between. Text pasted before
  the idle report is lost; pasted at it, it began a turn 5 times of 5.
- agy's shell tool sets `ANTIGRAVITY_AGENT`; the session's own hooks do not see it.

## Units

### `src/adapter/agy/hooks.json`, `src/adapter/agy/plugin.json` (new)

One entry `saaio` with SessionStart, PreInvocation, PostInvocation, Stop (flat), PreToolUse and
PostToolUse (`matcher` `*`). Timeout 10 s, PreToolUse 1980 s (it waits for a turn or services).
Every command is:

```sh
[ -n "$SAAIO_PROOF" ] && [ -n "$SAAIO_EXE" ] && [ -z "$ANTIGRAVITY_AGENT" ] && exec "$SAAIO_EXE" hook agy || echo '{}'
```

### `src/adapter/agy.rs`

```rust
/// The global saaio plugin's files under agy's home and their text.
pub fn plugin(gemini_home: &Path) -> Vec<(PathBuf, DefaultFile)>;
/// SAAIO_EXE, and ANTIGRAVITY_AGENT empty.
pub fn pane_env(flow_exe: &Path) -> Vec<(String, String)>;
/// `--settings {"trustedWorkspaces":[folder]}`.
pub fn trusted_folder(folder: &Path) -> Vec<String>;
```

### `src/adapter/transcript.rs`

```rust
/// conversations/<id>.db exists; a folder that cannot be read for another reason than its absence
/// counts as kept.
pub fn agy_kept(gemini_home: &Path, session: SessionId) -> bool;
```

### `src/adapter.rs`

```rust
/// Where the harnesses keep their files: Claude Code's home and agy's (~/.gemini).
pub struct Homes { pub claude: PathBuf, pub gemini: PathBuf }

/// The files the harness needs on disk before it starts: agy's plugin.
pub fn files(self, homes: &Homes) -> Vec<(PathBuf, DefaultFile)>;
/// The environment the harness's hooks need in every pane: agy's SAAIO_EXE.
pub fn pane_env(self, flow_exe: &Path) -> Vec<(String, String)>;
/// Changed: takes Homes; agy asks agy_kept.
pub fn conversation(self, homes: &Homes, session: SessionId) -> bool;
/// The harness's name when saaio tells it to trust a worktree: Codex, agy.
pub fn trusts_worktrees(self) -> Option<&'static str>;
/// False for agy's sign-in report, which it sends at every start.
pub fn holds_start(self, need: Option<Need>) -> bool;
/// True when the harness reports its prompt at every start, so nothing is typed before: agy.
pub fn reports_prompt(self) -> bool;
```

`wiring` and `plain_wiring` give agy `trusted_folder`; `wire_master` pushes `-i MASTER_OPENING` at
the end for a fresh agy master.

### `src/config.rs`

Built-in `agy`: `["agy", "-i={prompt}"]`, resume `["agy", "--conversation", "{session}"]`, adapter
agy. `examples/config.toml` names it; v0.3.1's example goes to `examples/earlier/config-v5.toml`.

### `src/launch/pane.rs`, `src/server/master.rs`

`worker_spec` and `MasterRecord::spec` add `adapter.pane_env(&env.flow_exe)`, plain sessions too.

### `src/server.rs`, `src/server/panes.rs`, `src/server/pane_state.rs`

`ServerPaths.claude_home` becomes `homes: Homes`. `open_pane` ensures `adapter.files` before the
program starts. `PaneState.rested`: the program reported itself at rest since it opened.

### `src/server/news.rs`, `src/server/typing.rs`, `src/server/program_status.rs`

```rust
/// Whether the pane's harness is past its start: agy once it reported itself at rest, or, when it
/// reported nothing at all, once open for `timing.quiet`; every other harness always.
fn past_start(&self, key: &PaneKey, now: Instant) -> bool;
/// The decision behind it (pure).
fn at_prompt(rested: bool, reports: bool, opened_at: Option<Instant>, now: Instant, wait: Duration) -> bool;
```

`deliver_news` and `type_lines` both ask it. `blocked_at_start` skips a report `holds_start`
refuses, before and after, so the trust dialog that follows it still counts.

### `src/cli/*`, `src/main.rs`, `src/system.rs`

`Env::gemini_home()` (`~/.gemini`); a set, non-empty `ANTIGRAVITY_AGENT` is an agent's shell;
`refuse_untrusted` and `output::trust::untrusted(repo, hooks, harness: Option<&str>)` name agy;
`TOOLS` gains agy.

## Call chains

1. Worker: `saaio start --agent agy` -> `refuse_untrusted` (untrusted: refused before anything is
   created) -> Workspace event -> `reconcile` -> `worker_spec` -> `open_worker` -> `open_pane` ->
   `Adapter::files` -> `DefaultFile::ensure` -> `Host::open`. A file that cannot be written: Err ->
   flow blocked `could not start the agent: could not write ...`.
2. Hook: agy -> the plugin's line -> `$SAAIO_EXE hook agy` (part 1). No key: `{}`.
3. Resume: `Server::conversation` -> `agy_kept` -> `--conversation <id>`, or fresh when it is gone.
4. News: tick -> `deliver_news` -> `server_delivered`, `quiet`, `past_start` -> `type_into`.
5. Master: `open_master` -> `MasterRecord::spec` -> `wire_master` (`-i MASTER_OPENING` when fresh)
   -> `open_pane`. A file that cannot be written: the master's pane fails with the reason.
6. Start reports: `blocked:auth` ignored -> `idle` sets `rested`; `blocked:permission` -> Waiting.
   A real sign-in: after 30 s Waiting `no turn began after launch`, with the pane's text.

## Test seams

- `agy/tests.rs`: the plugin's JSON (events, timeouts, matcher) and its line run by `sh` in all
  four guard cases. `adapter.rs`: the arms. `transcript.rs`: `agy_kept`.
- `config`, `pane.rs`, `master.rs`: argv and environment of worker, plain, resumed, master.
- `server/tests`: a stand-in agy over a real socket: the plugin is written before it starts, an
  edited one stays, a file in the way blocks the flow, news waits for idle, auth alone records
  nothing, trust after auth does.
- `tests/cli`: `saaio start --agent agy` in an untrusted repo.

## Assumptions

1. `~/.gemini` from `$HOME`; no variable of its own (agy reads none).
2. An edited plugin file is kept silently, as master.md is.
3. A plugin the person disabled is not enabled again; the worker then shows the stalled start.
4. The master is not passed trust, as for Codex.
5. saaio passes agy no `--mode`.
6. A resumed agy session keeps its first launch's instructions; documented as a gap.
7. Files under `~/.gemini/config/plugins/saaio` are 0600 in a 0700 folder.

## Changed while building

- The tasks were committed in slices that leave no unused code: plugin with its write, launch
  arguments, start reports with the hold, trust with the probe.
- `master.md` names `--agent agy` (the text before it is `master-v15.md`).
- Found by the end-to-end run: the emulator keeps a tab as `\t` in its cell, agy draws with tabs,
  and the UI wrote it to the real terminal (a panic in a debug build). `Terminal::row` gives a
  blank instead.
- End-to-end, agy 1.5.32: the plugin ran from each scratch folder's `.agents/plugins`, since a
  scratch home has no sign-in; the global folder was shown to be written and, before, to load.
  Not shown together: hooks running from the global folder.

## Tasks

- [x] Add the plugin files, `agy::plugin`, `agy::pane_env`, `agy::trusted_folder` and `transcript::agy_kept` with unit tests, the plugin's line run by `sh` in every guard case included
- [x] Add `Homes` and the `Adapter` methods (`files`, `pane_env`, `conversation`, `trusts_worktrees`, `holds_start`, `reports_prompt`), the agy arms of `wiring`, `plain_wiring` and `wire_master`, and `Env::gemini_home`, wired through `ServerPaths`, with unit tests
- [x] Add the built-in agy agent, its example and `config-v5.toml`, and `pane_env` in `worker_spec` and `MasterRecord::spec`, with argv and environment tests for a worker, a plain session, a resume and the master
- [x] Ensure `Adapter::files` in `open_pane`, with server tests: written before the program starts, an edited file kept, a failed write blocks the flow (and fails the master's pane) with the reason
- [x] Ignore agy's sign-in report in `blocked_at_start`, with tests that the trust dialog after it still waits and a lasting sign-in ends as a stalled start
- [x] Hold news and typed lines with `past_start` and `PaneState.rested`, with server tests for an agy pane before and after its idle report and one that reports nothing
- [x] Refuse an untrusted repository for agy in `saaio start`, count `ANTIGRAVITY_AGENT` as an agent's shell and add agy to `TOOLS`, with CLI tests
- [x] Update docs/*.md, README.md, ROADMAP.md, CHANGELOG.md and CLAUDE.md
- [x] End-to-end check with real agy in scratch folders and a scratch store: a worker with a tool call and a queued master message, a server restart that resumes it with news waiting, a plain session, the master; the real `~/.gemini/config` unchanged

## Review

Reviewed 2026-12-16 at d969d21 against main, without the conversation that built it. No defect
found in the production code.

**Fixed**

- Two tests were missing: with `past_start` taken out of `typing.rs`, and with a reopened pane
  keeping `rested`, every agy server test still passed. Two new tests fail on those changes
  (76f790a).
- `saaio --help` said trust covers Codex's worktrees only, and no page named `SAAIO_EXE`
  (2dfbe1f; help text, comments and docs only).
- New asserts of the shape main removed in #148, which clippy on stable denies (e43e526).

**Open**

- The branch conflicts with main (2794745) in `CLAUDE.md` (the list of plans: keep both new names)
  and `src/adapter.rs` (the agy test: keep this branch's, already in main's form). Merge main
  before the pull request, then run the checks again.
- Hooks running from the real global plugin folder were never seen, only the files loading from it
  and the hooks running from a project's folder. Recommended: one real worker before the release.
- Not provable without agy: a worker whose conversation is gone starts again with its first prompt,
  and news waiting for it is pasted at the same idle report. Recommended: try it in agy-status.
- An agy that reports nothing for its first 10 s counts as one that never reports, so news typed
  then can be lost on a very slow start. Accepted as planned: waiting longer would hold news from an
  agy that cannot report.

Decided 2026-12-16 by the recommendations, as Jan asked through the master: main is merged; the
other three need no change here. The real worker is to run before the release, and the waiting
news of a restarted worker goes to agy-status.

**Where to look**

1. `src/adapter/agy/hooks.json` and `agy::plugin`, then `Server::open_pane` and `write_files`: what
   is written to the person's own agy folder, when, and what a failed write does.
2. `Server::past_start` and `at_prompt` (`src/server/news.rs`), with `rested` in
   `program_status.rs` and `panes.rs`: when text is typed into an agy pane.
3. `transcript::agy_kept` through `worker_spec`: resume, or start again.
4. `refuse_untrusted` (`src/cli/commands/start.rs`): agy gets a worktree's trust only in a trusted
   repository.

The rest is routine: docs, the config example, `master-v15.md` and `config-v5.toml` (compared
byte for byte with main's master.md and v0.3.1's example).

**Checks**

Tests with all features, clippy and fmt passed at 2dfbe1f; only this plan changed since. Clippy
1.99.1 still names nine asserts, all in places main fixed in #148. The security review's
checklist was gone through in the same pass, not by a separate agent: no finding. The fixes were
not reviewed independently; none changes what production code does beyond the help text.

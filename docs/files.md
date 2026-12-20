# Files

- [Introduction](#introduction)
- [The config folder](#the-config-folder)
- [The store](#the-store)
- [The shared folder](#the-shared-folder)
- [In a repository](#in-a-repository)
- [Read elsewhere](#read-elsewhere)
- [Removing saaio](#removing-saaio)

## Introduction

saaio keeps nothing hidden: every file it reads or writes is listed on this page, and all of them
are plain text. They live in four places: the config folder, which is yours to edit; the store,
where a project's flows are recorded; the shared folder, which every project uses; and the
`.saaio` folder in your repository. Only the config folder is meant for editing.

## The config folder

The config folder holds your settings. It is the folder of `$SAAIO_CONFIG` if set, else
`$XDG_CONFIG_HOME/saaio`, else `~/.config/saaio`:

| File | Holds |
| --- | --- |
| `config.toml` | settings ([configuration.md](configuration.md)) |
| `theme.toml` | colors ([themes.md](themes.md)) |
| `themes/<name>.toml` | themes `theme.toml` can extend, often written by another tool |
| `master.md` | the master's instructions ([flows.md](flows.md#the-master)) |

`saaio server`, which the UI starts, writes `config.toml`, `theme.toml` and `master.md` when they
are missing. An edited file is never overwritten, and a newer saaio refreshes `master.md` and
`config.toml` only while they still hold an earlier default.

## The store

A store is where saaio records a project's flows. Each git repository gets its own, so the flows
of one project never mix with another's. saaio picks the first of these that applies:

1. `$SAAIO_HOME`
2. in a git repository: `projects/<repository>` in the shared folder. A worktree or a subfolder uses
   its main repository's store.
3. the shared folder itself (`$XDG_STATE_HOME/saaio`, else `~/.local/state/saaio`)

`<repository>` is the repository's folder name. A second repository with the same folder name gets
`<repository>-2`, a third `-3`. A store stays with its repository even once that repository is
gone: a repository moved to another folder starts with a new store, and its earlier flows stay
readable with `SAAIO_HOME=~/.local/state/saaio/projects/<repository>`.

The UI passes its store to every session it opens as `SAAIO_HOME`, so a worker reports into its
flow's store from any folder. A store holds:

| File | Holds |
| --- | --- |
| `flows/<id>.jsonl` | one flow's events, one JSON line each, append-only |
| `flows/<id>.alive` | modification time is the flow's last heartbeat |
| `flows/<id>.call`, `flows/<id>.context` | the tool call the flow's worker runs now, and how full its context was when its harness last said. Replaced whole on each change, since neither is history; removing the flow deletes them. |
| `hooks/<id>/<hook>.log` | the whole output of the flow's last run of `.saaio/setup`, `teardown`, `pause` or `resume`, stdout and stderr in order. Each run replaces the file before; removing the flow deletes the folder. |
| `waits/` | wake-up state: each session's waiter, messages given to a worker, lines typed into a worker's pane, whether a session is busy, what the master last saw, the master's turn, context use (`master.context`) and its Codex session id, a hash of each session's key, and the pid of each worker's agent |
| `turns/0.lock` | held by the worker whose heavy command runs ([repository.md](repository.md#heavy-commands)), naming it. Freed when the process that holds it exits. |
| `server.sock` | the socket between the UI and the server, owner-only. If its path would be 100 bytes or longer: `saaio-<uid>/<hash>.sock` in `$XDG_RUNTIME_DIR`, else `$TMPDIR`, else `/tmp`, with the log next to it as `<hash>.log`. saaio uses that folder only while it is yours and closed to others (`0700`), and talks only to processes of your user. |
| `server.log` | what the server did and what failed, with the errors of the hooks and the UI. The start line names the versions of saaio, the OS and the tools saaio calls. Copied to `server.log.1` and emptied once it passes 1 MiB. |
| `master.json` | the master's session id and folder, for resuming after a restart |
| `repo` | in a project store: the git folder of the repository it belongs to. A store without it is taken by the first repository of its name. |

> [!NOTE]
> The event log is private and may change. Read flows with `saaio status --json`
> ([json.md](json.md)).

## The shared folder

Some things belong to no single project: the list of stores, the slots, the repositories you
trust. They live in the shared folder, `$XDG_STATE_HOME/saaio`, else `~/.local/state/saaio`,
regardless of `SAAIO_HOME`. Outside a repository, it is also the store:

| File | Holds |
| --- | --- |
| `projects/<repository>/` | one repository's store |
| `stores/<hash>` | one store's folder, so `saaio status --all` finds every project; `<hash>` is the folder's path hashed. Dropped when the folder is gone, and when another entry names the same folder. |
| `slots/<n>` | the flow holding slot `n`. Counts only while that flow is unfinished. |
| `slots/.lock` | held while a slot is claimed, so two starts never get the same slot |
| `trusted/<hash>` | one repository you trusted with `saaio trust` or in the new-flow dialog ([repository.md](repository.md#trust)) |
| `reports/` | the files `saaio bug-report` writes ([troubleshooting.md](troubleshooting.md#reporting-a-bug)) |
| `update.json` | when the UI last looked for a newer release, and the latest it found ([configuration.md](configuration.md#ui)) |

## In a repository

A repository tells saaio about itself in its `.saaio` folder, which you commit, except the
worktrees:

| File | Holds | Committed |
| --- | --- | --- |
| `.saaio/config.toml` | the branch convention and the heavy commands ([repository.md](repository.md#branch-names)) | yes |
| `.saaio/setup`, `.saaio/teardown` | the scripts run in each worktree ([repository.md](repository.md#setup-and-teardown)) | yes |
| `.saaio/pause`, `.saaio/resume` | the scripts that pause and resume a resting flow's services ([repository.md](repository.md#pause-and-resume)) | yes |
| `.saaio/worktrees/<name>` | each flow's worktree. `.saaio/worktrees/` is listed in `.git/info/exclude`. | no |

## Read elsewhere

For the peek, saaio reads a worker's transcript where its harness keeps it:

| File | Purpose |
| --- | --- |
| `~/.claude/projects/...` (or under `$CLAUDE_CONFIG_DIR`) | a Claude Code worker's transcript, for the peek |
| `~/.codex/sessions/...` (or under `$CODEX_HOME`) | a Codex worker's transcript, the one its hooks name, for the peek. A file elsewhere is not read. |

saaio writes nothing to `~/.claude` or `~/.codex`: its hooks are passed on each agent's command
line. Before it resumes an agy session, it looks whether agy still has the conversation, in
`~/.gemini/antigravity-cli/conversations`.

## Written elsewhere

| File | Purpose |
| --- | --- |
| `~/.gemini/config/plugins/saaio/plugin.json`, `hooks.json` | saaio's plugin for Antigravity CLI, written when saaio opens an agy session. It does nothing in a session saaio did not open ([agents.md](agents.md#the-plugin)). |

## Removing saaio

saaio installs nothing into your agents except its agy plugin. Removing it is a matter of stopping
it and deleting its folders:

```sh
saaio --stop      # end the server and every session
saaio clear       # or saaio remove <name>, for flows whose worktrees you want gone
rm ~/.local/bin/saaio    # or cargo uninstall saaio, when built from source
rm -rf ~/.config/saaio ~/.local/state/saaio   # and any SAAIO_HOME you used
rm -rf ~/.gemini/config/plugins/saaio   # if you ran agy in saaio
# and a completion script you saved, such as ~/.zfunc/_saaio
```

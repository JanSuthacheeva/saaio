# Changelog

All notable changes to saaio are listed here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and saaio uses
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.4.0] - 2026-12-20

A minor release: `saaio status --json` is version 5, which can break a program that reads it.
Updating from 0.3.x: run `saaio update`, then `saaio --stop`, then `saaio`. The UI and the server
speak a new protocol (version 10), so the server has to start again on the new version.

### Added

- Antigravity CLI (`agy`) as a third harness, experimental: `saaio start --agent agy`, the new-flow
  dialog, plain sessions, and the master with `[master] agent = "agy"`. Its state comes from its
  hooks and status reports, permission dialogs and an Esc included, the peek reads its transcript,
  it resumes after a restart, and the master's messages reach it. agy takes hooks only from
  files, so saaio writes a plugin to `~/.gemini/config/plugins/saaio` when it opens an agy session;
  the plugin does nothing in any other session, and saaio never overwrites it once you edited it
  ([agents.md](docs/agents.md#antigravity-cli), [flows.md](docs/flows.md#antigravity-cli)).
- The sidebar shows how full each session's context is, the master's (`0`) included, as a line
  with its percent under the name; the rail shows it as a tile. It is colored as the session nears
  the point where it needs `/compact`, as common status lines are: green (`done`) up to 50%, yellow
  (`waiting`) above 50% to 80%, and red (`blocked`) above 80%, the percent standing out above 50%.
  It works for Claude Code, Codex and agy. For Claude Code and agy, saaio wraps the session's
  status line with `saaio statusline` (`saaio statusline agy` for agy) per session without
  changing your saved settings, and still runs and shows your own; agy's percentage is its exact
  `context_window.used_percentage`, the one its auto-compaction uses, with the 256,000-token
  transcript count as the fallback, and account fields such as `email` are never recorded or
  logged ([ui.md](docs/ui.md#context-use), [agents.md](docs/agents.md#status-line)).
- The sidebar names the tool call a worker runs now, such as `running cargo test` or
  `editing src/export.rs`, and the time it has worked in its current phase.
- `saaio status` lists each flow's `context`, and `saaio status <flow>` its `doing` and `context`;
  `--json` carries them as `call` and `context` ([json.md](docs/json.md#a-flow)).
- `saaio setup [<flow>]` runs a flow's `.saaio/teardown`, then its `.saaio/setup` again, with its
  slot and worktree, without removing it; `C-space s` and the board's `s` do it in the UI, after
  `y`. A worker can run it for its own flow once it fixed the cause
  ([cli.md](docs/cli.md#saaio-setup)).
- The whole output of each `.saaio` script, stdout and stderr in order, goes to
  `hooks/<flow id>/<script>.log` in the store, and a failed setup names the file
  ([files.md](docs/files.md)).

### Changed

- `saaio status --json` is version 5: each flow gains `call`, `context` and `setup`. The status
  list has a `context` column after `tasks`.
- A sidebar row shows the time worked in the current phase where the plan's task count was; the
  count stays on the board and in `saaio status`.
- A failed setup stays in `saaio status`, the sidebar and the board until a setup run passes,
  instead of going away with the worker's first prompt ([json.md](docs/json.md#setup)). The worker
  and the master are told, with the path of the whole output.
- A failed script's reason is the last line it printed on stdout or stderr, no longer stderr first.
- A worker held by a dialog at its start waits with `... holds this worker`, no longer `... holds
  the first turn`, which was wrong for a resumed worker.

### Fixed

- The UI's question whether to trust a repository is titled `trust`, and any other key `starts
  nothing`; it read `clean up` and `keeps the flow`.
- A worker that asks a question and then lists the options to pick from is `waiting`, not done
  or idle with the last option as its note.
- A tab a session prints, as Antigravity CLI and `make` do, no longer reaches your terminal as a
  tab, which shifted the rest of that line and the sidebar beside it.
- On Linux, a session that exited before it read everything typed into it no longer leaves a
  thread and its pseudo-terminal open in `saaio server` until the server stops.
- A Claude Code worker or master woken for news more than 8 times in a row without calling a tool,
  such as a master noting each flow that stopped, no longer stops being woken. Claude Code 2.1.333
  added that limit; saaio raises it to 100 ([agents.md](docs/agents.md#claude-code)).
- A resumed Claude Code worker or master follows the instructions saaio gives it at this launch:
  a stacked worker whose base merged targets its new base, and the master reads your latest
  `master.md`. Before, Claude Code kept the instructions of the session's first launch. Needs
  Claude Code 2.1.257 or later ([agents.md](docs/agents.md#claude-code)).
- A Codex worker held by a dialog before its first turn turns `waiting` at once instead of after
  30 seconds; this needs Codex 0.172 or later. With Codex 0.174 it names one of Codex's startup
  dialogs, the folder trust dialog, the hooks review or the update prompt, such as `the hooks
  review holds this worker` ([flows.md](docs/flows.md#codex)).
- On macOS, `server.log` could stop rotating once it passed 1 MiB, every line going to
  `server.log.1` instead. It is now copied to `server.log.1` and emptied in place, never moved.
- Quitting saaio with the prefix, `Q`, then `y`, `k` or `e` could leave the server and every
  session running on a busy machine while the focused pane printed, though the UI said it
  stopped.
- A pane whose pseudo-terminal macOS never hands over, which can happen on a busy machine, no
  longer freezes the server and with it every session: after 10 s that pane fails, and its flow
  shows `blocked` with the reason. A pseudo-terminal that fails to open is tried three times.
- A Claude Code worker or master whose turn ends while its background subagents still run shows
  `delegated` with their names, instead of `done` or `idle`, and the master is no longer woken
  for it; it turns `idle` or `done` once a turn ends with none left running
  ([flows.md](docs/flows.md#claude-code)).
- A Claude Code worker whose kind calls a skill you have not installed, such as `ship-feature`,
  no longer waits forever at `working`: `saaio start` sends a built-in prompt that calls no skill
  and says so ([configuration.md](docs/configuration.md#without-matching-skills)).
- A worker or the master stopped before its first message, for example on Claude Code's
  folder-trust question, starts fresh instead of failing with `No conversation found`
  ([ui.md](docs/ui.md#after-a-crash-or-a-reboot)).
- `saaio remove` or `saaio clear` within a few seconds of a worker reopening no longer opens
  the worker again and reports its pane as `timed out`.
- Esc in a Claude Code worker or master ends its turn in saaio too, also while background agents
  run: the spinner stops, the flow shows `idle interrupted`, lines queued with
  `saaio send --type` are typed and `waits turn` clears. It needs Claude Code 2.1.335 or later,
  which runs a hook on Esc ([flows.md](docs/flows.md#claude-code)).
- A Codex worker whose turn fails, on a rate limit, an unsupported model or a lost connection, is
  `blocked` with Codex's error instead of staying `working`, and saaio types the master's news
  into it again; this needs Codex 0.172 or later. A Claude Code worker or master whose turn fails
  on an API error is blocked too, with the error's type and message, so a rate limit, which
  passes, reads apart from a broken sign-in ([flows.md](docs/flows.md#codex)).
- A Claude Code worker stuck before its first turn, on an unknown first command, the
  folder-trust question or a login, turns `waiting` with what its pane shows and wakes the master,
  instead of showing `working` forever: at once for the trust question, else 30 seconds after
  launch, as a Codex worker does ([troubleshooting.md](docs/troubleshooting.md)). A worker that
  was working when the server stopped, such as on `saaio --stop`, and starts no turn once resumed
  turns `waiting` the same way, Codex and Claude Code alike.
- A busy machine no longer shows a Claude Code pane drawing itself slowly from top to bottom:
  saaio tells Claude Code which terminal it is (XTVERSION), so Claude Code marks each redraw as
  one and saaio shows it only when it is whole.
- A flow whose log a crash cut short in the middle of a line keeps its next event: saaio starts
  it on a line of its own instead of gluing it onto the broken one, which lost both. A cut inside
  a non-ASCII character no longer makes the flow disappear from saaio.

## [0.3.1] - 2026-11-20

### Fixed

- A worker woken with the master's message no longer gets saaio's own error above it when its
  busy mark cannot be written; the error goes to server.log.
- A heavy command listed under `[exclusive]` no longer loses its turn while it runs on a busy
  machine, so another worker's heavy command waits for it instead of running beside it.

## [0.3.0] - 2026-11-15

A minor release: `saaio status --json` is version 4, which can break a program that reads it.

### Changed

- `saaio status --json` is version 4: a phase step's `status` can be `stale`, done before but
  undone since the flow went back to an earlier phase. A program that reads it should accept
  `stale` and version 4 ([json.md](docs/json.md#versions)). The TOON agents read is unchanged.

### Added

- The documentation is online at [saaio.dev](https://saaio.dev): searchable, in light and dark,
  readable on a phone, and built from the Markdown in the repository on every merge.
- An error that only a person may overrule says so in a `refusal` line (`uncommitted`,
  `unmerged` or `untrusted`), so a script or agent can tell it apart without reading the
  message ([cli.md](docs/cli.md#output-errors-and-exit-codes)).

### Fixed

- A flow asked for another change after its review goes back to `implement`: the sidebar and the
  board show review and merge-request as stale until they run again, instead of staying at review
  or showing every step finished. A phase skill the worker runs after the merge request opened
  moves the flow too.
- A panic in the terminal UI ends it and gives the terminal back, with a line that says where its
  backtrace is, instead of leaving it running unresponsive; the server and its sessions keep
  running, so `saaio` attaches again.
- `saaio update` names each server of another version once, and `saaio status --all` each
  project once: a store registered twice (by a shared folder moved by hand, or `SAAIO_HOME`
  with a trailing slash) no longer shows up twice, and its extra entry is cleaned up.
- The docs no longer say that `cat pint.log` waits for a heavy command's turn: a word such as
  `pint.log` does not match `pint`, and `files.md` names the heavy commands among what a
  repository's `.saaio/config.toml` holds.

## [0.2.1] - 2026-11-05

### Added

- Heavy commands run one at a time per project: list them in a repository's
  `.saaio/config.toml` (`[exclusive] commands = ["artisan test", "pint", "phpstan"]`), and a
  worker's shell call that runs one, also through `docker compose exec`, `docker exec` or Laravel
  Sail, waits while another worker of the project runs one. The sidebar says `waits turn` and
  whose run it waits for, the board card `working · waits turn`, `saaio status` and `--json` a
  `turn`. A run in the background keeps the turn until its process exits; a crashed worker or a
  killed run frees it at once. `[exclusive] enabled = false` in your config.toml turns it off.

## [0.2.0] - 2026-11-02

Updating from 0.1.x: run `saaio update`, then `saaio --stop`. 0.2.0 refuses a 0.1.x server that
still runs; once it is stopped, the next `saaio` starts the server on the new version. An agent
you defined in config.toml with its own `prompt` now sends it for every kind of flow: leave the
`prompt` out to get each kind's.

### Added

- `saaio start --base <branch>` and a base row in the new-flow dialog start a flow's worktree from
  another branch, such as the branch of the flow before it, so each merge request of a stack runs
  as a flow of its own. The worker is told its merge request targets that branch; `saaio status`
  and `--json` (`workspace.base`) show it. When the base merges, the flows on it move onto the
  branch it merged into and their workers are told to rebase, also when the base is removed or
  cleared after its merge. `saaio remove` of a base names the flows that stand on it.
- Desktop notifications: when a flow or the master starts waiting or is blocked while you aren't
  looking at it, in another session or another window, the UI has your terminal raise a
  notification (OSC 9 in Ghostty, iTerm2, kitty and WezTerm, OSC 777 in foot, urxvt and VTE
  terminals, the bell in Alacritty and Terminal.app), also through tmux with
  `allow-passthrough all`. `[ui] notify = false` in config.toml turns them off.
- Kinds of flows: `feature`, `fix` and `research`, each with its own phases, first prompt and
  branch type. `saaio start --kind fix`, `saaio new --kind` and a kind row in the new-flow dialog
  pick one; the master picks it from the request. A fix runs `/ship-fix` (`$ship-fix` in Codex),
  starting with a `diagnose` phase, on a `bugfix`-type branch where the repository's convention has
  one. A research flow answers a question in its pane from a worktree without a branch, is `done`
  once it has answered, and `saaio clear` (or `x` on the board) forgets it. `saaio status`,
  `--json` (`kind`, `merges`), the board and the sidebar (`fix claude`) show a flow's kind.
  `[kinds.<name>]` in config.toml changes a kind or adds one; `[worker] kind` sets the default.
- The UI warns when the running server is another build than the `saaio` you ran, or when another
  `saaio` (such as an old `cargo install` in `~/.cargo/bin`) comes first on PATH: a dialog names
  each binary with its build and `saaio --stop`, then the title row keeps a short line.
  `saaio update` lists the same: `shadowed` and every running server on another version
  (`servers[]`), each with what to run.

### Changed

- The built-in `claude` and `codex` agents no longer set a `prompt`: a worker's first prompt is its
  flow's kind's, written for its harness. An agent's own `prompt` still wins, now for every kind,
  so an agent you defined with `prompt = "$ship-feature {request}"` sends that for fixes too:
  leave it out to get each kind's. A top-level `[[phases]]` and `[worker] prompt` keep working as
  the feature kind's.
- Protocol 9: the server says which build it is and which binary it started from, so the UI can
  warn about a mismatch. The refusal from an earlier server now names its pid, this binary and
  `saaio --stop`. `saaio send` in a pane an earlier server opened says the pane has no
  key and to run `saaio --stop`, instead of `only the master sends`.

### Fixed

- A server that started while another saaio process moved server.log aside now writes to the
  new server.log, instead of to server.log.1 for as long as it runs.
- pulldown-cmark is updated past RUSTSEC-2026-0414. saaio never turned on the wikilinks the
  advisory is about, so it was not affected.
- A config.toml that still holds the example an earlier saaio wrote, untouched, now gets the
  current example, with kinds of flows. An edited one stays as it is.

## [0.1.2] - 2026-10-24

Updating from 0.1.1: run `saaio update`, then `saaio --stop` so the server starts again on the
new version. A `.saaio/teardown`, `.saaio/pause` or `.saaio/resume` script that runs git on the
main checkout (`git -C "$SAAIO_REPO" ...`) now acts on the worktree instead: run it as
`env -u GIT_DIR -u GIT_WORK_TREE git -C "$SAAIO_REPO" ...`.

### Added

- `saaio status --json` gives each flow `permission`: true while it waits on a permission prompt
  in its pane.

### Changed

- `saaio send` to a worker waiting on a permission prompt names the prompt and says the worker
  reads the message once the prompt is answered in its pane. Before, it said the worker would be
  woken with it now.
- `saaio report merge-request` keeps a merge request URL as `.../pull/<n>` or
  `.../-/merge_requests/<n>`, dropping a trailing `/`, `?query`, `#fragment` or a page such as
  `/files`, and names that form when it refuses a URL.

### Fixed

- `saaio bug-report` writes its file into `reports/` of saaio's state folder
  (`~/.local/state/saaio/reports`), never into the current folder, so it no longer lands in a
  repository.
- The peek reads a Codex worker's transcript only from Codex's sessions folder
  (`~/.codex/sessions`, or under `$CODEX_HOME`).
- saaio's state folder is closed to other users (`0700`) also when an earlier version created it.
- A repository no longer takes over the store of a removed repository with the same folder name:
  it gets a store of its own (`<name>-2`). A repository moved to another folder starts with a new
  store; [files.md](docs/files.md#the-store) says how to read its earlier flows.
- Git in `.saaio/teardown`, `.saaio/pause` and `.saaio/resume` always acts on the flow's own
  worktree: they run with `GIT_DIR` and `GIT_WORK_TREE` set. A script that wants git on the main
  checkout clears them ([repository.md](docs/repository.md#setup-and-teardown)).
- `saaio hook` skips an event over 16 MiB and notes it in server.log.
- A UI that stops reading, or a session that prints without pause, no longer slows the server
  for other UIs and commands.
- server.log stays bounded while the server runs: past 1 MiB it moves to server.log.1 whoever
  writes to it.
- The server copes with very large windows and malformed messages.

## [0.1.1] - 2026-10-22

Updating from 0.1.0, which has no `saaio update`: run the install line once
(`curl -fsSL https://github.com/JanSuthacheeva/saaio/releases/latest/download/install.sh | sh`),
run `saaio trust` once in each repository with `.saaio` scripts, and run `saaio --stop` so the
server starts again on the new version.

### Added

- The UI names a newer release in its title row (`0.1.1 is out: saaio update`), looking once a
  day. `[ui] update_check = false` turns it off.
- `saaio update` installs the latest release, or `--version <tag>`, over the binary you run.

### Changed

- When the store's path is too long for a socket, the socket and its log move from
  `/tmp/saaio-<uid>/` to `$XDG_RUNTIME_DIR` or `$TMPDIR` (`/tmp` when neither fits).
  `saaio --stop` still stops a server 0.1.0 started there.
- saaio runs a repository's `.saaio` scripts, and lets Codex workers trust its worktrees, only
  once you trusted the repository. `saaio start` refuses until then and names the scripts; the
  new-flow dialog asks you. `saaio trust` trusts the repository you are in (from your own
  terminal only), `saaio trust --revoke` takes it back, `saaio trust --list` shows every one.
- `saaio remove` says what the teardown did (`teardown: ran`, `none`, `failed: ...`).

### Fixed

- A `.saaio` script that never ends no longer blocks `saaio start`, `saaio remove` or
  `saaio clear`: setup is stopped after 10 minutes and teardown after 2, and the flow says so.
- `saaio hook`, `saaio wait` and `saaio send` act only for the session the server opened: each
  session gets its own key in `SAAIO_PROOF`. Setting `SAAIO_FLOW_ID` or `SAAIO_MASTER` no longer
  reports into another flow, takes the master's news or sends as the master.
- saaio uses the socket's folder only when it belongs to you and is closed to others, and the UI
  and the server talk only to processes of your own user.
- The server takes requests only after a connection's hello, closes one that says none within
  5 seconds, lets `saaio remove` and `saaio clear` do nothing but close a pane, and takes at most
  16 connections at once.
- A request that contains `{request}` or another placeholder is passed to the worker as written.
  Before, it was filled in again, and a request repeating one could grow the worker's command line
  past the system's limit, so the worker never opened.
- A request or flow name that starts with `-` no longer fails with a usage error when the UI starts
  or cleans up a flow.
- `saaio report merge-request` takes only a merge request of the flow's repository, by any of its
  remotes, and saaio passes a merge request to `gh` and `glab` after `--`.
- `saaio bug-report` also writes the home folder as `~` in `file://` URLs, as the real path a linked
  home leads to, and in Claude Code's project names (`-Users-you-...`).
- The server keeps running when the system is out of open files or threads, instead of spinning
  or stopping.
- A flow that ended, or went on to a subagent, no longer shows the question it asked earlier as
  its blocker in `saaio status`, its `--json` and the master's news.
- A `.saaio` script stopped for running too long now takes what it started with it (a
  `docker compose up` it began, a dev server): it runs in a process group of its own, and the
  whole group is stopped.
- `saaio start` refuses a repository whose `.saaio` or `.saaio/worktrees` folder is a symbolic
  link, so a worktree is never created outside the repository.

## [0.1.0] - 2026-10-21

The first public release. Planned next: [ROADMAP.md](ROADMAP.md).

An early version: expect rough edges, especially with Codex, which is experimental and not yet
well tested.

### Added

- The terminal UI (`saaio`): the master, every worker and every plain session in one terminal,
  with the sidebar, the peek, the board and the new-flow dialog.
- saaio server: sessions outlive the UI and resume after a crash or a reboot.
- Claude Code workers, and Codex workers as experimental, followed through their own hooks. Any
  other command as a worker, shown as running or not.
- Configurable workflow: 1 to 4 phases, the skills that start them, every agent's first prompt.
- The master: starts and answers workers, woken by their news, types a line such as `/compact`
  into a worker's pane (`saaio send --type`).
- Guided and auto flows. Plain sessions.
- Merge requests on GitHub and GitLab found on a flow's branch, whoever opened or merged them.
- One store, server and master per git repository, `SAAIO_HOME` to choose another.
- Per-worktree setup and teardown scripts, `SAAIO_SLOT` for ports, branch conventions per
  repository.
- Paused services: a flow that rests for `[services] pause_after_minutes` (5 by default) has its
  services stopped by the repository's `.saaio/pause`, and started again by `.saaio/resume` before
  its worker's next tool call.
- Copying text: select with the mouse to copy, through OSC 52 and `pbcopy`, `wl-copy` or `xclip`.
  The wheel scrolls a pane's history. What a session in view copies itself reaches the clipboard
  too.
- Themes: the terminal's own colors, saaio's dark and light themes, live reload, themes written
  by other tools.
- The command line for agents (TOON) and `saaio status --json` for programs.
- `saaio bug-report`: a file to attach to a bug report.
- Shell completions for bash, zsh, fish, elvish and PowerShell: `saaio completions <shell>`, and
  in `complete/` in every release tarball.
- Commented example `config.toml` and `theme.toml`, written on the first run.
- Prebuilt binaries for macOS (Apple silicon, Intel) and Linux (x86_64, aarch64, static) on every
  release, with checksums, and `install.sh`, which checks the binary for the machine against them
  and installs it to `~/.local/bin`.
- The store and everything saaio writes in it readable only by you.

[Unreleased]: https://github.com/JanSuthacheeva/saaio/compare/v0.4.0...HEAD
[0.4.0]: https://github.com/JanSuthacheeva/saaio/compare/v0.3.1...v0.4.0
[0.3.1]: https://github.com/JanSuthacheeva/saaio/compare/v0.3.0...v0.3.1
[0.3.0]: https://github.com/JanSuthacheeva/saaio/compare/v0.2.1...v0.3.0
[0.2.1]: https://github.com/JanSuthacheeva/saaio/compare/v0.2.0...v0.2.1
[0.2.0]: https://github.com/JanSuthacheeva/saaio/compare/v0.1.2...v0.2.0
[0.1.2]: https://github.com/JanSuthacheeva/saaio/compare/v0.1.1...v0.1.2
[0.1.1]: https://github.com/JanSuthacheeva/saaio/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/JanSuthacheeva/saaio/releases/tag/v0.1.0

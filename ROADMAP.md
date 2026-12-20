# Roadmap

Planned after 0.4.0. Subject to change. Shipped: [CHANGELOG.md](CHANGELOG.md).

## Implementing

Nothing in progress.

## Planned soon

| Item | Today | Planned |
| --- | --- | --- |
| More agents | Claude Code, Codex and Antigravity CLI are followed through their hooks | other harnesses followed the same way |
| A subagent's permission dialog behind a question (Antigravity CLI) | when an agy worker ended its turn with a question and its subagent then asks permission, the flow shows only the question, and your answer waits until the dialog is answered in the pane | the dialog shows first, and the question returns once it is answered |
| Antigravity CLI instructions after a resume | a resumed agy session keeps the instructions of its first launch: a stacked worker whose base merged is not told its new base, and the master does not read a changed `master.md` | a resumed agy session gets its current instructions, as Claude Code and Codex do |
| Every subagent in the sidebar | a Claude Code worker whose turn ended beside its background subagents shows `delegated` with their names; while its turn runs it looks working, and a Codex worker's subagents do not show. | the sidebar counts every running subagent, the board lists their tasks |
| Working across repositories | each repository has its own UI. In one store shared through `SAAIO_HOME`, the new-flow dialog starts flows in the repository of the session in view. | pick the repository in the dialog, sidebar and board show each flow's repository, `saaio start --repo <path>` |
| Codex changes going back to implement | a Codex worker asked for another change after the review stays at review: saaio does not see the files it changes, only a skill read moves it | Codex's file changes take its flow back to implement, as Claude Code's do |
| Codex phases from the skill it starts | a Codex worker that reads a later skill's `SKILL.md` early seems to start that phase early | the phase follows the skill actually started |
| `saaio example config`, `saaio example theme` | the examples exist only as written on the first run | print every setting with its default |
| Docs in the Laravel style | the docs are terse reference pages | every page opens with an introduction and a table of contents, builds from the common case to the advanced one, explains why before how with an example after each concept, and uses note and warning callouts |
| Shared memory for the master | each agent keeps its own memory (Claude Code per project, Codex none), so switching the master's agent loses what it knew | one memory per project in its store (`MEMORY.md` index, one file per note) that every master reads at the start and writes to, whatever its agent. Claude Code's memory folder is linked to it. Workers can read it too. |
| The master answers permission prompts | a worker waiting on a permission prompt reads a message only once the prompt is answered in its pane; `saaio send` names the prompt and says so. A Claude Code prompt denied in the pane still shows as open until the worker's next turn. | the master answers the prompt itself, approving or denying the tool call for the user |
| A master message after an Esc in a woken turn | when you press Esc in a Claude Code worker's turn that a master message started, a later master message waits for the worker's next turn to end before it wakes it; Claude Code ignores a wake from its Interrupt hook | the master's message wakes the worker right after the Esc |
| Answers typed in a worker's pane | the master learns only that a flow stopped. When you answer in the worker's pane first, the master can still relay the question it already has. | what you type in a worker's pane shows in its timeline, and news for a flow that left `waiting` before the master woke says it was answered |
| Panes run the server's saaio | an agent's `saaio send` runs whichever `saaio` comes first on PATH, which can be another build than the server's; the UI and `saaio update` warn about it | each pane's PATH starts with the folder of the binary the server runs, so its `saaio` always matches the server |
| Panes name saaio as their terminal | a pane inherits `TERM_PROGRAM`, `TERM_PROGRAM_VERSION` and `TMUX` from wherever the server started, so in a server started inside tmux a pane's program believes it runs in tmux | each pane's `TERM_PROGRAM` is `saaio`, and the outer terminal's variables are left out |
| Package managers | prebuilt binaries come from the install script or the GitHub release, else `cargo install` builds from source | a Homebrew tap and `cargo binstall saaio` |
| An issue when a weekly workflow fails | when the weekly `stable` or `fuzz` workflow fails, nothing in the repository says so, and a break on the latest stable Rust can go unnoticed for weeks | a failed run opens an issue that names the workflow and links the run |
| Windows | saaio runs on macOS and Linux | Windows support: the UI and `saaio server` talk over something other than a Unix socket, panes run in ConPTY, `saaio start` claims slots without `flock`, and the `.saaio/setup` and `.saaio/teardown` hooks run without a Unix shell |

## Planned future

| Item | Today | Planned |
| --- | --- | --- |
| Flow names in shell completions | `saaio completions` completes commands, options and their values | `saaio send`, `saaio status` and `saaio remove` complete the names of the flows in the store, once clap_complete's completion through the binary is stable |
| The master asks a worker | no command for it | `saaio ask` puts the master's question to a worker and returns the answer, without waiting on the user |
| Task counts and an end event for Codex and agy | a Codex or agy flow shows no task counts and is ended from the UI or with `saaio remove` | both, as for Claude Code |
| Parts in a flow | a flow has one merge request and walks its phases once, so a ticket split into stacked merge requests shows every step done after the first | a plan declares its parts. Implement, review and merge request repeat for each, `saaio report merge-request` adds to a list of merge requests, and status shows `part 2 of 3`. |
| Screen reading as a fallback to hooks | saaio learns a worker's state only from its harness's hooks, so what they do not report goes unseen: a dialog or permission prompt open right now, or that a worker is held at a login screen (it shows only as waiting, 30 seconds after launch; Codex 0.172 and Claude Code report their other dialogs at once) | the pane's screen, which saaio already emulates, fills those gaps and nothing more. Hooks stay the source of truth, since a screen pattern breaks silently when a harness changes its look. |
| A machine-wide limit on heavy commands | heavy commands take turns within one project ([repository.md](docs/repository.md#heavy-commands)); two projects can each run one at once | `[exclusive] scope = "machine"` and a `limit` in your config.toml, so at most that many heavy runs share the machine across every project |

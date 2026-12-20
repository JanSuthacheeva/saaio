# Agent permissions

- [Introduction](#introduction)
- [Claude Code](#claude-code)
    - [Permission modes](#permission-modes)
- [Codex](#codex)
    - [Automatic approval review](#automatic-approval-review)
    - [Command rules](#command-rules)
    - [Phase tracking](#phase-tracking)
- [Antigravity CLI](#antigravity-cli)
    - [The plugin](#the-plugin)

## Introduction

A worker runs while you are somewhere else, so every permission prompt it stops at is time it
spends waiting for you. How much a worker may do on its own is a choice that belongs to each
harness, not to saaio, and this page recommends settings for workers in Claude Code, Codex and
Antigravity CLI (`agy`). It was verified with Codex CLI 0.163.0 and Claude Code 2.1.302 on
2026-10-18, and with agy 1.5.32 on 2026-12-17.

saaio adds only what it needs to follow a worker, on each launch and resume. Everything else you
configure in the harness itself:

| Harness | saaio supplies on each launch and resume | Configure separately |
| --- | --- | --- |
| Codex | Eight reporting hooks and trust for those exact hooks through `-c`, plus trust for the worker's worktree once you [trusted](repository.md#trust) the repository, and no update check at startup. The worker also receives instructions for talking to the master and reading workflow skills only when it begins them. | Approval handling, command rules, sandbox network access, and reasoning effort. |
| Claude Code | Reporting and wait hooks in a `--settings` JSON argument, plus worker instructions through `--append-system-prompt`. A worker and the master run with `CLAUDE_CODE_STOP_HOOK_BLOCK_CAP=100`, and a resumed one gets `--system-prompt-snapshot off` (see below). | Permission mode and allow rules. |
| Antigravity CLI | A plugin with its reporting hooks, written once to `~/.gemini/config/plugins/saaio` ([below](#the-plugin)), plus trust for the worker's worktree through `--settings` once you [trusted](repository.md#trust) the repository. The worker's instructions come from the plugin's session-start hook. | Permission mode and rules. |

saaio does not edit `~/.codex` or `~/.claude`. The Codex trust passed by saaio covers its own hooks
and, in a trusted repository, the worker's worktree. Other hooks still follow Codex's normal trust
review. What the hooks report is described in [Flows](flows.md#how-a-worker-reports).

## Claude Code

saaio wakes a worker or the master for news through a background hook. Since Claude Code 2.1.333
such a hook wakes a session at most 8 times in a row unless the session calls a tool in between, so
a master that only says "noted" to each stopped flow would stop hearing of them. saaio raises that
limit to 100 through `CLAUDE_CODE_STOP_HOOK_BLOCK_CAP`. Past it, Claude Code keeps the news for your
next message.

Claude Code also keeps the system prompt a conversation started with when it resumes, so a resumed
worker would still target its first base branch and a resumed master would miss your edits to
`master.md`. A resumed worker or master therefore gets `--system-prompt-snapshot off`, which makes it
read the instructions saaio passes at this launch. Claude Code before 2.1.257 does not know the flag
and would refuse to start with it, so saaio reads the version of `claude` first and leaves the flag
out for an older one, or for an agent program with another name.

For fewer routine prompts, use the `auto` permission mode where it is available. Otherwise, use
`acceptEdits` with narrow allow rules for the commands your workers run again and again. Set the
starting mode and rules in `~/.claude/settings.json`:

```json
{
  "permissions": {
    "defaultMode": "acceptEdits",
    "allow": [
      "Bash(cargo test)",
      "Bash(cargo fmt)"
    ]
  }
}
```

Claude Code's rules use `Tool(specifier)` syntax, such as `Bash(cargo test)`, and `/permissions`
shows the active ones. It also accepts `--permission-mode` for a session.

> [!NOTE]
> saaio's `--settings` argument adds hooks and a status line. It does not choose a permission mode
> or add allow rules.

### Status line

Claude Code and agy tell their custom status line how full a session's context is (for agy, aligned
with its active auto-compaction ceiling), so workers, plain sessions, and the master run
`saaio statusline` (Claude Code) or `saaio statusline agy` (agy) via per-session `--settings`,
without changing your saved settings. It keeps the context use for the
[sidebar](ui.md#context-use), then runs your own status line with the same input and prints what
it prints, so the pane looks as it does without saaio.

- **Claude Code**: yours is the `statusLine` command of the project folder's
  `.claude/settings.local.json`, else its `.claude/settings.json`, else `~/.claude/settings.json`.
  Only the folder the session started in counts, never a folder the agent moved into.
- **agy**: yours is the `statusLine` command of `~/.gemini/antigravity-cli/settings.json` (skipped
  when `"enabled": false`). Account fields in agy's payload, such as `email`, are never recorded or
  logged.

A `statusLine` that is `saaio statusline` itself is skipped, and one that calls it in a script gets
nothing from it (`SAAIO_STATUSLINE=1`). A status line that fails or takes more than 5 seconds shows
nothing, and `server.log` says why. For agy, the 256,000-token transcript count remains the fallback
when no status-line percentage has been recorded yet.

### Permission modes

| Mode | Behavior for workers |
| --- | --- |
| `manual` | Prompts for commands and edits that have no allow rule. |
| `acceptEdits` | Accepts edits and common file operations in working directories. Other commands can still prompt. |
| `auto` | A background classifier reviews actions that would normally prompt. Availability depends on the account and environment. |
| `dontAsk` | Denies actions that would prompt unless an allow rule covers them. |
| `plan` | Limits work to planning and read-only exploration. |
| `bypassPermissions` | Skips permission prompts and grants broad access. Use only in an isolated environment. |

## Codex

These Codex settings are recommended for workers:

| Setting | Location | Effect |
| --- | --- | --- |
| `--approve-for-me` | Both `command` and `resume` under `[agents.codex]` | Routes approval requests to Codex's automatic review in the workspace-write sandbox. The reviewer can still reject a request. |
| `prefix_rule` | `~/.codex/rules/default.rules` | Allows selected commands without an approval prompt. Match the executable and arguments, not a shell command containing them. |
| `[sandbox_workspace_write] network_access = true` | `~/.codex/config.toml` | Allows outbound network access from the workspace-write sandbox for commands such as `gh`, `git push`, and `npx`. Other approval checks still apply. |
| `model_reasoning_effort = "medium"` | `~/.codex/config.toml` | Uses less reasoning effort for routine work than higher settings. Available levels depend on the model. |

Network access and reasoning effort go in your Codex user settings:

```toml
model_reasoning_effort = "medium"

[sandbox_workspace_write]
network_access = true
```

### Automatic approval review

To have Codex's automatic review answer a worker's approval requests, define both launch commands
in `~/.config/saaio/config.toml` (or your [configured location](configuration.md#file-location)):

```toml
[agents.codex]
command = ["codex", "--approve-for-me", "{prompt}"]
resume = ["codex", "--approve-for-me", "resume", "{session}"]
adapter = "codex"
```

An agent with a built-in name replaces that definition, so keep its adapter. Leave out `prompt`:
an agent's own prompt would replace every kind's
([configuration.md](configuration.md#the-first-prompt)).

### Command rules

A command rule lets one command run without an approval prompt. Add it to
`~/.codex/rules/default.rules`:

```text
prefix_rule(pattern=["cargo", "test"], decision="allow")
```

To check a single command against your rules:

```sh
codex execpolicy check --rules ~/.codex/rules/default.rules cargo test
```

> [!WARNING]
> A rule matches the executable and its arguments, not a shell line that contains them. The rule
> above does not match `/bin/zsh -lc 'cargo test && echo done'`, so a rule for `cargo test` does
> not approve arbitrary shell chains. Give frequently used commands their own narrow rules.

### Phase tracking

Codex phase tracking is experimental. Codex has no Skill tool hook, so saaio treats a shell read
of one configured phase skill's `SKILL.md` as a phase start. This depends on the worker following
the instruction saaio supplies through `developer_instructions`: read each workflow skill only
when beginning it, never ahead. A command reading skills from several phases starts none.

## Antigravity CLI

agy starts in its `auto` mode, which approves edits and commands it judges safe. To give workers
another mode, put `--mode` into both launch commands, or pick one in agy's own settings:

```toml
[agents.agy]
command = ["agy", "--mode", "accept-edits", "-i={prompt}"]
resume = ["agy", "--mode", "accept-edits", "--conversation", "{session}"]
adapter = "agy"
```

Keep the prompt and its flag one argument, `-i={prompt}`. The master and plain sessions start
without a prompt, and a separate `-i` would be left without its value.

> [!NOTE]
> saaio passes the worktree's trust as `--settings`, and agy uses only the last one it is given. Leave
> the flag out of your own command, or agy asks whether to trust the folder.

### The plugin

agy takes hooks from files only, not from its command line. So the first time saaio opens an agy
session, it writes a plugin of two small files, `plugin.json` and `hooks.json`, to
`~/.gemini/config/plugins/saaio`. agy loads it in every session, but its hooks do nothing unless
saaio opened the session: elsewhere each one prints `{}` and exits.

- An update of saaio brings the plugin up to date. A file you edited stays as you left it.
- `agy plugin disable saaio` turns it off. saaio then no longer sees what agy sessions do, and
  their workers get no instructions.
- If you delete it, the next agy session saaio opens writes it again.

Sources: [Codex configuration reference](https://developers.openai.com/codex/config-reference),
[Claude Code permissions](https://code.claude.com/docs/en/permissions), and
[Claude Code settings](https://code.claude.com/docs/en/settings).

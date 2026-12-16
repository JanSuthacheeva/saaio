# Plan: agy-hooks - the Antigravity CLI adapter and `saaio hook agy`

Part 1 of 3 of agy as saaio's third harness. Nothing launches agy yet (flow agy-launch), and
OSC 7501 and the peek are flow agy-status.

- Implementation page: https://claude.ai/artifact/97bVYZp3ok8ghj45MHULtc
- Approaches page: https://claude.ai/artifact/42yi5GBKMBkKH6jBWYLsb1
- The three-flow plan: https://claude.ai/artifact/W8pbpPmiuECGezdPh8F5pa
- Recorded payloads: `.saaio/research/agy-2026-12-13/` in the main checkout (README.md maps them)
  and, from 2026-12-16, `/private/tmp/claude-501/s/053464213520/scratchpad/agy/` (`log.a` write
  tools and a subagent, `log.b` two prompts with transcripts at PreInvocation, `log` a background
  command, `logh` the 1970 s hold; each `*.transcripts/` folder is the transcript at that hook).
  The scratchpad can vanish: the first task copies what it needs.

## Decision

- `Adapter::translate` and `Adapter::turn` take a line reader (`&LineReader`); each harness reads
  from its transcript what its payloads lack. `Adapter::approver` is called only by `translate`.
- A new pure `src/adapter/agy.rs`; every `Adapter` method gets an `Agy` arm.
- The adapter says how its harness takes a hook's reply (`Reply` -> `Output`). agy gets one JSON
  line on stdout with exit 0 from every path, `{}` on any error. `main.rs` and `Document` do not
  change: `Output::Json` becomes `Document::Json`.
- A Stop with `fullyIdle: false` is delegated when the transcript shows a subagent still out,
  else a normal turn end.
- A turn that begins (`PreInvocation`, `invocationNum` 0) is typed only when the transcript's last
  `USER_INPUT` or `PLANNER_RESPONSE` line is a `USER_INPUT`; a wake-up gives only Working.
- The `ERROR` Stop fixture is a real Stop edited by hand, marked as such.
- When master.md is missing, the master's instructions are the built-in text.

## Verified with agy 1.5.30 (2026-12-16)

- The transcript (`transcriptPath`, `transcript_full.jsonl`) holds the turn's final
  `PLANNER_RESPONSE` when Stop runs, and at a typed prompt's `PreInvocation` its last line is the
  `USER_INPUT`.
- Hooks see the write tools as `write_file` (`Path`, `Content`, `Overwrite`) and `edit_file`
  (`Path`, then `Target`/`Replacement` or `Edits[]`). `invoke_subagent` takes `Prompt`, `Role`,
  `TypeName`.
- A subagent runs every hook itself, SessionStart included: own `conversationId`, the root's
  `rootConversationId`, empty `lastUserInput`. Its report reaches the root as a transcript
  `SYSTEM_MESSAGE`: `[Message] timestamp=... sender=<subagent conversationId> priority=...`.
  (A system notice has `sender=system`.)
- While a subagent or a background command (`run_command` gone async) runs, the root's Stop has
  `fullyIdle: false`. When it finishes, the root gets `PreInvocation` with `invocationNum` 0 and
  the old `lastUserInput`, then a second Stop. A background command's `PostToolUse` arrives when
  it ends, after the first Stop.
- A hook that exits 1, prints non-JSON or prints nothing is ignored (PostToolUse and PreToolUse);
  the tool runs.
- A `PreToolUse` hook with `timeout: 1980` held 1970 s; the command then ran.

## Units

### `src/adapter/agy.rs` (new, pure; tests in `src/adapter/agy/tests.rs`)

```rust
pub fn translate(payload: &Value, workflow: &Workflow, last_line: &LineReader) -> Vec<EventKind>;
pub fn turn(payload: &Value, last_line: &LineReader) -> Option<Turn>;
pub fn before_tool(payload: &Value) -> bool;          // PreToolUse, a subagent's included
pub fn command(payload: &Value) -> Option<&str>;      // run_command's toolCall.args.CommandLine
pub fn asks(payload: &Value) -> bool;                 // PreToolUse ask_question
pub fn takes_instructions(payload: &Value) -> bool;   // the root conversation's SessionStart
pub fn reply(reply: &Reply) -> String;                // the JSON line agy reads

const SHELL: &str = "run_command";
const ASK: &str = "ask_question";
const SUBAGENT: &str = "invoke_subagent";
const READ: &str = "read_file";
const WRITES: [&str; 2] = ["write_file", "edit_file"];

fn event(payload: &Value) -> &str;                    // hookEventName
fn of_subagent(payload: &Value) -> bool;              // conversationId != rootConversationId
fn session(payload: &Value) -> Option<EventKind>;     // conversationId (a UUID), transcriptPath
fn prompted(payload: &Value, last_line: &LineReader) -> bool;
fn read_skill_phase(args: &Value, workflow: &Workflow) -> Option<Phase>;
fn question(args: &Value) -> Option<EventKind>;
fn subagent(args: &Value) -> String;                  // Role, else TypeName, else "a subagent"
fn stop(payload: &Value, last_line: &LineReader) -> Vec<EventKind>;
fn answer(payload: &Value, last_line: &LineReader) -> Option<String>;
fn delegated_stop(payload: &Value, answer: &str, last_line: &LineReader) -> Option<String>;
fn failure(payload: &Value) -> Option<String>;        // "turn failed: <error>" for ERROR
```

Added while building, all private: `begins_turn` (PreInvocation with `invocationNum` 0),
`delegated` (what `turn` and `stop` share: a Stop that did not fail and is delegated),
`last_step`, `step_of`, `prompt_or_response`, `subagent_call_or_message`, `subagent_call`,
`message_sender` (the transcript reads).

### `src/adapter.rs` (modified)

```rust
pub mod agy;

/// Reads the last line of a file that matches; None when there is none or it cannot be read.
pub type LineReader<'a> = dyn Fn(&Path, &LineMatch) -> Option<String> + 'a;

/// What saaio hook hands back to the harness that ran it.
pub enum Reply { Nothing, News(String), Instructions(String) }

/// How a reply reaches its harness.
pub enum Output {
    Silent,          // nothing printed, exit 0
    Wake(String),    // the news on stderr, exit 2: Claude Code and Codex
    Json(String),    // one JSON line on stdout, exit 0: agy
}

pub enum Adapter { ClaudeCode, Codex, Agy }   // named "agy"

impl Adapter {
    pub fn translate(self, payload: &Value, workflow: &Workflow, last_line: &LineReader) -> Vec<EventKind>;
    pub fn turn(self, payload: &Value, last_line: &LineReader) -> Option<Turn>;
    pub fn output(self, reply: &Reply) -> Output;
    pub fn takes_instructions(self, payload: &Value) -> bool;
    pub fn worker_instructions(self, base: Option<&str>) -> String;
}

pub(crate) fn typed_skill(prompt: &str) -> Option<&str>;   // moved from claude_code.rs
```

- `CODEX_PHASE_PROMPT` becomes `PHASE_PROMPT`, text unchanged; `wiring` builds Codex's
  instructions through `worker_instructions`. `worker_instructions`: `worker_prompt(base)`, plus
  `PHASE_PROMPT` for Codex and agy.
- `output`: Claude Code and Codex give `Wake(news)` for `Reply::News`, else `Silent`; agy always
  `Json(agy::reply(reply))`.
- `takes_instructions`: false for Claude Code and Codex.
- `before_tool`, `command`, `asks`: an `Agy` arm calling `agy::`.
- `Agy` arms of the launch methods, filled in by flow agy-launch: `wiring`, `plain_wiring`,
  `resume_wiring`, `instruct`, `waiter_env` return no arguments; `wire_master` returns its argv
  unchanged. `skill_call` is `/skill`, `wakes_itself` false, `conversation` true,
  `hooks_failed_turn` true, `turn_error` None, `approver` `Approver::User`.
- `codex::translate(payload, workflow, approver)`, `codex::turn(payload)`,
  `claude_code::translate`, `claude_code::turn` keep their signatures.

### `src/cli/commands/hook.rs` (modified)

```rust
pub fn run(args: &Args, ctx: &Context) -> Document;
fn handle(args: &Args, ctx: &Context) -> Reply;        // run's body until now; early returns are Reply::Nothing
fn hook(store: &Store, config: &Config, adapter: Adapter, hooked: &Hooked, payload: &Value,
        log: &Log, env: &Env, now: u64) -> Reply;
fn instructions(store: &Store, adapter: Adapter, hooked: &Hooked, env: &Env, now: u64) -> Option<String>;
fn transcript_line(file: &Path, matches: &LineMatch, log: &Log) -> Option<String>;   // was rollout_line
fn document(output: Output) -> Document;               // Silent, Wake, Json
```

- `Args`' help: "The harness: claude-code, codex or agy".
- `instructions`: a flow's `adapter.worker_instructions(view.workspace.base)`; the master's
  master.md beside config.toml, `server::master::INSTRUCTIONS.text` when it is missing; None for a
  plain session (`FlowView::is_plain`) and for nobody.
- The doc comment of `run` says that agy alone gets stdout, and why.

### `src/fuzzing.rs`, `src/strategies.rs`, `.fuzz/`

```rust
/// Any text as an agy hook payload, with a transcript that answers every read with nothing and
/// with any line: what Adapter::Agy makes of it survives the log, and its reply is JSON.
pub fn agy_hook(text: &str);
```

- The shared `hook` oracle takes a reader instead of an `Approver`; `codex_hook` keeps both of its
  runs, through a reader that names the reviewer or nothing.
- `strategies.rs`: the recorded agy payloads with fields replaced by any JSON.
- `.fuzz/fuzz_targets/hook_agy.rs` and its `[[bin]]` in `.fuzz/Cargo.toml`; the fuzz workflow's
  target list if it names targets.

## Data

Payload keys read: `hookEventName`, `conversationId`, `rootConversationId`, `transcriptPath`,
`lastUserInput`, `invocationNum`, `toolCall.name`, `toolCall.args` (`CommandLine`, `Path`,
`questions[]` with `question`, `options[]` of strings, `is_multi_select`; `Role`, `TypeName`),
`result`, `fullyIdle`, `terminationReason`, `error`.

Every root payload gives the session event first. Then:

| Payload | Events | turn |
|---|---|---|
| PreInvocation, invocationNum 0, typed | Working, Prompted, Phase of a `/skill` at the start of lastUserInput | Began |
| PreInvocation, invocationNum 0, a wake-up | Working | Began |
| PreToolUse read_file, args.Path is a phase skill's SKILL.md | Phase | None |
| PreToolUse ask_question | Waiting (first question; all questions, options as labels) | None |
| PreToolUse invoke_subagent | Delegated (Role) | None |
| PostToolUse invoke_subagent | nothing | None |
| PostToolUse run_command | Working, MergeRequest from CommandLine and result | None |
| PostToolUse write_file, edit_file | Working, Edited (args.Path) | None |
| PostToolUse, another tool | Working | None |
| Stop | Answer, then `turn_end(answer)` | Ended |
| Stop, fullyIdle false, a subagent out, the answer asks nothing | Answer, Delegated | None |
| Stop, terminationReason ERROR | Answer if any, Blocked "turn failed: <error>" | Ended |
| SessionStart, PostInvocation, PreInvocation above 0 | nothing | None |
| anything of a subagent | nothing, not even the session | None |

Transcript reads (the last line of `transcriptPath` that matches):

- `prompted`, `answer`: a line whose `type` is `USER_INPUT` or `PLANNER_RESPONSE`. Typed when it
  is a `USER_INPUT`; the answer is its `content` when it is a `PLANNER_RESPONSE`.
- `delegated_stop`: a `PLANNER_RESPONSE` whose `tool_calls` name `invoke_subagent`, or a
  `SYSTEM_MESSAGE` with `[Message]` whose `sender=` is not `system`. Delegated when it is the call.

Replies (stdout, one line, exit 0):

```json
{}
{"decision":"continue","reason":"<news>"}
{"injectSteps":[{"systemMessage":{"systemMessage":"<instructions>"}}]}
```

## Call chains

Stop with news for a worker:

1. `main -> hook::run(args, ctx): Document`
2. `run -> handle(args, ctx): Reply`
3. `handle -> hook(..): Reply`
4. `hook -> Adapter::translate(payload, workflow, &reader): Vec<EventKind>`, the reader being
   `|file, matches| transcript_line(file, matches, log)`
5. `Adapter::translate -> agy::translate -> agy::stop -> agy::answer -> reader(transcriptPath, ..)`
6. `agy::stop -> answer::turn_end(answer): EventKind`
7. `hook -> report(store, id, kinds, log, now): bool`
8. `hook -> Adapter::turn(payload, &reader): Some(Turn::Ended)`
9. `hook -> hand_over(store, waiter, log, now): Some(news)` -> `Reply::News(news)`; with no news
   `mark_busy(.., Busy::Idle)` and `Reply::Nothing`
10. `run -> Adapter::output(&reply): Output::Json` (through `agy::reply`)
11. `run -> document(output): Document::Json`; main prints it, exit 0

SessionStart of a worker:

1. `hook -> Adapter::translate(..): [Session]`, `report` appends it (the master's through
   `record_master_session`)
2. `hook -> Adapter::turn(..): None`
3. `hook -> Adapter::takes_instructions(payload): true`
4. `hook -> instructions(store, adapter, hooked, env, now): Some(text)`
5. `Reply::Instructions(text)`, then steps 10 and 11

PreInvocation: `agy::translate` gives Working for invocationNum 0, then
`agy::prompted(payload, reader)` decides Prompted and the phase of `typed_skill(lastUserInput)`;
`Adapter::turn` gives `Some(Turn::Began)`, `mark_busy(.., Busy::Turn)`; reply `{}`.

PreToolUse run_command: `translate` gives only the session; `Adapter::before_tool` is true, so
`wait_for_services` and, for a listed command, `Adapter::command` and `wait_for_turn` run
unchanged; reply `{}` after the waits.

Error paths: every failure before or inside `hook` (no store, a bad flow id, no proof, a payload
that is not JSON, no such flow, a failed append) is logged to server.log and ends in
`Reply::Nothing`: `{}` for agy, nothing for the others. An unknown adapter name prints nothing. A
transcript that cannot be read is logged and counts as no line: no Answer and "turn ended" at
Stop, a turn's start typed, a busy Stop not delegated.

## Test seams

- `agy.rs`: unit tests on the fixtures, one per table row; the reader is a closure over a fixture
  transcript read with `tail::last_line`.
- `agy::reply`: each reply parses as JSON with agy's keys; news with quotes and line breaks
  survives.
- `adapter.rs`: the name, the shared methods' `Agy` arms, `output` per harness,
  `worker_instructions`.
- Properties: `agy_hook` on generated payloads.
- `tests/cli/agy_hooks.rs` (a subject of its own; `hooks.rs` is past 900 lines): the real binary
  with a scratch store.
- Claude Code's and Codex's tests stay green unchanged.

## Assumptions

1. Fixtures: the home folder becomes `/Users/jan`, scratch workspaces `/work/shop`, ids fixed
   UUIDs. `src/adapter/fixtures/agy/README.md` maps the fixtures and names the ones edited by hand
   (the ERROR Stop, the merge request PostToolUse).
2. agy workers get the same phase note as Codex, word for word.
3. A transcript that cannot be read counts a turn's start as typed.
4. With two subagents out, the first one's message ends "delegated" at the next busy Stop.
5. `hooks_failed_turn` is true for agy; flow agy-status checks it against a real failed turn.
6. A late PostToolUse of a background command gives Working just before agy's wake-up does.
7. `adapter = "agy"` becomes valid in config.toml, undocumented until agy-launch.
8. CLAUDE.md's architecture notes gain agy.rs and this plan; no user docs, no CHANGELOG line.

## Tasks

The `Reply` and `hook.rs` tasks were built and committed together: the reply types have no caller
before `hook.rs` uses them, and unused code fails the lint.

- [x] Add the fixtures under `src/adapter/fixtures/agy/` (payloads for every table row, a
      subagent's payloads, the transcripts for answer, typed prompt, subagent out, subagent back
      and background command) with paths and ids replaced, and `README.md` mapping them and naming
      the hand-edited ones
- [x] Add `LineReader` and change `Adapter::translate` and `Adapter::turn` to take it, with
      `approver` called inside `translate`; adapt `hook.rs` (`transcript_line`), `fuzzing.rs` and
      the tests, all existing tests green
- [x] Add `Adapter::Agy` named `agy` with the launch methods' arms, `worker_instructions`,
      `PHASE_PROMPT` and `typed_skill` in `adapter.rs`, and `agy.rs` with `event`, `of_subagent`,
      `session`, `before_tool`, `command`, `asks`, with unit tests on the fixtures
- [x] Add `agy::translate` for PreInvocation, PreToolUse and PostToolUse (`prompted`,
      `read_skill_phase`, `question`, `subagent`), with a test per table row
- [x] Add `agy::stop`, `answer`, `delegated_stop`, `failure` and `agy::turn`, with tests for a
      plain Stop, a continued Stop, a busy Stop with a subagent out, with a subagent back, with a
      background command, an ERROR Stop and an unreadable transcript
- [x] Add `Reply`, `Output`, `Adapter::output`, `Adapter::takes_instructions`, `agy::takes_instructions`
      and `agy::reply`,
      with tests that each reply is JSON with agy's keys and that Claude Code and Codex wake as
      before
- [x] Restructure `hook.rs` into `run`, `handle`, `hook` returning `Reply`, `instructions` and
      `document`, with tests in `tests/cli/hooks.rs`: a turn of a flow through `saaio hook agy`,
      a Stop with a queued message, SessionStart for a worker with a base, for the master and for
      a plain session, garbage on stdin and a wrong proof printing `{}`
- [x] Add `fuzzing::agy_hook`, the agy payload strategies, `mod properties` in `agy/tests.rs` and
      the `.fuzz` target `hook_agy`
- [x] Update CLAUDE.md (the plan list, adapter/, fuzzing.rs, strategies.rs, hook) and the comment
      lines that name "both harnesses"
- [x] End-to-end check with real agy: a scratch folder with `.agents/hooks.json` running the built
      `saaio hook agy`, a scratch `SAAIO_HOME` with a flow started for that folder, one short
      prompt with a tool call and a queued master message; `saaio status --json` shows the
      session, working, the answer and idle, and agy continues with the news; keep quota use small

## Review

Reviewed in isolation on 2026-12-16 against this plan and CLAUDE.md, every changed line read.
No finding in data, security, boundaries or behaviour against the plan.

### Fixed

- The plan's "reply `{}` after the waits" had no end-to-end test: only unit tests read agy's
  `CommandLine`. Added `an_agy_heavy_call_waits_too_and_answers_its_empty_object_after_it` in
  `tests/cli/turn.rs`; it passed at once, so it closes a gap, not a bug (2740687).

### Open

- A subagent that never reports (killed, failed) leaves the transcript's last subagent step the
  call, so every later busy Stop (a background command) reads as delegated: the busy mark stays
  and no news is handed over until a Stop with `fullyIdle` true. What agy writes for a failed
  subagent is not recorded. Recommendation: record one in flow agy-status and decide there; no
  change now.
- `hooks_failed_turn` is true on the strength of a hand-edited fixture (assumption 5).
  Recommendation: keep, and check it against a real failed turn in agy-status as planned.
- `adapter = "agy"` is valid in config.toml from this branch on, and such a worker starts with no
  hooks and no instructions (assumption 7). Recommendation: fine as long as agy-launch merges
  before the next release; otherwise refuse the adapter at launch until then.
- A wake-up after a turn that was cut before any response has a `USER_INPUT` as the transcript's
  last prompt or response and counts as typed (a second Prompted). Recommendation: leave it.
- `src/cli/commands/hook.rs` has 654 production lines (580 on main) against the rule of about
  400. Recommendation: a follow-up that moves the waits (`wait_for_services`, `wait_for_turn`,
  `heavy`, `agent_of`, `keep_turn`) into a child module; not in this branch.

Decided by Jan on 2026-12-16: all five stay as they are in this branch. The first three are
handed over to flows agy-launch and agy-status, the last is a follow-up of its own.

### Where to look

1. `src/adapter/agy.rs` `stop` -> `delegated_stop` -> `subagent_call_or_message`, with `turn`:
   when a busy Stop ends no turn. This decides whether a worker ever gets idle and hears news.
2. `src/adapter/agy.rs` `prompted` and `answer`: what the transcript's last prompt or response
   means, and what an unreadable transcript counts as.
3. `src/cli/commands/hook.rs` `run` -> `handle` -> `hook` -> `instructions`: every early return is
   `Reply::Nothing`, and agy's SessionStart returns before the turn is looked at.
4. `src/adapter.rs` `output` and `agy::reply`: the three JSON lines agy reads.

Routine, can be skimmed: the fixtures, the `Agy` arms of the launch methods (empty until
agy-launch), `strategies.rs`, `fuzzing.rs`, `.fuzz/`, the CLAUDE.md lines.

### Checks

- Tests, clippy and fmt passed at 7b9a597 (the implementer's run); after the one test-only fix,
  fmt, clippy and the `turn::` tests of `tests/cli` passed at 2740687. The full suite was not run
  again.
- Probed by hand with the built binary in a scratch store: a folder as `transcriptPath`, the same
  Stop twice, nobody's SessionStart, payloads that are an array, a string, null or start with a
  BOM, a transcript whose last line is a bare string: always `{}`, exit 0, nothing recorded twice.
- Claude Code's security review ran on `main...HEAD`: no findings. The review changed no
  production code, so no fix needed a second review.

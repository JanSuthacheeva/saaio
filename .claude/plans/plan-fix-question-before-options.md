# Fix: a question followed by its options as a list reads as a finished turn

Report: "A turn that ends with a question followed by its options as a list is read as finished,
not waiting. Seen 2026-12-18 with an agy worker (flow agy-smoke, saaio built from main 8449337): it
asked in plain text 'Count the fuzz targets in .fuzz/fuzz_targets, or the files in src/adapter?'
followed by a numbered list of the two options, instead of using its ask_question tool. [...] the
turn became Idle and the research flow showed done instead of waiting; the master would tell the
user the work is ready."

## Report

Expected: a worker whose turn closes with a question and then the options to pick from is
`waiting`, with the question, so the master and the UI show that it needs the person.
Actual: the turn is `idle` with the last option as its note; a research flow (merges nothing)
shows `done` ("answered: <last option>") and its help says the answer is ready.
Steps and environment: agy 1.6.0 worker, research flow, saaio from main 8449337, macOS.

## Reproduction

The worktree's debug `saaio`, a scratch repo, store, shared folder and config, a real
`saaio server` and a real agy worker.

    S=$SCRATCH/repro; mkdir -p $S/home/state $S/repo
    cd $S/repo && git init -q && mkdir -p .fuzz/fuzz_targets src/adapter \
      && touch .fuzz/fuzz_targets/a.rs src/adapter/b.rs && git add .fuzz src \
      && git -c user.email=t@t -c user.name=t commit -qm init
    export SAAIO_HOME=$S/home XDG_STATE_HOME=$S/home/state SAAIO_CONFIG=$S/home/config.toml
    B=<worktree>/target/debug/saaio
    script -q /dev/null env -u CLAUDECODE -u CODEX_THREAD_ID -u ANTIGRAVITY_AGENT \
      -u SAAIO_FLOW_ID -u SAAIO_MASTER $B trust </dev/null
    env -u CLAUDECODE -u SAAIO_FLOW_ID -u SAAIO_MASTER $B start --agent agy --kind research \
      --name ask "Before doing anything, ask me which of these I want, in plain text as your \
      whole answer and without any question tool: count the fuzz targets in \
      .fuzz/fuzz_targets, or count the files in src/adapter. Put the question first, then the \
      two options as a numbered list, and stop."
    (env -u CLAUDECODE -u SAAIO_FLOW_ID -u SAAIO_MASTER nohup $B server >/dev/null 2>&1 &)
    sleep 20; $B status ask; cat $S/home/flows/*.jsonl
    env -u CLAUDECODE -u SAAIO_FLOW_ID -u SAAIO_MASTER $B --stop

Observed (1 of 1 runs, agy answered in 3 s):

    state: done
    timeline[3]{ago,text}:
      54s,started
      47s,"phase: research"
      44s,"answered: Count the files in src/adapter"
    help[2]: "Its answer is ready: `saaio status ask --full`. ..."

    {"kind":"answer","text":"Which of these would you like me to do?\n\n1. Count the fuzz targets in `.fuzz/fuzz_targets`\n2. Count the files in `src/adapter`"}
    {"kind":"idle","note":"Count the files in src/adapter"}

The transcript agy wrote is saved at
`/private/tmp/claude-501/s/387802957333/scratchpad/transcript_question_list.jsonl` (3 lines: the
prompt, a SYSTEM_MESSAGE, the PLANNER_RESPONSE with the answer above).

## Root cause

`src/adapter/answer.rs:9` `turn_end` reads only the answer's last line with text (`last_line`,
`answer.rs:34`) and waits only when that line asks. A question followed by its options puts an
option on the last line, which does not ask, so the turn is `Idle` with the option as note; `fold`
then makes a non-merging flow `Done` (`src/fold.rs:319`). Proven by the reproduction's log: the
`answer` event holds the question on its first line and the `idle` note is the second option, the
exact output of `turn_end` on that text. The last-line rule came in with c64f5b1 "adapter: share
the turn and tool-call readers" (2026-10-16), made for answers like "Done. Shall I go on?", and was
refined by d86a3a5 and b96b818 (code fences) without looking at lists.

`turn_end` is shared, so the same answer misreads in every harness: Claude Code's Stop
(`claude_code.rs:246`), Codex's Stop (`codex.rs:210`), agy's Stop (`agy.rs:217`), a status report's
done message (`server/program_status.rs:140`), and the three "does it ask" checks that keep a Stop
from being `delegated` (`claude_code.rs:313`, `agy.rs:245`): a question with options while a
subagent runs reads as delegated today.

## Fix

`answer::turn_end` alone changes; every caller follows.

- When the last line with text asks, wait on it as today.
- Otherwise, when that line is a list item outside code, walk back over the list it closes: list
  items (`- `, `* `, `+ `, `1. `), lines indented under them and blank lines, none of them in code.
  The line with text just before the list is its lead-in. When the lead-in asks (the same rule as
  today: a sentence that ends in "?", or starts "Let me know" or "Tell me"), the turn is
  `EventKind::waiting(<that sentence>)`.
- Otherwise idle with the last line's last sentence, as today. A summary that ends in a list
  ("Changed three things:\n\n- a\n- b") has a lead-in that asks nothing and stays idle.

`last_line` becomes a reader of the answer's lines with text, each with whether it is in code and
whether it was indented, so `turn_end` can walk back; `plain` and `sentences` stay. No signature
outside the module changes: `pub fn turn_end(answer: &str) -> EventKind`.

## Also affected

- The callers above, all fixed by the one change.
- No stored data is wrong in a way to repair: old `idle` events stay in their logs; a flow that
  showed done for this reason shows done until its next turn.
- docs/flows.md:423 says "`waiting <the question>` when the last line asks one"; it gains "or the
  line before a closing list of options".

## Assumptions

- The waiting event carries only the question, not the options; the options stay in the `answer`
  event the master already reads.
- A lead-in that does not ask by the current rule ("Pick one:") stays idle: no new question words.
- A lead-in that asks anywhere in the line counts, as the last line does today ("Which one? Options:").
- The agy end-to-end test records the reproduction's transcript as
  `src/adapter/fixtures/agy/transcript_question_list.jsonl` (home `/Users/jan`, a fixed
  conversation id, per the fixtures README) and reads it through `stop.json`.

## Decisions

1. Decided 2026-12-18: no prompt change for agy; the parser fix alone. Tell agy workers to ask with ask_question? The worker prompt (`adapter.rs:33`
   `WORKER_PROMPT`) is harness-neutral and says "end your turn with the question"; agy already
   turns an ask_question call into `waiting` with its questions, and the master's answer dismisses
   it. - recommended: no prompt change in this fix. The parser now reads the plain-text form in
   every harness, and a dialog the master answers goes through the Esc-then-type path, which is
   weaker than a turn that simply ended with a question. Revisit if agy keeps asking in ways the
   rule misses.

## Tasks

- [x] Add `waits_on_a_question_before_its_options` in `src/adapter/answer.rs` tests: the
  reproduction's answer gives `EventKind::waiting("Which of these would you like me to do?")`
  (fails today with `left: Idle { note: "Count the files in src/adapter" }`), a bulleted variant
  and one with an indented line under an item wait too, and "Changed three things:\n\n- a\n- b"
  stays `Idle { note: "b" }`; then fix `turn_end`
- [x] Record `transcript_question_list.jsonl` in `src/adapter/fixtures/agy/` (README entry under a
  new "A question in plain text" heading) and add an agy test that its Stop gives the `Answer` and
  `Waiting`, not `Idle`; a Claude Code test that such a `last_assistant_message` with running
  subagents is `Waiting`, not `Delegated`
- [x] docs/flows.md:423: the end of a turn waits when the last line asks, or the line before a
  closing list of options; CHANGELOG `### Fixed` line under Unreleased; this plan in CLAUDE.md's
  plan list
- [x] End-to-end: run the reproduction again and see `state: waiting`, the timeline's
  `waiting: Which of these would you like me to do?` (or the agy wording of the day, a question
  followed by its options) and a `waiting` event after the `answer` in the log

## Review

Reviewed 2026-12-18 in an isolated context against main (5 commits, d834f89..594ed85).

**Fixed** - nothing; no finding was proven wrong against the plan.

**Open**

- A lead-in that asks anywhere in its line counts (as the plan assumes), so a rhetorical question
  before a closing list waits: "## Summary\n\nWhy did it fail? The cache was stale.\n\n- fixed
  the cache\n- added a test" gives `waiting: Why did it fail?`, and "Done. Is that all? Yes,
  here are the changes:\n\n- a\n- b" gives `waiting: Is that all?` (both shown by a probe run).
  The last line has the same rule today, but a summary that ends in a list of changes is common.
  Recommendation: keep it for now. It is rare, a false `waiting` is safer than a false `done`,
  and the plan's "Which one? Options:" case needs the looser rule. Revisit if real summaries
  start reading as waiting.
- Indented lines count as list lines even when no item comes before them, so a 4-space code
  block after a question waits ("Should I go on?\n\n    cargo test" -> `waiting`, before:
  `idle cargo test`). This reads as intended: the turn did ask. No change.
- Not covered, as before the fix: `1)` items, task lists are covered ("- [ ] a" waits), and
  tables are not lists ("Which one?\n\n| a | b |..." stays idle). A question, its options and
  then a closing remark ("...\n2. B\n\nI lean A.") stays idle, as the plan's rule says.

Decided 2026-12-18: all three kept as they are; no further tasks.

**Where to look**

1. `src/adapter/answer.rs` `turn_end` -> `lead_in`: the walk back over the closing list, where
   `listed` treats any indented line as part of the list and code stops the walk.
2. `src/adapter/claude_code.rs:313` and `src/adapter/agy.rs:245`: a question before its options
   now wins over `delegated` while subagents run (tested for Claude Code).
3. Skim: the agy fixture and its test, docs/flows.md, CHANGELOG, CLAUDE.md's plan list.

**Checks** - `cargo test --all-features`, clippy and `cargo fmt --check` passed at 594ed85; the
review changed no code. No security review tool ran (the change is a pure string parser with no
I/O); reviewed by hand for that.

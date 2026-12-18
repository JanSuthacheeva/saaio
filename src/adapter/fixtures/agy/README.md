# agy fixtures

Hook payloads and transcripts recorded with Antigravity CLI (agy) 1.5.30 on 2026-12-13 and
2026-12-16, 1.5.32 on 2026-12-17, and 1.6.0 on 2026-12-18, hooks from a workspace's `.agents/hooks.json`. The home folder is `/Users/jan`, the
workspace `/work/shop`, and every conversation id a fixed UUID. A `transcript_*.jsonl` is the file
a payload's `transcriptPath` names (`transcript_full.jsonl`) as it stood when that hook ran.

## A typed prompt and its answer (conversation ...06)

- `session_start.json`, `pre_invocation.json` with `transcript_typed.jsonl`,
  `post_invocation.json`, `stop.json` with `transcript_answer.jsonl`
- `pre_invocation_second.json` with `transcript_typed_second.jsonl`: the next prompt of the same
  conversation, typed after an answer

## A question in plain text

- `transcript_question_list.jsonl`: a worker's answer that asks, then lists the options as a
  numbered list, with no ask_question call; the tests read it at `stop.json`

## Tools (conversations ...02 and ...04)

- `pre_invocation_next.json`: `invocationNum` 1, the model's next step of the same turn
- `pre_write_file.json`, `post_write_file.json`, `post_edit_file.json` (`Target`, `Replacement`),
  `post_edit_file_edits.json` (`Edits[]`)
- `pre_run_command.json`, `post_run_command.json`

## A subagent (root ...02, subagent ...03)

- `pre_invoke_subagent.json`, `post_invoke_subagent.json`
- `subagent_session_start.json`, `subagent_pre_invocation.json`, `subagent_pre_read_file.json`,
  `subagent_post_read_file.json`, `subagent_stop.json`: the subagent's own hooks
- `stop_subagent_out.json` with `transcript_subagent_out.jsonl`: the root's Stop while the
  subagent runs (`fullyIdle` false)
- `pre_invocation_subagent_back.json`: the root woken by the subagent's message
- `stop_subagent_back.json` with `transcript_subagent_back.jsonl`: the root's last Stop

## A background command (conversation ...05)

- `pre_run_command_background.json`
- `stop_background.json` with `transcript_background.jsonl`: Stop while `sleep 45` runs
  (`fullyIdle` false)
- `post_run_command_background.json`: its PostToolUse, when the command ended
- `pre_invocation_wake.json`: the wake-up that follows; its transcript is
  `transcript_background.jsonl` too, byte for byte
- `stop_after_background.json` with `transcript_after_background.jsonl`

## Questions, skills and a continued Stop (conversation ...01)

- `pre_ask_question.json`, `post_ask_question.json`
- `pre_read_skill.json`: `read_file` of a skill's `SKILL.md`
- `pre_invocation_skill.json`: a prompt that starts with `/demo-plan`
- `pre_invocation_continued.json`, `stop_continued.json`: after a Stop hook answered
  `{"decision":"continue"}` (`invocationNum` 2, `executionNum` 1, `continuationActive` true)

## A failed turn (conversation ...07)

- `stop_error.json` with `transcript_error.jsonl`: the model's requests refused (a proxy answering
  403) from the conversation's second prompt on

## Subagents that bring no message of their own

Transcripts only; the tests read them at `stop_subagent_back.json` with `fullyIdle` false, the Stop a
background command started later would give.

- `transcript_subagent_failed.jsonl`: its requests refused; agy tells the root
- `transcript_subagent_silent.jsonl`: told never to send a message; agy tells the root it went idle
- `transcript_subagent_killed.jsonl`: stopped with `manage_subagents`; nothing tells the root

## Parallel, cancelled and failed calls

- `transcript_tools.jsonl`: an Esc in a call, three calls in one response (the last a missing file),
  retried requests (`ERROR_MESSAGE`)

## Edited by hand

- `post_run_command_merge_request.json`: `post_run_command.json` with `gh pr create --fill` as its
  `CommandLine` and a pull request's URL in its `result`

# Fix: the weekly stable workflow fails at clippy on `assert_is_empty`

Report: "The weekly stable workflow (.github/workflows/stable.yml) fails on main on Linux and
macOS: run 49435986740 (2026-12-15) stops at `cargo +stable clippy --all-targets --locked -- -D
warnings` because clippy has a new lint, assert_is_empty. Rewrite those asserts the way the lint
wants rather than allowing it; they must still pass clippy and tests on the pinned toolchain
(1.95.0). Clippy stops before the tests, so also check that the tests pass on latest stable. Check
whether the older failed runs had another cause that still stands. Prove it by running the stable
workflow on the branch. PR #147 touches src/adapter.rs, so keep the change there minimal. The disk
has little free space: avoid needless full builds."

## Report

Expected: the `stable` workflow passes on main on Linux and macOS: clippy and the tests on the
latest stable Rust.
Actual: every scheduled run since 2026-11-02 failed at the clippy step; the test step was skipped
each time, so nothing is known about the tests on a stable newer than the pinned 1.95.0.
Steps and environment: `gh workflow run stable.yml`, or its Monday schedule; rustc 1.99.1 (runs of
2026-11-02 and 11-09), 1.100.0 (11-16, 11-23), 1.100.1 (11-30, 12-07, 12-15).

## Reproduction

The seven failed scheduled runs, read from `gh run view <id> --log-failed`:

| Run | Date | rustc | Linux | macOS |
|---|---|---|---|---|
| 41470810959 | 2026-11-02 | 1.99.1 | clippy: 4 places | clippy: same |
| 42648378549 | 2026-11-09 | 1.99.1 | clippy: 5 | clippy: same |
| 43896100824 | 2026-11-16 | 1.100.0 | clippy: 5 | clippy: same |
| 45231736402 | 2026-11-23 | 1.100.0 | clippy: 5 | cancelled after 15 min, no step ran |
| 46488923621 | 2026-11-30 | 1.100.1 | clippy: 6 | clippy: same |
| 47896363276 | 2026-12-07 | 1.100.1 | clippy: 6 | cancelled after 15 min, no step ran |
| 49435986740 | 2026-12-15 | 1.100.1 | clippy: 8 | clippy: same |

Every error in every run is `clippy::assert_is_empty` ("used `assert!` to check that a value is
empty"); no run has another error. The count only grew as new asserts of that shape were merged.
The two cancelled macOS jobs never got a runner (no steps, ended exactly 15 minutes after they
were queued): GitHub's side, nothing in the repository.

Locally, at 0bce385, with the 1.99.1 toolchain that is installed (the lint is in it, and it flags
the same places as CI's 1.100.1):

    cargo +1.99.1 clippy --all-targets --locked -- -D warnings
    # error: used `assert!` to check that a value is empty
    #    --> tests/cli/stack.rs:128:5
    #    --> src/adapter.rs:499:9
    #    --> src/config/tests.rs:279:5
    #    --> src/processes.rs:111:9
    #    --> src/server/tests/program_status.rs:95:5
    #    --> src/server/tests/program_status.rs:321:5
    #    --> src/stack.rs:169:9
    #    --> src/stack.rs:170:9
    # error: could not compile `saaio` (lib test) due to 7 previous errors

Fails every run.

## Root cause

Clippy since Rust 1.99 has `assert_is_empty` in a group `-D warnings` denies: it flags
`assert!(x.is_empty())` without a message, since a failure prints nothing about `x`, and suggests
`assert_eq!` against an empty value. Eight test asserts have that shape. The other 31
`assert!(... .is_empty(), ...)` in the repository carry a message or join two conditions and are
not flagged. The pinned 1.95.0 does not know the lint, so CI never saw it.

Proven by experiment: with the eight asserts rewritten as under Fix,
`cargo +1.99.1 clippy --all-targets --locked -- -D warnings` finishes without an error (the
experiment was reverted).

## Fix

Each flagged assert becomes an `assert_eq!` against an empty vector, in the two forms the tests
already use (`Vec::<FlowId>::new()` in `src/store.rs`, `vec![]` in `src/program_status.rs`):

| Place | Becomes |
|---|---|
| `src/adapter.rs:499` | `assert_eq!(Adapter::Codex.resume_wiring(Some(&current)), Vec::<String>::new());` |
| `src/config/tests.rs:279` | `assert_eq!(fix.branch_types, Vec::<String>::new());` |
| `src/processes.rs:111` | `assert_eq!(under(&all, 301), Vec::<&Process>::new());` |
| `src/stack.rs:169` | `assert_eq!(on_merge(&flows, &flows[0], ""), vec![]);` |
| `src/stack.rs:170` | `assert_eq!(on_merge(&flows, &flows[1], "main"), vec![]);` |
| `src/server/tests/program_status.rs:95` and `:321` | `assert_eq!(blockers(&store, id), Vec::<String>::new());` |
| `tests/cli/stack.rs:128` | `assert_eq!(lab.branches(), Vec::<String>::new());` |

`vec![]` only where the element type is inferred (stack.rs); a `Vec<String>` or `Vec<&Process>`
compared with `vec![]` is ambiguous. One line changes in `src/adapter.rs`, which PR #147 also
edits (rustfmt breaks it over four). No production code changes.

PR #147 merged first and brought six more, rewritten the same way after merging main: in
`src/adapter.rs` four compare with one `let none = Vec::<String>::new();` and `waiter_env()` with
`vec![]`; in `src/adapter/agy/tests.rs` `questions[1].options` with `vec![]`.

## Also affected

- The tests on latest stable have not run since 2026-10-27 (1.99.1, green). Whether they pass on
  1.100.1 is unknown until the workflow runs on the branch; a failure there is a second bug.
- PR #147 and any other open branch may add asserts of the flagged shape; only the stable
  workflow catches them, after the merge.
- The weekly run failed seven times before anyone read it: a scheduled run on main notifies
  nobody in a way that was noticed.

## Assumptions

- No regression test of its own: the check is the stable workflow, and locally
  `cargo +1.99.1 clippy`.
- No CHANGELOG entry: nothing a user can see changes.
- `stable.yml` stays without `--all-features`: it mirrors `cargo install --git`, which never
  builds `saaio-site`.
- The branch is pushed before the merge request is written, since the proof asked for is a
  `workflow_dispatch` run on it.

## Open questions

None. Making a failed weekly run visible was decided as a roadmap item, not part of this fix: "An
issue when a weekly workflow fails" in ROADMAP.md, Planned soon.

## Tasks

- [x] Rewrite the eight asserts as in Fix (`cargo +1.99.1 clippy --all-targets --locked -- -D
  warnings` fails today with `used assert! to check that a value is empty` at those eight places
  and passes after); on the pinned toolchain `cargo fmt --check`,
  `cargo clippy --all-targets --all-features -- -D warnings` and `cargo test --all-features` pass
- [x] Name this plan in CLAUDE.md's list of plans
- [x] Merge main, which got PR #147 (a451ba1) on 2026-12-16, and rewrite the six asserts of the
  flagged shape it added: five in `src/adapter.rs` (`agy_takes_no_arguments_until_saaio_launches_it`),
  one in `src/adapter/agy/tests.rs`
- [x] End-to-end: push the branch, `gh workflow run stable.yml --ref flow/stable-clippy`, and see
  both jobs green, the clippy and the test step each; if the test step fails on stable, stop and
  report it as its own bug

## Result

`workflow_dispatch` runs on `flow/stable-clippy`, 2026-12-16, cargo 1.100.1, clippy and tests
green on Linux and macOS in both: 49704253740 at b444b3c, and 49705868767 at 97bfb7f, after main
with PR #147 was merged in.

## Review

Reviewed `origin/main...12caf72`, isolated from the implementation. No defect in the code: every
rewritten assert checks what it checked before and now prints the value when it fails; no
production code changes, and no assert of the flagged shape was found in `src/bin/site/`, which
`stable.yml` does not lint.

### Fixed

- This plan was behind the branch: Fix left out the six asserts from PR #147, and the open
  question was already answered by the roadmap row. Corrected in the commit that adds this section.

### Open

- The roadmap row names `stable` and `fuzz`, but `ci.yml` also runs `deny` alone on a daily
  schedule, with no issue on failure either. Recommendation: decide when the item is built whether
  it covers that run too; no change now.
- The row's "fail without telling anyone" can read as if both fail today; the last four `fuzz` runs
  passed. Recommendation: "when the weekly `stable` or `fuzz` workflow fails, nothing in the
  repository says so, ..."; wording only, not a blocker.

### Where to look

1. `src/adapter.rs` `agy_takes_no_arguments_until_saaio_launches_it`: the only rewrite that is not
   one for one (a shared `none`).
2. `ROADMAP.md`, the new row: the only text users see.

Routine, skim: the other asserts, CLAUDE.md's plan list.

### Checks

fmt, clippy and tests passed at 97bfb7f on the pinned toolchain, as reported by the implementer;
the `stable` run 49705868767 at the same commit is green on Linux and macOS, clippy and tests each
(read from GitHub). Since then only this plan and ROADMAP.md changed; the docs site's tests, its
link check included, pass at 12caf72. No security review tool ran: the diff is test asserts and
Markdown.

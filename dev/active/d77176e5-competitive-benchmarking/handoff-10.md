# Handoff: Competitive benchmarking (d77176e5), session 9, wind-down

**Date:** 2026-11-17
**Prior handoffs:** [handoff-9.md](handoff-9.md) and [handoff-8.md](handoff-8.md). Their rulings and traps stand unless this file records a resolution. Steward handoff: `dev/active/2caf738d-1-0/handoff-6.md`.

## Current state

- Lead `gf2-a4` under steward `gf2-29`, with peer leads `gf2-d5` and `gf2-cf`. The owner wound the stream down through the steward. No worker, gate or cargo process of this lead runs, and every lease is released. The parked issues stay assigned to `agent:gf2-a4`, and each records a "Park state (2026-11-17)" section.
- Wave 5 is in `progress.json`.

| issue | branch, head | state |
|---|---|---|
| `3461a52a` | none | 2026-11-17 window curves recorded; the falsification of the 0.90 estimate is recorded; open until `0e84343d` and `5abf489d` decide |
| `f970febd` | merged `ea0612bf4` | done; landed |
| `9a1b24fc` B | `worktree-agent-9a1b24fc-b` at `92ed406f7`, on A `c7e482e45` | content complete; Codex review round 3 passed; merging `main` is blocked by the tree-limit hook (D-15 removal pending at `gf2-d5`) |
| `b88f2240` | `worktree-agent-b88f2240` at `6261b8c45`, on main `994a7ba58` | engine plus rework 1 plus the lead's SplitMix64 convergence; checks green (indication); not re-reviewed, not gated |
| `7fbd1042`, `243d1160`, `4443de83` | unchanged since handoff-9 | wait for `9a1b24fc`; each hits the same hook when it merges `main` |

Worktrees left in place: `agent-9a1b24fc-b`, `agent-b88f2240`, `lead-d77176e5` (branch `lead-d77176e5-s9`), and `jit-3461a52a-run`. The `agent-f970febd` worktree is reclaimed; its branch is kept.

## What happened

- Recorded the 2026-11-17 window on `3461a52a`. On DVB-T2 normal rate 1/2 at cap 50, the FER $10^{-3}$ crossings are: 0.875 at 1.184 dB, 0.90 at 1.241 dB, 0.75 at 2.411 dB. This falsifies the "0.90 optimal" estimate by 0.057 dB, just past its precision. The slice is outside the `0e84343d` campaign. The steward accepted the record.
- `f970febd` landed. Codex implemented it, Claude Opus reviewed it (failed round 1, passed round 2), and Codex passed the code-review gate. `cargo-ci` passed at the tip and again on the merged tree, because `dev/index.md` had moved on `main`. The landed gate passed. A fix rode along: `nr_5g_rate_matched` now rejects $k < 2Z$, which release builds used to wrap.
- `9a1b24fc` B: Claude Opus finished the parked draft, and three Codex review rounds found B1 to B4. B1, a cache partial-key collision handing out the wrong code's matrices, was a real correctness defect; it is fixed and tested with a 2×104 counterexample.
- `b88f2240`: the Claude review passed with five findings. Codex reworked them (non-known error population, keyed sample blocks, bracket expansion). The lead replaced `DefaultHasher` with `gf2_core::rng::splitmix64` and converged `sim_runner` and gf2-sim's test source onto it.
- Lead records were merged as `2fb9258ea`; the later records are on `lead-d77176e5-s9`.

## Next

1. When `gf2-d5`'s D-15 change is on `main`, run `git merge main` on `worktree-agent-9a1b24fc-b`. Expect conflicts in A's files and in `fresh_tuning_process.rs` (from `5f33fb28`). Then reword `ef302cbde` (a 72-character subject) with `git rebase -r` under `GIT_SEQUENCE_EDITOR` and `GIT_EDITOR` scripts, because interactive mode is unavailable. Run `cargo-ci` and `code-review`, then land A and B together.
2. `b88f2240`: a Claude re-review of `3db2134e6..6261b8c45`, a merge of main, the gates, then landing.
3. Then, in dependency order: `52a71049` (DVB-T2 staircase ensemble) and `bfe6faa5` (NR protograph), then `e6304988` (the tool; `dev/tools/ldpc-density-evolution/` is this lead's per the steward), then `3ee0df72` (harness), then `0e84343d` and `5abf489d`. Queue lines go to the steward with their estimated minutes.
4. After `9a1b24fc`: `7fbd1042`, `243d1160`, `4443de83`, `2275f760`, then `ae03bcd0`.
5. Once `5f33fb28` lands, drop `tuning_profile_committed.rs` from the fixture row of [inventory-3461a52a.md](inventory-3461a52a.md).

## Rules of this session (steward and owner)

- The gf2 code repository is never pushed, by anyone (charter D-16). Only the steward pushes the tracker. Put this in every brief.
- D-15: the tracked tree has no size limit; the file, commit and content rules remain.
- Report to the steward every refusal by a hook, checker or gate that names no real defect: what refused, the message, and the time lost.
- `BUSY_HOST_OVERRIDE=1` for gate runs was an owner decision for session 9 only. **It has expired.** Do not set it without a new decision.
- One cargo worker of this lead at a time, until the steward lifts the rule after the token-pool fixes. A run that needs no cargo (review, design, issue records) runs in parallel.
- `docs/`: a page belongs to the issue whose behaviour it states; name the pages in each landing request.
- File boundary: this lead owns `crates/`, `experiments/`, `benchmarks/`, `dev/active/d77176e5-*`, `dev/active/ae03bcd0-*`, `dev/scripts/bench-window/queue.tsv` and `dev/tools/ldpc-density-evolution/`. `45ecf975`'s lead (`gf2-cf`) may edit `experiments/aff3ct-ldpc-gaps` and parts of `crates/gf2-coding/tests` only through the steward's approval.

## Traps

- **The tree-limit hook blocks merging `main` into any branch older than `93d6c6998`.** Evidence: "max_tree_bytes changes to 20873635, not the measured tree plus tree_headroom_bytes, 21035908". No hook bypass by anyone; the steward ruled the fix (D-15).
- **Messaging a worker can put two cargo workers on this lead at once.** A rework message resumed a cargo-running worker while another held the slot. Instead, write "edit now, no cargo until I say" into the rework, and free the slot explicitly.
- **An unquoted heredoc (`<<EOF`) with backticks in a brief runs the backticked commands.** One brief edit launched `cargo nextest` this way. Instead, quote the heredoc (`<<'EOF'`) or write the text from a Python file.
- **`jit claim heartbeat` and `jit claim release` take the issue ID, not the lease ID they print.**
- **`std`'s `DefaultHasher` makes no promise to stay the same across Rust releases.** Never derive a recorded seed with it; use `gf2_core::rng::splitmix64`.
- **A review of a draft's test can pass while the test never reaches the path it names** (B4: codes prepared before the reload). Ask the worker for mutation checks.
- **Pre-merge `cargo-ci` does not count for the merge when `main` has moved in any declared input.** The inputs include `dev/` and `docs/`. Plan a merged-tree rerun of about 5 to 16 minutes.

## Friction reported to the steward

- The pre-commit tracked-budget hook, about 19:40: the merge of `main` into `9a1b24fc-b` was refused with the message above. No defect; the merge is blocked until D-15 lands, and about 10 minutes of worker time were lost.
- The session's PreToolUse Bash hook, about 19:46: it refused a one-shot `pgrep -f` listing as a "wait loop". No defect; about 1 minute lost.

## Open questions for the invoker

- When the stream resumes, and whether the one-cargo-worker rule is lifted by then.
- `0e84343d` risk (estimate): if the staircase DE entry for DVB-T2 normal 1/2 is 0.90, the window data already falsify it under the pre-registered rule. A second falsification rejects the table for DVB-T2. Recorded on `3461a52a`.

## References

- Plan and contracts: [plan-3461a52a.md](plan-3461a52a.md); design of `9a1b24fc`: [design-9a1b24fc.md](design-9a1b24fc.md).
- Charter: `dev/research/2caf738d-charter.md` (D-15, D-16).
- Landing flow: `dev/index.md`.

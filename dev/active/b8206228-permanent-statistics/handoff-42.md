# Handoff: Separate experiment code from the library crates (45ecf975), session 45

**Date:** 2026-11-17
**Lead:** gf2-cf under steward gf2-29. The owner ordered this stream wound down at about 20:15 local; CI friction removal is the only work that continues.
**Prior handoffs:** [handoff-41.md](handoff-41.md), [handoff-40.md](handoff-40.md), [handoff-39.md](handoff-39.md). Their traps still bind unless resolved below.

## Current state

No lease is held. Every worktree named below is left in place.

| Issue | State | Branch, tip | Where it stands |
|---|---|---|---|
| `@/issue/411e7267` | done | merged as `994a7ba58` | cargo-ci passed on the merged tree; landed passed. |
| `@/issue/67194d70` | in progress | `worktree-agent-67194d70` at `91c53724a` | Verifier and tests committed, and cargo-ci passed at the tip. The code is not on `main`. Its same-seed rerun line is on `main` (merge `2ea1ffbc9`, window key `ecfcc687b6e5b0a8`). The line runs from `.agents/worktrees/jit-67194d70-run`, detached at `91c53724a`, and writes `.agents/campaign-evidence/67194d70/validation-rerun/`. Estimate: 25 min. |
| `@/issue/66fefd9e` | in progress | `worktree-agent-66fefd9e` at `5152a691a` | Rework 3 fixes both findings of the last code-review. cargo-ci passed at `e810f30a4`. The run at `5152a691a` failed with exit 2: my hold on the queue moved its TMPDIR mid-run. |
| `@/issue/506f76d4` | in progress | `worktree-agent-506f76d4` at `fa69cda39` | `main` is merged in and the 2026-11-14 F1 is fixed. Both cargo-ci runs this session were refused by the environment (see the issue record). code-review has not rerun. |
| `@/issue/5f33fb28` | backlog | none | REQ-01 inventory, rulings and owner decisions are in [5f33fb28-inventory.md](45ecf975/5f33fb28-inventory.md) and on the issue. It starts after 506f76d4 lands. |
| `@/issue/0fe85425` | in progress, no new branch | old `worktree-agent-0fe85425` as a map | Re-audit and rulings are in [0fe85425-audit.md](45ecf975/0fe85425-audit.md) and on the issue. It starts fresh from `main` after 506f76d4 lands. |
| `@/issue/95077f84` | backlog | none | The record now names two instances: the `crates/gf2-core/Cargo.toml` dev-dependency on `tuning-campaign-support`, and the cited exception in `crates/gf2-coding/examples/support/mod.rs`. |
| `@/issue/da6200b8` | in progress | `worktree-agent-da6200b8`, 341 behind | Not started. It waits for `@/issue/d1eba151` on `main` (steward's word), then merges `main` and fixes its 4 blocking writer-detection findings. |
| `@/issue/06ed1a14`, `@/issue/63400260` | backlog | none | Filed this session under 45ecf975. Both depend on 5f33fb28. |

Worktrees: `agent-67194d70`, `jit-67194d70-run`, `agent-66fefd9e`, `agent-506f76d4`, `agent-411e7267` (at `994a7ba58`, landed), `agent-5f33fb28` (at `b631f079d`, unused), `agent-45ecf975-records`.

## What happened

- 67194d70:
  - Its window evidence was rechecked by digest; the steward accepted it.
  - Code-review then found that REQ-02 had no verifier. Handoff-40's claim that the tests covered it was wrong, and the issue records the correction.
  - A Codex worker added `verify_validation` and `permanent_validation --verify`. Claude review found one blocker (torn log lines), which I fixed. The verifier passed the 2026-11-14 record.
  - The owner then chose a same-seed rerun with the new executable, recorded on the issue.
- 411e7267 landed:
  - Code-review rejected the duplicated root helper. It became one example module, with its exception tracked on 95077f84.
  - The landing exposed leftover ignored vectors under `benchmarks/expected/` in the primary checkout. The emitters reproduced both files byte for byte, and I removed them.
- 66fefd9e rework 3 corrected two passages the pass had already counted. The count stays at 68.
- The 5f33fb28 inventory and the 0fe85425 re-audit ran read-only. The steward and the owner ruled on every question they raised.

Dispatch record:

| Work | Vendor, model | Result |
|---|---|---|
| 5f33fb28 inventory | Claude Opus 5.5 | accepted |
| 411e7267 implementation | Codex gpt-6-luna xhigh | accepted after lead fixes and one review rework |
| 0fe85425 re-audit | Claude Sonnet 5.5 | accepted |
| 67194d70 verifier | Codex gpt-6.1-sol high | accepted after lead fixes |
| Review of the 67194d70 verifier | Claude Sonnet 5.5 | FAIL, 1 blocking, fixed |

## Rules standing from 2026-11-17

- No session pushes the gf2 code repository (charter D-16). Only the steward pushes the tracker. Every worker brief says so.
- Charter D-15: there is no tree limit. Until gf2-d5's checker change lands, a branch that merges `main` may be refused over `max_tree_bytes`. Wait for the fix; never bypass. The 5f33fb28 edits to `scripts/tracked-budget.toml` merge after it.
- Report to the steward every refusal by a hook, checker or gate that names no defect in the change under test: what refused, the message, the time lost.
- `BUSY_HOST_OVERRIDE=1` in gate run environments was an owner allowance for this session only, and it has expired. No gate record of this session was made under it.
- One cargo client of this lead at a time. One landing on `main` at a time, and only after the steward's go.

## Friction reported to the steward

Refusals that named no defect in the change under test, at local times:

- 19:09, 19:14 and 19:24: cargo-ci `test` refused with tests not run and none failed. On 411e7267, 19 of 6647 were not run; on 67194d70, 28 of 6656, twice. Each cost a rerun of about 2 to 5 min; the first also took about 5 min of diagnosis.
- 19:26: cargo-ci for 66fefd9e failed instantly. My own `TMPDIR` guard caused it.
- After the 411e7267 landing: check-references reported 2 faults. They were the issue's own Background naming the removed vectors. Rewording took about 5 min.
- A Claude Code Bash hook blocked a one-shot `pgrep -f` listing as a wait loop, about 1 min.
- 20:11: cargo-ci for 506f76d4 was refused by `scalar-lane-nextest`, which killed 5 trivial `gf2-algebra` tests at 15 s under load 11 to 13. The cold run took about 17 min.
- 20:14: cargo-ci for 506f76d4 was refused again by the not-run pattern, 27 of 6593. That run ended at the moment of the wind-down order, and the queued 66fefd9e run started at 20:14:27. My hold then moved its `TMPDIR`, so it failed with exit 2 after 113 s. This was the only cargo run after the order.
- Self-inflicted: the 67194d70 code-review at `d36f223a4` ran before the window evidence existed, about 7 min.

## Next

1. 66fefd9e: cargo-ci at `5152a691a`, then code-review, then a landing request.
2. 506f76d4: cargo-ci at the tip, then code-review (its F1 is fixed by `1f3469d50`), then a landing request when no window builds `experiments/aff3ct-ldpc-gaps/`.
3. After the next window: 67194d70's rerun evidence and comparison, the verifier on both records, code-review, then landing (see the issue's wind-down note).
4. 5f33fb28 from the inventory, then 06ed1a14 and 63400260. Then 0fe85425 from the audit, then 95077f84.
5. da6200b8 once d1eba151 is on `main`.
6. 45ecf975: close the remaining children, then the epic.

## Traps

- The window runner reads `queue.tsv` beside its own script in the primary checkout (`dev/scripts/bench-window/run-window.sh:80`). A queue line that exists only on a branch never runs; land it alone first.
- An AI code-review run before the window evidence exists fails on the missing evidence (handoff-39 already says this, and this session repeated it). Do not run it before the evidence.
- `cargo-ci` declares no inputs, so any commit, even a queue line, needs a fresh cargo-ci at the new tip.
- The not-run failure (`@/issue/959ab809`): a run ends with exactly 6628 tests run, none failed, and no test started from the gpu-serial binaries `permanent-statistics::{campaign_bins, campaign_determinism, campaign_validation}` and `gf2-algebra::gpu_dispatcher`. It is not specific to the 4-slot tests. Rerun with `--force`; a not-run result is no verdict.
- Under load 11 to 13, unrelated trivial tests can be killed together at the 15 s limit (506f76d4, `gf2-algebra` `packed::bipedal3`). That is no verdict either.
- Holding a queued gate run by putting a file at its `TMPDIR` path fails the gate instantly or mid-run and leaves a failed record. Twice this session it turned a held run into a failed record. Chain gate runs with `|| break` between steps, or start each run by hand.
- A landing that removes ignore lines exposes formerly ignored files in other checkouts. Other worktrees may still hold `benchmarks/expected/*.bin` from before `@/issue/411e7267`; only the primary checkout was cleaned.
- Issue prose names a removed file only by its removed directory or in plain words; a bare file name or a removed path faults the reference check after landing.
- `jit dep add` refuses an edge that makes an existing one transitive, and it reports nothing on stdout. Use `--reduce` and verify with `jit graph deps`.

## Open questions for the steward

- When the owner names the next window: the 67194d70 rerun (25 min) is the only line of this stream.
- Whether 506f76d4 and 66fefd9e should resume before the token-pool fix lands, given two environment refusals each.

## References

- [plan.md](45ecf975/plan.md), [5f33fb28-inventory.md](45ecf975/5f33fb28-inventory.md), [0fe85425-audit.md](45ecf975/0fe85425-audit.md), [history-rewrite-runbook.md](45ecf975/history-rewrite-runbook.md).
- Charter: `dev/research/2caf738d-charter.md` (D-15, D-16).

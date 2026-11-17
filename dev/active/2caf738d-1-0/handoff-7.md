# Handoff: gf2 1.0 release (2caf738d), steward session 7

**Date:** 2026-11-17
**Prior handoff:** `dev/active/2caf738d-1-0/handoff-6.md`. Its traps still bind
unless resolved below.
**Lead handoffs of this session:**
`dev/active/b4b4b9ee-tech-debt-2026-06-30/handoff-9.md` (CI friction, the one active stream),
`dev/active/d77176e5-competitive-benchmarking/handoff-10.md`,
`dev/active/b8206228-permanent-statistics/handoff-42.md`.

## Current state

- One stream is active: CI friction removal under `@/issue/b4b4b9ee`. Its lead is an interactive Codex session that uses Codex sub-agents only and reports to the owner directly. No steward session is open.
- The benchmarking stream (`@/issue/d77176e5`) and the experiment-separation stream (`@/issue/45ecf975`) are wound down by the owner's order. Every issue they held carries its park state; their worktrees remain.
- `origin/main` of the code repository is at `2fb9258ea`, from two steward pushes on 2026-11-17 that the owner did not intend. Local `main` is ahead of it. The owner has not said whether `origin` is rolled back to `693c4c659`.
- The tracker home is pushed up to the snapshot that carries this handoff's session.
- The host runs cargo-nextest 0.9.152 since 2026-11-17 20:50 local; the 0.9.133 binary is kept beside it with the suffix `.0.9.133.bak`.
- No benchmark window is armed. Two lines wait: the same-seed validation rerun of `@/issue/67194d70` (on `main`, about 25 min) and the cold and warm cargo-ci pair of `@/issue/99fe2731` with `@/issue/a553ba82` (on a branch, awaiting review, about 45 min).

## Landed and closed this session

- `@/issue/a9ddca84`, `@/issue/121f55fb`, `@/issue/f970febd`, `@/issue/411e7267`.
- Lead records of the three streams, the `@/issue/67194d70` queue line, and charter D-15 and D-16.

## Owner decisions of this session

- Charter D-15: the tracked tree has no size limit. `@/issue/ab0a3c72` removes it; its review failed and its rework is the active lead's first item. Until it lands, a branch older than `93d6c6998` cannot merge `main`.
- Charter D-16: sessions never push the code repository.
- Build-loop levers 1 to 5 are taken, simplest first; levers 2 and 5 land together. Two further issues narrow the scalar lane and fold the tuning builds into the test build.
- The `ci` nextest profile reports slow tests and kills none; a `budget` profile keeps the kill for the quiet-host epic gate (`@/issue/5b3313b0`).
- cargo-ci workloads are tested under Poisson arrivals with the overload bound 24 + C, C being the active cargo clients (`@/issue/915f1468`).
- `@/issue/67194d70`: a same-seed rerun with the final executable is REQ-01's evidence.
- `@/issue/5f33fb28`: the tuned arm's coding profile moves into `experiments/aff3ct-ldpc-gaps/tuning-profiles/`; all `@/issue/55c3e433` data is deleted; `qc-route-candidate.json` stays with the tuned arm; ten driver tests go, where the earlier decision said nine.
- The pre-rewrite rollback material is deleted on 2026-11-24, by the session the owner has open that day, after the owner confirms.
- `BUSY_HOST_OVERRIDE=1` on gate runs applied to the leads of this session only and has expired.

## Steward rulings that bind the leads

- Criteria are read literally: an issue with a window criterion lands after its window evidence is on the issue.
- An issue record names a removed path as `<commit>:<path>` once `@/issue/83ca8ca5` lands; a branch-only document is linked with `jit doc add --commit`.
- A refusal by a hook, checker or gate that names no defect in the change under test is reported with its message and the time lost.
- `@/issue/35dc66f6` is held until the indication of `@/issue/06ed1a14` decides whether the `gf2_tuning_baked` cfg survives.
- New executable code that will hold the host in a window is reviewed and dry-checked before its queue line lands.

## What to do next

1. The active lead follows the priority order of `handoff-9.md`: `@/issue/ab0a3c72`, `@/issue/880dfe05`, levers 2 and 5, `@/issue/5b3313b0`, `@/issue/83ca8ca5`, `@/issue/959ab809`, `@/issue/915f1468`, then lever 3 and the step-reduction issues.
2. After `@/issue/880dfe05` deploys: a SIGKILL test returns its tokens and one hour of sampling shows 24 idle tokens, before more than three cargo workers run.
3. Arm a benchmark window when the owner names a time.
4. Resume the two parked streams on the owner's word, from their handoffs. `@/issue/9a1b24fc` branch B merges `main` once `@/issue/ab0a3c72` is on it.
5. Items 4 and 6 of handoff 6 still stand: the jit install for `@/issue/15f56b64`, and `@/issue/581481c0` on the owner's timing.

## Traps

- The falsified readings of this session: the not-run fast-tier failure was neither a suite budget nor token starvation nor lock contention. It is a nextest scheduler defect, shown on a three-test reproduction recorded on `@/issue/959ab809`. A wrapper cannot keep a token wait out of nextest's test timer.
- In a worktree the tracker store can be newer than the tree; merge `main` before reading a reference fault there.
- A session command hook refuses any command line that contains a full-command-line process match (the `-f` option of the process grep and kill tools), also when the line is no wait loop and when the text is only quoted. Use `ps` with a process ID, and write such text with a file tool.
- A Codex dispatch from a directory outside a git repository needs `--skip-git-repo-check`.
- Ignore lines removed by a landing leave formerly ignored files visible as untracked in every worktree; `benchmarks/expected/` was the case here.

## Friction log of 2026-11-17

| Refusal with no defect in the change | Count | Cause | Remedy |
|---|---:|---|---|
| Fast-tier run ends with tests not run | 7 | nextest 0.9.133 scheduler | host upgraded to 0.9.152 |
| Tests killed at 15 s while waiting for a pool token | 1 run of 1005 s | timer includes the token wait | `@/issue/5b3313b0`, `@/issue/880dfe05` |
| Tree limit refuses a merge of `main` | 1, four branches affected | limit judged against the branch parent | `@/issue/ab0a3c72` |
| Reference faults from removed or branch-only paths in issue records | 68, 13, 4, 3, 2, 2 | no form for a removed path; local branches resolved prose | `@/issue/83ca8ca5` |
| Planned path under `dev/` refused in an open issue | 1 | `dev/` outside the planned exception | open item on `@/issue/83ca8ca5` |
| Command hook reads a process listing as a wait loop | 6 | hook pattern | owner's settings |
| Codex exits outside a git directory | 2 | missing flag | skill note added |

## Open questions for the owner

- Whether `origin/main` of the code repository is rolled back to `693c4c659`.
- The time of the next benchmark window.
- Who pushes the tracker now that no steward session is open.
- From handoff 6: `@/issue/581481c0`, declared inputs for the `code-review` gate, `@/issue/41517289`.

## References

- Charter: `dev/research/2caf738d-charter.md`.
- Build-loop report: `findings.md` in the build-loop directory of the gf2 data directory.
- Landing flow: `dev/index.md`.

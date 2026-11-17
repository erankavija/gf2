# Handoff: Technical debt assessment remediation (2026-06-30) (b4b4b9ee), session 9, CI friction line

**Date:** 2026-11-17
**Prior handoffs:** `handoff-8.md`, `handoff-7.md`, `handoff-6.md`; the tracker-workflow line in `dev/active/6ba9be17-tracker-repository/handoff-5.md`; steward `dev/active/2caf738d-1-0/handoff-6.md`. Their traps still bind unless resolved below.

## Current state

- This lead (`agent:gf2-d5`) worked under the project steward and was the only lead. On the owner's order, removing CI friction is the project's only active work. The CI work moves to a fresh lead at this handoff.
- Landed and done this session: `a9ddca84` (merge `b631f079d`) and `121f55fb` (merge `8a948f32f`).
- Item B of the brief is done: the records of `66fefd9e` and `506f76d4` are reworded, and a fresh clone of `origin` reported 0 reference faults against them.
- Leases: `agent:gf2-d5` holds finite leases on the issues the table names. Each expires about 4 h after it was taken, the first at about 22:39 local. The new lead claims each issue it takes, and this lead's leases are then released, as the final report states.
- Worktrees: `.agents/worktrees/agent-<id>` for `ab0a3c72`, `99fe2731`, `a553ba82`, `83ca8ca5`, `1be3446b`, `5b3313b0` and `b4b4b9ee` (this handoff). `agent-a9ddca84` and `agent-121f55fb` hold landed branches. Reclaim them with the lead skill's reclaim script when no build runs.
- `880dfe05`'s commits are on the branch `pool-token-return` of the owner's dotfiles repository `~/.dotfiles`. The next lead works in its own worktree of that branch, for example `git -C ~/.dotfiles worktree add ~/.local/share/gf2/dotfiles-pool pool-token-return`, and never edits `~/.dotfiles/bin` directly: those files are live for every cargo run on the host.

## Vendor per open branch

Review goes to the vendor that did not write the change.

| Branch | Written by | Reviewed so far by |
|---|---|---|
| `worktree-agent-ab0a3c72` | Claude Sonnet 5.5 | code-review gate (Codex), running |
| dotfiles `pool-token-return` | Claude Opus 5.5 | Codex gpt-6.1-sol (FAIL at `59cc348`); `6d774af` not reviewed |
| `worktree-agent-99fe2731` | Codex gpt-6-luna | code-review gate (Codex), running; needs a Claude review |
| `worktree-agent-a553ba82` | Claude Sonnet 5.5 | code-review gate (Codex), running |
| `worktree-agent-83ca8ca5` | Codex gpt-6.1-sol (three rounds), lead fixes | Claude Opus 5.5 advisory review (two findings, fixed at `82848fce4`); the commit-path addition `6a4962de9` is not reviewed |
| `worktree-agent-1be3446b` | Codex gpt-6.1-sol | Claude Opus 5.5 advisory review PASS (one minor finding, fixed at `56612494f`) |
| `worktree-agent-d1eba151` | earlier leads (see its record) | code-review gate FAIL, 2026-11-15 |
| `worktree-agent-b4b4b9ee` | this lead (handoff only) | none needed beyond the landing check |

## Commands as this lead ran them

Run jit from the primary checkout `/home/vkaskivuo/Projects/gf2` directly, or from a worktree through `scripts/tracker-env`. Set the lease holder explicitly: `export JIT_AGENT_ID=agent:<lead>`.

- Claim and create a worktree: `jit claim acquire <id> --ttl 14400 --agent-id agent:<lead>`, `jit issue update <id> --state in_progress --assignee agent:<lead>`, then from the primary checkout `~/.claude/skills/jit-execution-lead/scripts/dispatch-worker-worktree.sh <id>`. That script seeds the build cache and creates `.agents/worktrees/agent-<id>` on `worktree-agent-<id>`. Any equivalent `git worktree add` works, but the cache must be seeded before a gated cargo-ci.
- Gates, from the branch's worktree: `scripts/tracker-env jit gate evaluate <id> cargo-ci`, then `scripts/tracker-env jit gate evaluate <id> code-review`. For several issues on one tip, `scripts/tracker-env jit gate evaluate-many cargo-ci <id1> <id2>`. Status: `jit gate status-all <id>`; findings of a failed review: `jit gate status <id> code-review --all --status failed --json`.
- Reference check after every issue edit, in the primary checkout: `python3 scripts/check-references.py`. From a worktree with the store: `scripts/tracker-env python3 -B scripts/check-references.py`, after merging `main` into the branch.
- Issue edits: `jit issue update <id> --append-description-file <file>`, or `--description-file <file>` to replace the description.
- Landing, as run for `a9ddca84` and `121f55fb`, from the primary checkout on `main`, after the steward's go:
  1. `scripts/check-landing <id> <tip>`
  2. `git merge --no-ff -m "chore(jit:<id>): merge <summary>" <tip>`
  3. merged-tree step: `git diff --quiet <tip> main` when the tip contains `main`; otherwise rerun the issue's command gates at `main` (for a docs issue `./contrib/gates/docs-mechanical.py`; for cargo-ci `./scripts/cargo-ci.sh`)
  4. `scripts/tracker-snapshot`
  5. `jit issue update <id> --state done` (moves to `gated`)
  6. `jit gate evaluate <id> landed`
  7. `scripts/tracker-snapshot`
  8. `jit claim release <id>`
  Do not push; the steward pushes the tracker.
- Codex workers: `codex exec --ephemeral -s workspace-write -C <worktree> -m gpt-6.1-sol -c model_reasoning_effort="high" -o <out.txt> - < <brief.md>`. Add `--skip-git-repo-check` when `-C` is not a git repository. Codex cannot commit: the lead commits its diff.

## First acts for the next lead

1. Claim the issues you take (`jit claim acquire <id> --ttl 14400 --agent-id agent:<lead>`); this lead's leases are released at handoff.
2. Review `worktree-agent-99fe2731-pair` at `68b798435` (written by Claude), add its dry check, and request its landing.
3. `ab0a3c72`: its code-review failed (row 1); fix and land it first.

## Priority order and state (steward, 2026-11-17)

| # | Issue | Branch tip | Gates | Next |
|---|---|---|---|---|
| 1 | `ab0a3c72` remove the tree limit (D-15), critical | `38238990a` (main `5250b2e6f` merged) | cargo-ci passed (`BUSY_HOST_OVERRIDE=1`, nextest 0.9.133); code-review (Codex) FAIL: (1) `merged_paths` looks up HEAD unconditionally and so rejects an initial commit; (2) the store's invariant was not changed at review entry, a miss of this lead against the landing order for a store-sourced projection; (3) the REQ-03 record was missing, now recorded on the issue | Fix (1) with a self-test; merge `main`; change the store's `committed-evidence-budget` statement to the branch's AGENTS.md text (ends "`scripts/check-tracked-budget.py` enforces this and the file and commit limits, which only fall.") with `jit` in the primary checkout, then `scripts/tracker-snapshot`; rerun cargo-ci and code-review; request landing and merge promptly. Its merged-tree cargo-ci on 0.9.152 can close `959ab809`. It unblocks every old branch's `git merge main`. Written by Claude, so a Codex review is cross-vendor. |
| 2 | `880dfe05` token pool (lever 1), high | dotfiles `pool-token-return`: `59cc348`, `6d774af` | none in gf2; review recorded on the issue | Rework the three open Codex findings recorded on the issue (P1 guardian misses an early runner SIGKILL; P2 token loss between ledger truncation and FIFO write; P2 grandchildren survive guardian death). Then cross-vendor review of `d7a4b5f..<tip>`, deploy, kill test, lift criteria (below). Worker so far: Claude Opus 5.5; reviewer Codex. |
| 3 | `959ab809` not-run tests | on main | cargo-ci passed earlier; code-review, landed pending | The cause is identified and recorded on the issue: a nextest grouped-scheduler defect, fixed in 0.9.151. Verified against nextest's changelog entry for 0.9.151 (2026-11-02): PR 3697, the test-group start fix, and PR 3585, overrides in an inheritance chain. Also verified against future-queue issue 603. The steward upgraded the host to cargo-nextest 0.9.152 (26ebeda79) at 20:50 local, with 0.9.133 kept as a backup. The probe recorded on the issue reproduced the defect in 5 of 5 runs on 0.9.133 and passed in 5 of 5 on 0.9.152. Closing condition: one full cargo-ci on `main` under 0.9.152 that runs every gpu-serial test. Open: the version-floor proposal on the record. |
| 4 | `99fe2731` lever 2 + `a553ba82` lever 5 | upper head `4f50adf08` (lever 5 `5701e5c4d` on lever 2 `13d03ba9a`, main `d09b7f426` merged) | cargo-ci passed for both at `4f50adf08` (`BUSY_HOST_OVERRIDE=1`, nextest 0.9.133). code-review (Codex) failed for both: REQ-02 evidence was absent (now recorded for lever 5; lever 2's same-commit comparison is still owed, with the command on its record), and REQ-03 waits for a quiet-host window | Run lever 2's REQ-02 comparison and record it. Ask the steward whether the pair lands before its REQ-03 window line or after it. Write the window line (below). Rerun code-review after merging main. |
| 5 | `5b3313b0` nextest profile split, high | worktree at `5250b2e6f`, no commit | none run | Ready to dispatch now that nextest 0.9.152 is installed; a `budget` profile inheriting `ci` needs 0.9.151's inheritance fix. The item-5 assessment is on the issue. |
| 6 | `83ca8ca5` reference checker | `6a4962de9` | cargo-ci failed at `7d9e66357` (959ab809 not-run, not this change); code-review not run; cross-vendor Claude review passed after fixes | Rerun cargo-ci and code-review at the tip. After landing rewrite `411e7267`'s two `benchmarks/expected` citations to `b631f079d:benchmarks/expected` and confirm zero faults by the tracker-env run and in a fresh clone. |
| 7 | `915f1468` Poisson arrival test, high | none | design-first | The design by Claude Opus 5.5 is `dev/active/b4b4b9ee-tech-debt-2026-06-30/915f1468-design.md`, on this handoff's branch, linked pinned. Its five open choices are on the issue. It has not been reviewed: a Codex review comes next, then the steward. Re-link the design unpinned once this branch lands. Owner-confirmed bound: runnable pool-client threads at most $24 + C$, $C$ the active cargo clients per sample; report $\max(\text{runnable} - (24 + C))$. |
| 8 | `8dd33004` lever 3, `51be200c` scalar lane, `8e7c96e3` tuning builds | none | none | `8dd33004` has the steward's go; it lands after the 2+5 landing. The other two wait for `a3e4caa2` and the 2+5 landing (dependencies set). |
| 9 | `35dc66f6` lever 4 | none | none | Held (recorded on the issue) until the closed lead's baked-cfg retirement work decides whether anything is left. |
| — | `d1eba151`, `1be3446b` | `366f49ac7`; `56612494f` | `1be3446b`: none run; cross-vendor Claude review PASS | Parked by the owner's order. `d1eba151` goes after `83ca8ca5` (same file). |

Landing order (steward): `ab0a3c72`, then `99fe2731` + `a553ba82`, then `83ca8ca5`, then `5b3313b0`. One at a time; message the steward before each merged-tree step and wait for the go.

## Lever 1 deploy, kill test and lift

- Deploy, after a passing review: merge `pool-token-return` into dotfiles `master`. The shim and runner then change for new runs at once. Next, kill the daemon while no client holds the lease; the next cargo run starts the new daemon. Tell the steward before and after. With the other leads closed, the moment can be immediate.
- Kill test (put it in the review): SIGKILL a `cargo-pool-run` and a `rustc` that hold tokens. The idle count must return to 24 without waiting for a no-client refill.
- Lift criteria for two cargo workers per lead: the kill test passes, and one hour of the FIONREAD sampler shows an idle count of 24. REQ-06's working-day sample continues after the lift.
- Owner decisions (2026-11-17, in this lead's session): a run with a terminal on stdin skips the guardian and its own session. The guardian's cost, about 28 ms per test process (an indication at load 24), is accepted.

## Queued window line

The steward asked for one benchmark-window line of about 45 min on the 2+5 upper head: a cold and a warm `./scripts/cargo-ci.sh` pair for `99fe2731` REQ-03 and `a553ba82` REQ-03. A line reaches the window only from the primary checkout's `dev/scripts/bench-window/queue.tsv`, landed as a queue-only commit by a request to the steward. The queue file belongs to this line now. The line and its harness are on branch `worktree-agent-99fe2731-pair` at `68b798435` (worktree `.agents/worktrees/agent-99fe2731-pair`). The harness `dev/scripts/cargo-ci-pair.sh` runs a cold and a warm cargo-ci per commit in fresh worktrees, here main `d09b7f426` against the upper head `4f50adf08`, and writes under `.agents/campaign-evidence/99fe2731/`. Claude wrote it. Before it lands, the next lead (Codex) reviews it as one of its first acts and adds a dry check: a run with a stub in place of `./scripts/cargo-ci.sh`, or a `--dry-run` that prints the four planned invocations and paths. It lands by its own request to the steward, after which the line is on `main` for the next window. The pair `99fe2731` + `a553ba82` lands only after that window's run (steward: hard criteria read literally). The quiet baseline on `main` at `693c4c659` took 765 s cold (start load 24) and 118 s warm. No window is scheduled; the owner names the time.

## Step-overlap list for the owner (sent to the steward)

cargo-ci steps that repeat compilation or coverage another step already gives (build-loop findings, sections 3 and 6). For each, what it uniquely checks:

1. `baked-core`: RUSTFLAGS rebuilds the graph and reruns six unbaked targets. Only it runs the baked routing witnesses and drift tests. Under `35dc66f6` and the baked-cfg retirement.
2. `scalar-lane-*`: the full gf2-algebra and gf2-coding suites again. Only it runs them with no `simd` feature resolved, behind the guard against a dev-dependency re-enabling it. Under `51be200c`.
3. `tuning-*-no-default` / `codec-only`: cheap `cargo check`s of the codec-optional layouts. Little to gain.
4. `default-features-core-*` and `tuning-lifecycle-cargo`: another gf2-core configuration. Only they run every target under default features without simd, and the `dispatch_fallback` contract with no kernel route.
5. `doc`, `doctest`, `doc-coding` under `--release`: a release build nothing else uses. Under `a553ba82`.
6. The tuning, calibration and campaign-support nextest builds: separate graphs when their feature sets differ. Under `8e7c96e3`.

## Decisions and rules of this session

- Charter D-15 (owner): no tracked tree limit; `ab0a3c72` implements it.
- D-16 (owner): the gf2 code repository is never pushed, by anyone. Only the tracker is pushed, and only by the steward. Every worker brief says so.
- Approved by the steward: the `<commit>:<path>` form for a path removed from `main` in issue and archive prose. The commit must be an ancestor of HEAD and hold the path. The fault hint prints the spelling.
- Approved by the steward: under REQ-02 of `83ca8ca5` local branch heads play no part. A checkout reports what a fresh clone reports at the same tree and store. A plain run in a linked worktree checks no tracker prose; its note names the `scripts/tracker-env` form.
- `BUSY_HOST_OVERRIDE=1` was set in the environment of this session's cargo-ci and nextest gate runs by owner decision, for this session only. **It has expired.** The next session runs gates without it, unless the owner renews it. Gate records made under it, all on nextest 0.9.133, are noted in this table: `83ca8ca5` at `7d9e66357`, `ab0a3c72` at `38238990a`, `a553ba82` and `99fe2731` at `4f50adf08`.
- Three cargo workers may run at once, while no other lead runs cargo.
- Report to the steward every refusal by a hook, checker or gate that was not a real defect in the change under test: what refused, the message, and the time lost.
- Codex from a directory that is not a git repository needs `--skip-git-repo-check`. The codex-subagents skill now says so.
- The code-review gate's reviewer is Codex gpt-6.1-sol (`.jit/gates.toml`). For a Codex-implemented change this lead added an advisory Claude review, so that every change has a cross-vendor review.

## Friction log of this session

- 18:54: cargo-ci of `83ca8ca5` at `7d9e66357`, test step exit 100, "6629/6647 tests run … 18 tests were not run" (`959ab809`). One gate run lost, about 15 min.
- About 20:25: two Codex dispatches from a non-git scratch directory exited at once ("Not inside a trusted directory"). About 20 min lost; this lead's error.
- Reported by the steward: 20:11, another lead's cargo-ci of `506f76d4` at `fa69cda39`, five gf2-algebra `packed::bipedal3` tests killed at 15 s while waiting for tokens (`5b3313b0`, `880dfe05`); and seven not-run gate runs today (`959ab809`).
- The pre-commit hook refused merges of `main` into branches older than `93d6c6998` (tracked-budget tree limit): `9a1b24fc`-B, `7fbd1042`-a, `243d1160`-a, `4443de83`. `ab0a3c72` fixes it.

## Traps

- **A store newer than a worktree's tree faults citations of files main gained since.** Two `f970febd` faults came from a `83ca8ca5` branch that lacked `ea0612bf4`. Merge `main` before reading a tracker-env checker run.
- **The configured code-review gate is Codex.** A Codex-implemented change gets a same-vendor gate review; add an advisory review by the other vendor.
- **`jit dep add` refuses an edge that makes the epic's edge redundant.** Use `--reduce` when the new issue already sits under `b4b4b9ee` through another child.
- **`evaluate-many` runs the checker once per issue.** A stacked landing pays one cargo-ci per issue.
- **A worker's upstream citations need checking.** The `959ab809` investigation cited nextest's changelog and future-queue issue 603. This lead fetched both and confirmed them before recording them.
- Earlier traps still bind: commit subjects of 71 characters or fewer (one refusal today), zsh word splitting, kills by working directory, one landing on `main` at a time, cache seeding before a gated cargo-ci.

## Open questions for the steward

- The nextest upgrade to 0.9.151 or later (with the owner). It gates `959ab809` REQ-03 and `5b3313b0`.
- Whether cargo-ci states a minimum nextest version: proposed on `959ab809`.

## References

- Epic `b4b4b9ee`; `progress.json`; charter `dev/research/2caf738d-charter.md` (D-15, D-16); landing flow in `dev/index.md`.
- Build-loop findings: the `build-loop-2026-11-16` directory of the gf2 data directory.

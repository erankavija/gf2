# gf2 development directory

`dev/` holds gf2's developer documentation and development tooling; issue
documents live in the tracker, under [Issue documents](#issue-documents). An experiment's code,
protocol and configuration live at
[`experiments/<name>/`](../experiments/). Permanent documentation is indexed at
[`docs/index.md`](../docs/index.md), and [`AGENTS.md`](../AGENTS.md) is the
engineering contract for all of them.

The [eBCH OSD](../experiments/osd-ebch/README.md) and
[DVB-T2 AWGN](../experiments/dvb-t2-awgn/README.md) campaign crates live under
`experiments/`.

## Tracker checkout

The workflow rules are in the JIT workflow section of
[`AGENTS.md`](../AGENTS.md). In short:

- `.jit/` is the checkout of the tracker repository, ignored by the code
  repository. A fresh clone mounts it with `scripts/tracker-bootstrap <path-or-url>`.
  On a host with a mounted tracker, its home is `git -C .jit remote get-url origin`; a fresh clone on that host mounts it with `scripts/tracker-bootstrap "$(git -C <primary-checkout>/.jit remote get-url origin)"`.
- A linked worktree runs jit as `scripts/tracker-env jit ...` and finds the
  store's files under the primary checkout's `.jit/`. A gate run there records
  the caller's `JIT_AGENT_ID`, otherwise the holder of the issue's active
  lease, otherwise `agent:<worktree name>`.
- In the primary checkout jit records `JIT_AGENT_ID` when set, otherwise its
  configured agent. A change to an issue another agent leases is refused; the
  refusal names the holder. The holder reruns the command with `JIT_AGENT_ID`
  set to that name.
- jit limits each agent's indefinite leases by
  `[coordination] max_indefinite_leases_per_agent`, read from
  `.jit/config.toml`, which leaves it unset, so jit's default of two applies;
  `jit config show` prints the effective value. A lead
  holding more issues takes finite leases and extends each with
  `jit claim renew` before it expires; an indefinite lease needs a
  `jit claim heartbeat` within jit's claim stale threshold.
- Run skill scripts that require a local `.jit/` in the primary checkout.
- A code-repository document existing only on a branch is linked with
  `jit doc add --commit <branch-commit>` and re-linked unpinned when it lands.
  Issue prose and tracker Markdown documents name a path removed from `main`
  as `<commit>:<path>` with a commit on `main` that holds it, and the
  checker's fault prints that spelling.
- A branch lands by the [landing flow](#landing-flow). A code-producing issue
  carries the `landed` gate (`code-task` preset).
- Tracker changes are committed at will with `scripts/tracker-snapshot`.
  With `--push` it also pushes the store to its home;
  without it, it commits locally and `git -C .jit push origin main` sends the
  commits. Each snapshot commits the pending changes of every session sharing
  the store, and its `Jit-Agent` trailer names the agent that took it, when
  `JIT_AGENT_ID` is set.
  Under the store lock and before staging, the snapshot runs
  `scripts/check-references.py --scope tracker` against the invoking checkout.
  A fault in a file it would stage refuses the snapshot with the index
  unchanged and prints `<file>:<line>: <reference>`; a fault only in unchanged
  store files prints as a warning. `scripts/cargo-ci.sh` and the hosted job run
  `--scope repository`, so store text fails no branch's CI.

## Landing flow

A gate verdict counts for a commit under one counting rule, which
`scripts/landing_gates.py` implements for both landing checkers. A verdict of
an executed-command gate, judged by the run that executed the checker (the
origin of a reused verdict), counts for the commit that run records and, when
the gate declares inputs, for every commit at which `git diff` reports
nothing over the input roots less the exclusions. A difference that lies
only in blank lines and `//` line comments of Rust sources, doc comments
included, is no difference here or for the `verify-lean` inputs. A change to
a doc example or an intra-doc link is such a difference, so the `doctest` and
`doc` steps run for it with `CARGO_CI_STEPS` before the landing.

Both `cargo-ci` and `cargo-ci-all` check references in `dev/index.md`. An edit
to that file invalidates both verdicts.

A gate whose registry entry declares `reserved.counts_by = "issue-commits"`,
such as `code-review` or `doc-review`, also counts by patch identity. The
reviewed and candidate tips must have equally long sequences of non-merge
commits with scope
`jit:<short-id>`, in oldest-first topological order. At each position, the
commit is identical or has the same full message and the tree produced by
replaying the reviewed commit onto the candidate commit's parent without a
conflict. Git 2.40 or later provides the replay through
`git merge-tree --write-tree --merge-base`. A merge on the candidate's
first-parent path outside `main` ends the review when, in a file touched by
the issue's commits, its tree differs from `git merge-tree --write-tree` of
its parents or that mechanical merge conflicts. A manual gate counts by its
attestation and a built-in checker by its pass.

A queue commit carries the scope of the issue it serves. Adding or removing
such a commit changes that issue's commit count, so its earlier code review
no longer counts even when both CI verdicts still do.

A gate with `reserved.counts_for_descendants = true` accepts a pass for
every descendant of the reviewed commit. The research review enables
this rule even when later commits change the research. The verdict still
identifies the commit the reviewer inspected. A clean rebase can instead
qualify by issue patch identity. Campaign evidence remains subject to
@/inv/campaign-evidence independently of review reuse.

`scripts/tracker-env` pins a gate evaluation's recorded commit under
`refs/jit/pinned/<short-id>/<sha>`. `scripts/check-landing` also pins each
counting executed-command verdict's recorded commit and refuses a verdict
whose commit is missing. The refs are shared by all worktrees and keep the
commits and their ancestors available after a branch is rebased. Each landing
check sweeps the pins of issues in state `done` or `rejected`.

A branch catches up with `main` by rebasing. It follows these steps to land
alone or joins a batch.

1. The issue's gates other than `landed` pass at the branch tip, evaluated
   through `scripts/tracker-env` in the branch's worktree. An issue whose
   range changes a path `./scripts/verify-lean.sh --inputs` lists carries the
   `verify-lean` gate (`jit gate add <issue> verify-lean`) and evaluates it
   there. The gate checks that the listed inputs match the commit at the
   start and end of verification.
2. `scripts/check-landing <issue> <tip>` (from a linked worktree,
   `scripts/tracker-env scripts/check-landing <issue> <tip>`, since the script
   refuses a linked worktree without `JIT_DATA_DIR`) verifies that every verdict counts
   for the tip and refuses a merge of `main`: any merge the tip reaches and
   `main` does not, through any parent, with a non-first parent reachable
   from `main`. Reviews run concurrently and
   judge the issue's commits. It then judges the committed Lean extraction
   over the range from the merge base with `main` to the tip, as described
   below. A passing `verify-lean` verdict at the tip covers this check.
3. The tip merges into `main` with `git merge --no-ff`, under a
   `chore(jit:<id>): merge ...` subject.
4. The merged-tree step: the required executed-command gates hold for the tree
   on `main` after the merge. The step is met without a run when `cargo-ci`'s
   verdict at the tip counts for the merge commit, its declared inputs being
   identical at both commits. A merge tree equal to the gated tip's tree,
   which a `--no-ff` merge of a tip that contains `main` gives, is the common
   case. Otherwise, when `main` moved between gating and merging, `cargo-ci`
   reruns at `main` before the next step. Running the whole landing check at
   the merge commit is not this step: it refuses the gates that declare no
   inputs.
5. `scripts/tracker-snapshot` records the merge-time store.
6. The `landed` gate verifies that for each executed-command gate, `main`
   reaches a commit for which its verdict counts. It judges the committed
   Lean extraction over the update of `main` that brought the newest issue
   commit, from `main`'s local reflog: a batch's update ends at the
   integration tip. Without that reflog entry, the range ends at the newest
   recorded gate commit on `main`'s first-parent history that contains the
   newest issue commit, or else at the first commit in that history to
   contain it, and starts at the issue merge's first parent or, for a linear
   landing, the oldest issue commit's parent. The `verify-lean` verdict
   stands for the check when its commit and the range's end hold identical
   listed paths, as a `--no-ff` merge of a tip that contains `main` gives.
7. Once all required evidence is in and the integrated result is verified,
   run `jit issue update <id> --state done` to release eligible dependents.
   Leave the issue open while evidence is outstanding.
8. `scripts/tracker-env scripts/sweep-verdict-pins` removes the pins of
   terminal issues. Open issues retain their pins.
9. `scripts/tracker-snapshot` records the verdict and current issue state.

Both landing checkers judge extraction once all verdicts except possibly
`verify-lean` count. A refusal of `verify-lean` still blocks landing even
when the extraction passes. A required `verify-lean` gate needs a passing
latest run and a passing run that executed the checker. It declares no
static inputs, so its verdict counts only for the recorded commit under
the gate counting rule.

The checkers require the checkout's HEAD and working tree to match
the range's last commit at the Cargo configuration among the paths
`./scripts/verify-lean.sh --inputs` lists before deciding whether any input
changed. The list includes the source trees and build scripts of the
extracted crates and their non-development path dependencies, Cargo's
manifests and configuration, the check scripts, and `proofs/`. It omits crate
`tests/`, `benches/`, and `examples/` trees. The files that derive the list are
in it, so a commit whose listed paths match lists the same paths.

When the range changes a listed path, a checker reuses a passing
`verify-lean` verdict for extraction if the commit where the checker ran
matches the range's last commit at every listed path. It names that commit.
If the inputs differ, the issue lacks the gate, or a run failed or is
missing on this machine, the checker requires the checkout to match the
range's last commit at every listed path and runs `./scripts/verify-lean.sh`
there. The check fails for stale extraction, a missing Lean tool, or a
repository file in Cargo's dep-info outside the listed paths. The script
uses `LEAN_TOOLS_DIR` when set,
then checks the current checkout's `target/lean-tools` for the tools before
falling back to that directory in the primary checkout. A linked worktree
without local Lake packages links the primary checkout's packages when the
manifest and Lean toolchain match. Lake writes any package build outputs
through the link. A range that changes no input runs no Lean tool. After Charon
regenerates the LLBC, the check skips Aeneas and Lake when the LLBC, proof
files, check scripts, and tool inputs match the last passing check in that
checkout.

A batch lands several branches behind one build, and its lead chooses its
size. An integration branch starts at `main` and merges each branch with
`git merge --no-ff` under that issue's `chore(jit:<id>): merge ...`
subject, with no file of an issue resolved by hand. Each issue's gates are
evaluated at the integration tip: `cargo-ci` executes once and counts for the
other issues through its declared inputs, and a review counts by the issue's
commits. When `scripts/check-landing <issue> <integration-tip>` passes for
every issue and `main` has not moved, `main` fast-forwards to the
integration tip in one update, so its tip always holds a gated tree; the
merge commits below the tip are gated through it. In step 6 every issue in
the batch uses the recorded integration tip as the range's end. The reflog
entry for the fast-forward supplies pre-batch `main` as its start. Steps 5
to 9 follow for each issue. A batch whose build fails lands its failing
issue alone and batches the rest.

A store-sourced projection, such as the invariant list in `AGENTS.md`
rendered from `.jit/invariants.toml`, lands in this order: the tracked copy
changes on the branch; when the branch enters review, the store entry changes
and `scripts/tracker-snapshot` records it; the merge follows promptly. Between
the store edit and the merge, the documentation check and repository
validation in the primary checkout read `main`'s copy as stale, and nobody
repairs it there in that window, with `jit validate --fix` or otherwise.

The snapshot judges the store against the checkout it runs from. An entry that
names a file its branch adds takes the same order, with the store edit and
`scripts/tracker-snapshot` run from the branch's worktree, where the file
exists; run from the primary checkout before the merge, the snapshot refuses
it. The stale window is the same, from the store edit to the merge.

## Portable x86 check

The epic CI step `i686-core-check` checks the default features of `gf2-core`
on 32-bit x86, where the SIMD kernel crate uses portable dispatch. Before
running this tier, install the target for the repository toolchain with
`rustup target add i686-unknown-linux-gnu` from the checkout.

## Test budgets

Task-level `scripts/cargo-ci.sh` runs nextest's `ci` profile, which reports slow
fast-tier tests without killing them. `scripts/test-budgets-gate.sh` runs the
nextest steps of `scripts/cargo-ci.sh --all` with `CARGO_CI_BUDGET=1`, selecting
`budget`: a default fifteen-second per-test kill and a sixty-second suite
limit per invocation, with the configured per-binary exceptions. The budgets
assume a quiet host, which the caller arranges. The `gpu-serial` group and
thread reservations apply in both profiles.

## No-regression guard

For work covered by [D-72](../.jit/docs/2caf738d-release-1-0/charter.md),
compare the integrated production change with the baseline before its first
change. Select affected workloads and the fixed sample once. Reuse that
selection across the contributing issues. Keep earlier observations and
unexplained changes visible. Test instrumentation or symbol churn alone
does not expand the workload. Investigate a counter anomaly further when
it can change a timing decision.

The D-37 guard runs three tracked tools with the same `--driver` throughout.
The default is `gfpn-compare`. For `elimination_perfstat`, every mode in a
unit list must exist in both arms' witness.

```sh
python3 dev/scripts/d37_build.py --driver DRIVER BASE TIP ARMS --asm-compare SCRIPT
python3 dev/scripts/d37_count.py --driver DRIVER ARMS UNITS COUNTS --cpu CPU [--check-null-spread] [--fill-missing-faults]
python3 dev/scripts/d37_timed.py --driver DRIVER ARMS SAMPLE TIMED --counts COUNTS
```

- `dev/scripts/d37_build.py` builds both arms from one private checkout and one
  target directory at `align-all-functions` 6 and 7, and runs the external
  assembly comparison on those binaries. Both arms take one harness revision:
  the committed HEAD of the checkout that holds the script, or TIP for
  `elimination_perfstat`. Each arm keeps its revision's library sources,
  library manifests and `Cargo.lock`. The harness supplies the witnesses,
  including both experiment crates for `gfpn-compare`, the `bench_seed` input
  generator for dense and `gfpn-compare`, and the DVB-T2 preset for dense.
  The only library adaptations in the recorded trees are those of
  `dev/scripts/d37_compat.py` for the two baselines of @/issue/73dbe96e.
  Every arm builds without `test-support`. On both revisions the
  tool replaces that feature by `bench-seed` in the manifests of `gf2-core`, `gf2-coding` and
  `gfpn-compare` and, where the revision lacks `bench-seed`, adds the feature
  and gates the input generator with it. A build in which Cargo still resolves
  `test-support` for a unit of one of these crates is refused. The build
  record holds the revisions, the harness revision, the Git tree of each arm
  before these edits, flags, digests, resolved features of these
  crates for each arm and the comparison script's path and SHA-256 (D-58). It
  is written before the comparison and gains `comparison_status` after it; the
  count and timed passes refuse arms whose record lacks that member. The same
  build command on such a directory builds nothing: it checks the driver,
  revisions, harness, inputs and witness digests against the record, runs only the
  comparison and records the script then given. SCRIPT lies in a git work tree;
  the tool refuses any other location before it builds.
- `dev/scripts/d37_count.py` counts every unit on the arms' alignment-6 build.
  With `--check-null-spread`, a baseline null spread above the D-37
  bound marks the instruction count `noisy` and requires native timing.
  Core-set units inherit their one-core twin’s instruction verdict (D-44, D-65). Each budget
  records its own paired page faults on both layouts. The worse layout determines the fault verdict. Either layout
  flags instability when an arm averages at least 100 faults per call and its
  spread exceeds 1%.
  For `gfpn-compare`, each unit tries the journal's `windows_ms` pairs in
  order. The first pair with more calls at the long endpoint on every arm,
  requested null, repetition and layout wins. A non-increasing call count
  discards the entire candidate and restarts the unit at the next
  pair. Keep stderr for the rejected readings. Deltas and verdicts play no
  part in selection. An execution metadata mismatch or exhaustion of the
  windows stops the pass without accepting the unit.
- `dev/scripts/d37_timed.py` times, on a quiet host the caller arranges, the fixed
  sample, every instruction rise whose larger relative delta at the two D-61
  argument lengths is at least 0.1 % (D-68), every noisy count, and every
  rise or instability on either fault layout. A smaller rise keeps its
  recorded verdict and deltas and is not timed. Resuming includes noisy nulls from
  prior count records and reuses their exact counts and completed timings.
  A reading of 1.05 or more is repeated once when a round deviates by more
  than 5 % from its arm's median (D-43) or an arm is bimodal (D-60), and the
  repeat is final. The run ends with a list of every block and recorded loss
  with both ratios. `--dry` rehearses the run under a
  separate output name and measures nothing citable.

The regression guard builds `gfpn-compare` with
`--offgrid experiments/gfpn-compare/offgrid-guard.json`.

For `gfpn-compare` and `--driver dense`, build from the checkout containing
the committed guard harness. Dense builds use the parallel feature. Leave
`GF2_DENSE_COMPARE_GF256` unset. Supply dense units and the fixed sample as TSV with the columns printed by `d37_count.py --help`. The arguments
column holds one `--dense-cell OP FIELD N --seed S` or one literal anchored
Criterion selector such as `--test ^gemm/Fp_251/Fp_251/256$`. Use `-` for an
absent second seed.
The GEMM witness lists its field registrations and seeds with
`--d37 describe --list`.

Run the dense count command with `--preflight-only` to verify the selections
separately. Reuse its output directory for counting with
`--check-null-spread`. Preflight checks both alignments and records each
singular inversion at the alignment-6 one-core baseline. Only status 3 there
advances the seed by one. Every other run uses the first accepted seed.
The zero-call reading includes process startup, fixture generation and
teardown. The short-to-long counter slope includes the in-place operand clone
and result drop. The timer excludes fixture generation
and operand clones; the `timed_scope` of each sample states what it covers.
Both timed arms use the same call count for a unit, calibrated from the
baseline long batch after its first call.

The witness's per-call count depends on the byte lengths of its argument
strings through allocator state set before the timed loop. Charter D-61
refines the D-37 and D-42 counts.

- Both arms and every null run with argument vectors of equal byte length,
  through fixed-length views in the system temporary directory, in one
  environment and working directory, and each reading records all three.
- The count pass counts tip against base at two lengths, with every path 16
  bytes longer at the second length. A unit is a rise if either delta exceeds
  the bound, a fall if both deltas are falls beyond the bound, and within
  otherwise. The record reports both deltas and identifies the larger relative
  delta. It flags a unit as layout-sensitive when the two base counts differ
  by more than the bound. The flag is informational.
- The timed pass records both final ratios and judges the smaller one by
  [D-75](../.jit/docs/2caf738d-release-1-0/charter.md): `block` from 1.05,
  `recorded-loss` above 1.01, `pass` otherwise. The result file holds the
  verdict and both ratios of every unit. The report of the run states for each
  recorded loss its issue or "accepted".
- The count verdict and the page faults select units for timing and
  decide nothing in the timed pass. Timed results state the count verdict and
  the fault instability.

Resume counts with the same arguments to reuse recorded evidence. The
original header must match, including the ordered windows where applicable.
Accepted records remain intact. An interrupted unit without a record starts
at the first window. Use a separate journal for a changed configuration.

The tools recover fault layouts from the raw pairs in historical count logs
when available. They report `fault_evidence: "incomplete"` with the missing
layout names when evidence is absent, and the timed pass refuses such a
count log. Add `--fill-missing-faults` to an existing non-dense count pass to
collect missing padded pairs for units with recorded short pairs. A
`gfpn-compare` fill requires one declared window across all retained pairs
and the same environment and working directory. The supplement appends the
measured pairs and their exec records to the count log. A
non-dense timed pass can resume from an append-only count log and reuse its
recorded timings when the selection grows.

`--calling-thread main|pool-worker` selects the thread that makes the measured
calls of a count or timed run. The dense witnesses call from the main thread by
default and take `--from-pool` for a pool worker. `gfpn-compare` calls from a
worker of the pool that `--workers` builds by default and, without `--workers`,
from the main thread. `elimination_perfstat` links no thread pool and calls from
the main thread only. Unit names are the same in both contexts, so each context
has its own count and timed directories. Every timed sample and reading states
its `calling_thread`, and those of `elimination_perfstat` give the reason in
`calling_thread_reason`; a log without the field used the driver's default.

Every output directory lies outside the tracked tree, and each run log opens
with the arm digests, resolved features of the checked crates, calling
thread, configuration and host. The tools make no new count or timed
reading on arms whose build record lacks a checked crate's features or states
`test-support`. An existing log on such arms can be decided again from its
recorded evidence; the timed results state `unrecorded` for the features or
calling thread its header lacks, with a warning. The self-test is a
`cargo-ci.sh --all` step. Check the release witnesses with `python3
dev/scripts/d37.test.py --dense-release SOURCE [SOURCE]`. Supply a retained
dense arm's alignment directory or the Cargo JSON log of a focused release
build. The check digests the result of every kind of `fieldmatrix_dense` guard
cell and fails if two sources differ. It tolerates wrong results only from the
triangular inverses of a base arm built at `FAULTY_INVERSE_BASE`, the revision
the script names.

The timed pass appends sample timestamps to the run log.

A pass that starts on copied scripts before a tool change lands finishes on
the copies. A pass that starts after the change lands uses the tracked tools.

## Script self-tests

The self-test of a script is `<script>.test.py` or `<script>.test.sh` beside the
script. It has its own `cargo-ci.sh` step unless a Rust test runs it. Suites that a
discovery runner collects from a directory are `test_*.py`.

## Cargo CI cache

When `scripts/cargo-ci.sh` finds `sccache` and no `RUSTC_WRAPPER` is set, it
checks that it can reach or start the sccache server (`sccache --show-stats`)
before running steps; when it cannot, the run continues without the cache and
says so in one line. Set `CARGO_CI_NO_SCCACHE=1` to skip that check and run
without the cache, for example where a sandbox prevents starting the server.
The run then loses compile caching across runs and worktrees; correctness is
unaffected.

## Issue documents

Each issue owns one document directory in the tracker,
`.jit/docs/<short-id>-<slug>/`, per `@/inv/document-placement`. The slug is
given when the issue is created (`jit issue create --slug`) and never changes.
Every file in the directory is one of the issue's documents; `jit doc add`
links only documents elsewhere. `jit doc dir <id>` prints the directory:

```bash
mkdir -p "$(jit doc dir <issue-id>)"
```

`scripts/tracker-snapshot` commits the directory with the rest of the store.

## Operational directories

Place material by the first column. The last column names code that reads or
writes the directory.

| Material | Directory | Readers and writers |
|---|---|---|
| `sim_runner` campaign definitions | `campaigns/` | `crates/gf2-coding/src/bin/sim_runner.rs`, `crates/gf2-coding/tests/grand_phase1_smoke.rs` |
| Reference curves, their comparison scripts, complete tuning profiles | `reference_data/` | `crates/gf2-coding/tests/ebch_128_64_reference.rs`, `crates/gf2-algebra/tests/tuning_repository_envelopes.rs`, `dev/tools/tuning-profile-compose/src/main.rs`, `dev/scripts/gen_fig7_report.sh` |
| Standalone prototype crates | `research/` | `crates/gf2-kernels-simd/Cargo.toml` (dev-dependency), `.jit/gates.toml`, `experiments/permanent-benchmarks/scripts/permanent-repro.sh` |
| Benchmark pin wrapper, campaign launchers | `scripts/` | `scripts/cargo-ci.sh`, [`AGENTS.md`](../AGENTS.md) |
| Tuning-campaign crates | `tools/` | Root `Cargo.toml` (workspace member), dev-dependency of `crates/gf2-core` and `crates/gf2-algebra`, `scripts/cargo-ci.sh` step `tuning-composer` |

Harness output is written below the gitignored `target/` directory.
 
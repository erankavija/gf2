# AFF3CT LDPC comparisons

The harness for @/issue/55c3e433 compares forced single-frame gf2, independently
pinned pre-change gf2, tuned gf2 and AFF3CT 4.7.0 flooding f32 NMS. Workers
reuse decoders and repeat the declared input prefix. gf2 reports direct
per-frame iteration counts after timing. AFF3CT replays that prefix on its
counting prototype, checks equality with the timed clone's decisions and
reports replay-derived counts.

The arms use the canonical request, result, window and schema definitions from
`tuning-campaign-support`. Steady-state cells require warm cache state. Requests
in the validation position run one untimed dispatch and return no timing windows.

Set `GF2_LDPC_INPUT_ROOT` to an absolute artifact directory containing `bundles/`
and `quality/`. Bundles use the names in [arms.json](arms.json); each contains
a manifest, an AList, codewords and little-endian f32 LLRs. Quality filenames
combine the catalogue's quality name and code key. The harness verifies bundle
digests and compares decoded frame errors with prepared quality. The frozen
input identities are configuration in [families/](families/); input bytes and
prepared quality stay outside the tracked tree.

Build records, materialized plans, campaign stages, ledgers, summaries and
freeze derivations live under the repository's `target/` directory. Python
tools resolve the repository with Git from their installed location; the
working directory does not affect the default output. Each build record names
its own source worktree and executable digest. Build an unchanged arm in its
unchanged worktree, each patched arm in its separately patched worktree, and
the candidate in its candidate worktree. The two scalar patches are in
[patches/](patches/). A build record never substitutes another executable when
its pinned bytes are absent.

From a worktree root, build and record an arm without measuring:

```sh
export CARGO_NET_OFFLINE=true
python3 experiments/aff3ct-ldpc-gaps/record-gf2-arms-build.py --arm gf2-batch-tuned
```

The AFF3CT adapter is an independent nested workspace. Follow the
[AFF3CT build instructions](../../docs/how-to/reproduce-performance-evidence.md#build-aff3ct)
to set `GF2_AFF3CT_ROOT` and build its static libraries. Use the same recorder
with `--arm aff3ct-flooding-nms-f32-iterations`. Ordinary
workspace builds and tests need no AFF3CT installation.

The adapter's second executable, `aff3ct-fast-bench`, times one AFF3CT decoder
outside the campaign lifecycle. It takes a bundle directory, the code name,
`<schedule>:<rule>:<cap>`, `none` or `INTER` for inter-frame SIMD, the
precision, the worker, batch and call counts, and `pinned` (worker `i` on the
`i`-th CPU in an order that lists one CPU of every physical core before any
SMT sibling) or `unpinned`. It prints one JSON line with every timed call of
every worker, the median over workers of each worker's median call, and the
decoder's observed C++ type, wave, factor, offset and quantizer.

Each worker has an equal share of the bundle's frames. The two warm-up calls take
its first two batches, and the timed calls cycle through the others. A share of
at most two batches serves both. The frames of a call follow
from the bundle's size, the cell, the worker and the call index, so all decoders
of a cell decode the same ones. A run is refused where a share holds no whole
batch, or at batch 1 a single frame. With $P$ physical cores and $T$ logical
CPUs the grid needs $\max(32P, 16T)$ frames per code, 384 for 12 cores with 24
CPUs and 128 for four indication CPUs.

`write-bundle` writes keyed timing frames into a new directory outside the
repository. The directories take the names in
[arms.json](arms.json), and `GF2_LDPC_BUNDLES` names their parent:

```sh
cargo run --release -p aff3ct-ldpc-gaps --bin write-bundle -- \
  dvb-t2-r12 384 1.8 1 "$GF2_LDPC_BUNDLES/dvb-t2-r12-waterfall"
cargo run --release -p aff3ct-ldpc-gaps --bin write-bundle -- \
  nr-bg1-r12 384 2.0 1 "$GF2_LDPC_BUNDLES/nr-bg1-z384-mother"
```

Its arguments are the code, the number of frames, $E_b/N_0$ in dB, the seed and
the directory. The manifest records them, with $E_s/N_0$ in place of
$E_b/N_0$, and the digests of the files.

AFF3CT's own factory in the linked archive constructs the decoder, and the
adapter refuses one whose C++ type differs from the selected schedule, rule and
precision. The inter-frame flooding and vertical-layered decoders and the
inter-frame AMS rules exist only in an archive built with aligned `new`.
[selection.rs](aff3ct/src/selection.rs) holds the inventory of AFF3CT
configurations: every schedule, SIMD mode, precision, update rule and cap the
comparison considers. `Selection::validate` states why a configuration is left
out, and refuses it before any AFF3CT constructor runs.
`aff3ct-fast-bench --candidates CODE BATCH` lists them for one cell, one per
line, with a reason after the tab for each excluded one. The adapter's tests
decode through every runnable configuration of the same inventory.

A fixed-point precision names its quantizer scale, the number of quanta per
LLR: `i8q4` rounds `4 * LLR` and saturates at 31, `i16q64` at 8191. The
inventory holds one scale per precision, and in i8 a second one where that
configuration makes fewer frame errors with it on the recorded bundle.
`aff3ct-fast-bench --errors BUNDLE CODE KIND SIMD PRECISION` decodes the bundle
once at any scale, untimed on one worker, and names the erroneous frames. This
count depends on neither batch, worker count nor pinning, so a timed AFF3CT run
carries none.

`gf2-fast-bench` takes the same arguments for a gf2 arm, with input precision
`f32`, and has the same `--candidates` listing. Its line also holds the frame
errors of the bundle, decoded untimed at the cell's batch and worker count,
because the library's default route may depend on both. A run with stated readings
makes no count. The arms are:

| Arm | Decoder | Code | Settings |
|---|---|---|---|
| `default auto` | `LdpcBatchDecoder::new` | standard's constructor | the library's |
| `auto-route auto` | `LdpcBatchDecoder`, route chosen by the library | AList edges with block description | explicit |
| `single none` | `LdpcBatchDecoder` held on the single-frame route | as above | explicit |
| `lanes none\|avx2` | `LdpcBatchDecoder` held on the inter-frame lanes | as above | explicit |
| `qc none\|avx2` | `QcDecoder`, one frame at a time | as above | explicit |
| `layered none\|avx2` | `LayeredDecoder` in i8, one frame at a time | as above | explicit |
| `raw-layered none\|avx2` | as `layered` | AList edges alone | explicit |

The explicit flooding settings are `NORMALIZATION` and `ITERATION_CAP` of
[src/fast.rs](src/fast.rs); the layered ones are the corpus code's
`LayeredConfig` and `LAYERED_ITERATION_CAP` of [src/batch.rs](src/batch.rs).
Standard constructors and block descriptions are used only after an exact
parity-check comparison with the bundle's AList. The `settings` of a JSON line
hold the check rule, the code's origin, whether the arm is the library's default
configuration and, per worker and distinct wave of the batch, the executed route
beside the route of `default auto` at the same batch and worker count. The
routes are observed after timing by decoding one wave of each size.
Both executables share the argument parsing, call loop and JSON line of
`src/fast.rs`.

[quick-compare.sh](quick-compare.sh) builds both executables and runs the listed
configurations of both over both bundles and a fixed worker, batch and pinning
grid. Under `target/` it writes the raw lines and a table per code of frames per
second with bounds, information throughput, frame errors and executed gf2
routes. The table gives the ratio to the best AFF3CT configuration of the best
gf2 arm, of the public default and, over flooding decoders only, of the best
flooding arm. The raw lines name every excluded configuration with its reason,
and each cell of the table counts them by reason. For an indication, run
`QUICK_COMPARE_CALLS=2 bash experiments/aff3ct-ldpc-gaps/quick-compare.sh` with
the bundle and library paths set. A stated result passes `--window` on a quiet
host, which the caller arranges.

**Order.** A cell runs the configurations of both sides in one list, in
ascending order of a SHA-256 digest in lowercase hexadecimal. The digest is over
the ASCII text `CODE WORKERS BATCH PINNING SIDE KIND SIMD PRECISION`, the values
of the raw line separated by single spaces, without a line end. An example is
`nr-bg1-r12 12 8 pinned aff3ct flooding:ms:50 none f32`. Excluded and skipped
configurations are no part of the list. The order therefore differs between
cells and is the same in every repetition. `order` in a raw line gives the run's
place, counted from 0.

**Error counts.** Before the first timed run of a code, the script counts
AFF3CT's frame errors on the bundle once per configuration with `--errors`, and
every cell of the table shows that count. `quick-compare.sh --errors` makes the
counts alone, on the indication CPUs. A later run takes them from the raw files
in `QUICK_COMPARE_PRIOR` when they are of the same bundle, identified by the
digest of its LLRs. These files must come from the same executables, and from
the same host where bounds are read. Skipped and failed
entries show the count too. A configuration without one shows `missing`, with the
reason below the table. gf2's counts belong to their cell.

**Bounds.** Each run has bounds from the times of its distinct rounds. A round is
the n-th timed call of every worker, and its time is the median over the workers.
With one worker it is a single call. A disturbance of the whole host therefore
counts once. Rounds on the same batches count once, with the median of their
times, because the time depends on the frames. `first_frames` in a raw line names
the batch of every timed call. Rounds repeat once they exceed the batches of a
worker's share, so the bundle's size limits the bounds. The upper throughput
bound misses the median with a probability of at most 1/40,000, the lower one of
at most 1/100,000: with 100 rounds they take the 30th and the 29th time from
their end. With fewer than 16 rounds the upper bound is the fastest round, which
for thirteen rounds misses with probability $2^{-13}$. A lower bound needs 17
rounds and 100 timed calls per worker. The bounds assume independent rounds with
a common median. The timed calls start together and then run freely, so
neighbouring rounds can overlap. The table states the mean correlation of
neighbouring rounds per cell and side, and over all cells of a code. Independent
rounds give about $-1/n$ for $n$ rounds. Each bound holds on its own, and the
bounds of a table do not hold jointly. A ratio appears only where both arms have
at least 100 timed calls, the default of `QUICK_COMPARE_CALLS`.

**Throughput.** `frames/s` is the rate of the median call and ranks the arms.
`total` is the number of frames over the total timed time. Where the two name
different leaders of a side, a line below the cell says so.

**Skipped cells.** A scalar AFF3CT configuration takes the frames of a call one
by one. It may stay untimed in a cell of several workers or of a batch above 8.
Its upper bound at one worker, at batch 8 or the cell's smaller batch, times the
number of workers and a factor 2, must then be below the lower bound of the
cell's incumbent. The factor assumes that a worker decodes a frame at most twice
as fast in a larger batch or beside others. The incumbent is the qualified AFF3CT
configuration with the highest lower bound in that cell. Both bounds come from
the files in `QUICK_COMPARE_PRIOR`, and `QUICK_COMPARE_QUALIFIED` lists the
configurations that passed their error-rate qualification, one
`CODE KIND SIMD PRECISION` per line. A skipped configuration has a raw line and a
line in the table with its bound, the workers, the factor and the incumbent with
its bound. Without a one-worker reading or an incumbent of at least 100 calls the
configuration is timed, so a run without both variables skips nothing. A run with
both states the rule below its host line.
`QUICK_COMPARE_CELLS` selects cells by `WORKERS BATCH PINNING`, for example `^1 8 `
for the one-worker readings that such a decision needs.

### Speed screen

[speed_screen.py](speed_screen.py) plans, runs and judges the three timing windows
of the AFF3CT comparison. Its head describes the commands and the state file,
which names the leader candidates and, per configuration, the bundle at its frozen
Eb/N0, the bundle at the limit of its calibration, or the reason of its failure.

| Window | Runs | Different readings and passes |
|---|---|---|
| 1 | Leader candidates at their frozen Eb/N0 | As window 3 |
| 1 | First screen of all others, and portable gf2 arms | 13, once |
| 2 | Second reading at one worker and batch 1, for a code that needs it | 13, once |
| 2 | Second screen of open configurations at their limit | One worker: 384, 100, 100, 51 at batch 1, 8, 16, 32. Several workers: 16. Once |
| 3 | Open configurations and gf2 arms at their frozen Eb/N0 | One worker: 384, 100, 100 once, 51 twice. Several workers: 17 six times |

A configuration leaves a cell when its upper bound times 1.25 is below the highest
lower bound of the cell's qualified candidates, a scalar one also by the rule for
skipped cells. A cell without a qualified candidate keeps every configuration.
`plan` also refuses a window while an earlier reading, a calibration or a qualification
is missing, and names it. A decoder that cannot run gets a `failed` reason in the
state, with the width of its wave. `judge` states the outcome of every configuration and cell with its bounds,
and `audit` names later readings that contradict a bound. A scalar configuration's
readings at larger batches and with several workers are compared with its
one-worker bound at batch 8. The audit cannot see an error on an eliminated
configuration, one at equal Eb/N0, or one caused by a slower leader alone.

Replay all windows together after each reading. A contradiction withdraws
removals by that bound for the same schedule and execution across codes, rules,
precisions and cells. A contradicted first reading also invalidates dependent
scalar skips and NR removals requiring two readings. `judge` reports the
withdrawn bound. Report the cost of the restored decoders before spending it.
Take them through qualification, then pass the full history to `plan 3` for the
remaining readings. The original measurements and contradictions stay in the log.

`result` prints the tables of window 3. Below them stand the limit on waves whose
frames fail together, the number of decoders that failed calibration or
qualification by library and wave width, and every unqualified decoder that no
bound had shown to be slower than the leader, with its cells. It refuses while a
reading of window 3 is missing.

**Clearance.** After window 1 the campaign stops for its price check. The field
`clearance` at the top level of the state file records the decision to go on. It
holds one string, the date and the reference of the steward's decision, for example
`"clearance": "2027-01-15, @/issue/c51ecca9"`. Only the steward's decision goes
there. A missing field, an empty or blank string or any other type means no
clearance, and `plan` then refuses windows 2 and 3. The field is the only record of
the clearance, and every tool that must stop at the price check reads it.

`QUICK_COMPARE_SCREEN=PLAN quick-compare.sh --window` times a plan. In windows 1
and 2 a process takes all runs of one side, code and bundle through
`--group BUNDLE CODE`, loads the bundle's frames once, and moves the order of the
configurations on by one place from cell to cell. Window 3 runs cell by cell in
the order above, one process per run. `READINGSxPASSES` in place of `CALLS` states
the different batches of each worker and the passes over them. Such a run reads
$(\text{readings}+2) \cdot \text{workers} \cdot \text{batch}$ frames, counts no
errors and checks no digest. `quick-compare.sh --errors` with the same plan counts
the errors of its gf2 runs on the frames they use, as a job outside the window.
`quick-compare.sh --verify` with the same plan checks
the digests of its bundles and belongs before and after each window.

The full AFF3CT inventory holds hundreds of configurations per cell.
`QUICK_COMPARE_AFF3CT` restricts it, for example to `:nms-` for normalized
min-sum, and the table's header states the restriction. A restricted run is
an indication and supports no claim about AFF3CT's fastest configuration.
Scalar i8 decoders add without saturation, so sums at high-degree variable nodes
may wrap; the inventory keeps them, and their frame errors show the effect.
The ratios compare the recorded bundles and are not matched in error rate. The
script's header names the environment it reads.
[profile-routes.sh](profile-routes.sh) records user-space perf profiles of
gf2's QC and layered routes in `gf2-fast-bench` on the full host and
writes each profile's top self-time symbols under `target/`.

Generate portable configuration from a declaration:

```sh
python3 experiments/aff3ct-ldpc-gaps/make-family.py \
  experiments/aff3ct-ldpc-gaps/families/55c3e433-check-variants.json \
  target/aff3ct-ldpc-gaps/configuration --configuration
```

Generated plans contain symbolic input-root and build references that require
materialization before dispatch. The NR pilot retains its QC-prototype
comparisons as configuration; this harness
refuses to dispatch that prototype. The tuned arm, `gf2-batch-tuned`, embeds
the measured coding envelope at
[tuning-profiles/gf2-c62356d2-20261109t233411z-3067230.json](tuning-profiles/gf2-c62356d2-20261109t233411z-3067230.json).
The candidate arm, `gf2-batch-qc-candidate`, embeds
[tuning-profiles/qc-route-candidate.json](tuning-profiles/qc-route-candidate.json),
which records candidate selectors measured in the c62356d2 campaign. Both
arms attach NR BG1
Z=384 structure after an exact parity-check comparison outside timing, refuse
a cell where a worker decodes off the route `decide_batch_route` gives it
under the installed selectors, and state each worker's executed route in
`selected_path` and their diagnostics.

`qc-route-sweep.sh` is the route sweep of @/issue/c62356d2.
It builds `qc-route-sweep` and runs it on the full host, decoding on threads of its
own outside every Rayon pool and writing its execution log to
`target/aff3ct-ldpc-gaps/qc-route-sweep/`. For each code, worker count and
frames per call of `SweepConfig::issue_grid` in
[src/route_sweep.rs](src/route_sweep.rs), the QC, lane and single-frame routes
decode the same frames in rotating order, and each completed cell records
every repetition's time and each route's median time ratio to the QC route in
the same repetition. A rerun resumes after the last completed cell and refuses
a log of another run identity or configuration.

For a runnable plan, omit `--configuration` and supply one `--build` argument
per build record, including records in other worktrees. Generation checks the
input manifest identities, prepared-quality files and executable pins. A
confirmation declaration uses the same family format, adds a `confirmation`
campaign, and retains the pilot's input contract and independently scoped
ledger. The adoption and comparator contracts are in
[contracts.md](contracts.md).

`smoke-family.py PLAN BUILD_RECORD...` runs the materialized plan through the
canonical staged untimed lifecycle. `run-family-campaign.py` uses the same
arguments for bounded timed sessions; a stated result needs a quiet host, which
the caller arranges. Both resume interrupted work. The shared Rust runner owns checkpoint,
execution-log and finalization checks. Finalization writes `run-summary.json`
from the statistics computed during that run.

`freeze-confirmation.py --help` lists the freeze arguments. Supply the pilot
addendum, completed pilot directory, fixed freeze timestamp, output addendum and
derivation path under `target/`. It derives resolution from every pilot cell,
including cells omitted from confirmation, and refuses invalid margins.
Generate the confirmation plan in that output directory with `--confirmation`;
the generator preserves the frozen addendum.

`closing-table.py` projects preserved comparator receipts, their run
summaries and prepared quality records into a Markdown table under `target/`.
It keeps historical pilots separate, preserves candidate-oriented runner
labels and reports losing-cell closures without claiming confirmation. The
closing record for @/issue/5f401907 gives the reproduction command and
interprets the gf2-time/AFF3CT-time ratios.

The CI wrapper includes the gf2 package through the experiments workspace glob
and runs the Python suite through its `aff3ct-ldpc-gaps-python` step.

`ldpc_bler_sweep` runs an AWGN-BPSK BLER sweep of the gf2 LDPC batch decoder
(normalized min-sum, early termination) on all-zero codewords and writes a CSV
of BLER and frames per second per Es/N0 point; `export_alist` writes the
parity-check matrix of the same `--code` (`dvb-t2-r12` or `nr-bg1-r12`) in
AList form for AFF3CT. Both share `ComparisonCode`. The noise of a frame is
fixed by `--seed`, the point's Es/N0 and the frame index, on the random stream
of a `gf2-sim` sweep point:

```sh
cargo run -p aff3ct-ldpc-gaps --release \
    --bin ldpc_bler_sweep -- --code dvb-t2-r12 ...
cargo run -p aff3ct-ldpc-gaps --release \
    --bin export_alist -- --code dvb-t2-r12 --output dvb_t2_r12.alist
```

`dvb_t2_fer_diag` counts frame errors of gf2's canonical flooding decoder and
`LayeredDecoder` on DVB-T2 normal rate 1/2 (`@/citation/Etsi2015`) over the
frame model of `experiments/aff3ct-ldpc-gaps/src/bin/layered_fer.rs`, for
@/issue/d5cd53e0, and reports each FER with its 95% Wilson score interval.
With `--failures <decoder>` it prints, per lost frame, the error weights, the
column degrees of the wrong bits, the terminal syndrome weight, the layered
frame scale and saturation counts, and the outcome of re-decoding under
alternative normalizations, quantization scales, message limits and caps. Its
module documentation in
[src/bin/dvb_t2_fer_diag.rs](src/bin/dvb_t2_fer_diag.rs) gives the arguments
and output records; its first output line gives the executable's SHA-256 and
the effective arguments, seed included.
[dvb-t2-r12-diagnosis.sh](dvb-t2-r12-diagnosis.sh) holds every run of that
issue, with its seeds and frame counts, as named steps; the AFF3CT 4.7.0
(`@/citation/Cassagne2019`) steps decode through the parity-check matrix
AFF3CT builds from its own DVB-S2 tables (`--enc-type LDPC_DVBS2`) or
through the exported AList. Each step
writes a log with host, CPU list, load and executable digests under `target/`;
[dvb-t2-r12-tables.py](dvb-t2-r12-tables.py) projects those logs into tables
whose rows name their log lines, with 95% Wilson score intervals.

### Fixed-wave diagnostics

`fixed-wave-cost.sh` runs the diagnostics for @/issue/f768c925, pinned through
`dev/scripts/bench-pin.sh`; a stated result needs a quiet host, which the caller
arranges. It reads recorded bundles from `GF2_LDPC_INPUT_ROOT` and writes
`execution.jsonl` under `target/aff3ct-ldpc-gaps/fixed-wave-cost/`. The binary
takes `--window OUT_DIR` for the stated configuration, as the script passes, or
`--indication OUT_DIR` for the shorter indication settings.

The pinned main thread, outside every Rayon pool, times three arms in rotating
order on the same recorded frames. The arms use recorded order, a retrospective
grouping by observed iteration count, and recorded order at a zero iteration
cap. The first two arms retain fixed waves and must agree on per-frame decisions
and outcomes. The report gives exact wave counts, raw paired timings and
bootstrap intervals for both timing ratios. The estimated time attributed to
terminated lanes uses a constant-cost model calibrated against the zero-cap arm.
Its share interval reflects timing uncertainty under that model. Syndrome
scanning may vary with the active lanes and with the terminal decisions, and the
retrospective arm excludes the cost of constructing its grouping. The
complete-call comparison below measures the policy change directly.

The log records the executable identity, configuration, input manifests, host,
selected CPU and lane backend. A rerun resumes after completed bundles and
refuses a different run identity or configuration.

### Fixed waves against immediate refill

`refill-cost.sh OUT_DIR` runs the complete-call comparison for
@/issue/f768c925, pinned through `dev/scripts/bench-pin.sh`; a stated result
needs a quiet host, which the caller arranges. It reads the recorded bundle
directories from `GF2_LDPC_BUNDLES` and writes `execution.jsonl` to `OUT_DIR`.
The binary takes `--window OUT_DIR` for the stated configuration, as the script
passes, or `--indication OUT_DIR`, which runs fewer pairs and labels every line
an indication.

The pinned main thread, outside every Rayon pool, times complete calls over each
bundle's frames: the production lane batch decoder, and a packed worker with the
same kernels that either keeps the wave barrier or refills a retired lane at the
next step. Both packed schedules emit each frame from its retiring syndrome.
Before timing, every arm must reproduce the single-frame decoder's outcomes and
information decisions on every frame, and the packed schedules its codewords and
the offline earliest-free slot history. A mismatch refuses the bundle. Fixed
retirement minus refill and production minus refill each run as a separate
paired pass with a warm-up per arm and seeded counterbalanced order. The log
keeps each pair's order and times, the signed differences, their median with a
paired percentile bootstrap interval on a separate seed, the per-order medians,
and the held, empty and active lane-steps and syndrome visits of each schedule.
A signed difference is the net time of the scheduling choice, including changed
masks, syndrome work and drain; it assigns no time to individual lanes.


## Matched error counts

`gf2-error-count` and `aff3ct-error-count` draw fresh BPSK AWGN frames for
calibration, qualification and development in @/issue/3a883ebe. The seed, code,
stage, point and frame index select the message and standardized noise. Eb/N0
scales the noise. The timing bundle uses its own stage.

Build both counters from the repository root. The AFF3CT build uses
`GF2_AFF3CT_ROOT` as described above.

```sh
cargo build --locked --release -p aff3ct-ldpc-gaps --bin gf2-error-count
cargo build --locked --release --manifest-path experiments/aff3ct-ldpc-gaps/aff3ct/Cargo.toml --bin aff3ct-error-count
```

Both executables take the same arguments. Use the configuration words of the
corresponding fast-bench inventory.

```text
run DIR CODE KIND SIMD PRECISION WORKERS BATCH SEED FRAME_CEILING CORE_HOUR_CEILING BATCH_CORE_HOURS STAGE POINT EBN0_DB FRAMES [STATE]
summary DIR LEVEL
```

Use a directory outside the repository for each code and decoder configuration.
The campaign request lists each decoder's ceilings before its log is created.
Pass the timing harness state file as `STATE` for `calibration` or
`qualification`. Before its top-level `clearance` contains a nonblank string,
only the AFF3CT leader candidates named for that code in the state can run
those stages. The `development` stage uses a separate stream and can omit
`STATE`.

For example, run a small development count on NR, then repeat the command to
resume it. Run from the repository root with `COUNT_ROOT` set to a directory
outside the checkout.

```sh
target/release/gf2-error-count run "$COUNT_ROOT/nr-default" \
  nr-bg1-r12 default auto f32 1 8 7 128 0.1 0.02 development 0 2.0 64
target/release/gf2-error-count run "$COUNT_ROOT/nr-default" \
  nr-bg1-r12 default auto f32 1 8 7 128 0.1 0.02 development 0 2.0 64
target/release/gf2-error-count summary "$COUNT_ROOT/nr-default" 0.95
```

AFF3CT takes one native wave per call. gf2 uses the requested call batch and
records the route it executed. Its frame decoders report single-frame waves
and its batch decoders group full calls into waves of up to eight frames.
Every point's frame count must be a whole number of calls.

The manifest fixes the executable digest, requested decoder settings, host,
seed and ceilings. Each staged result records the observed decoder settings,
which must agree across the directory. A later command can add a point under
that manifest. Repeating a stage and point requires the original Eb/N0 and
frame count.

The counter reserves up to 65,536 frames per batch, limited by the point and
the remaining whole calls under the frame ceiling. This caps the wave masks
at 256 KiB. It also reserves `BATCH_CORE_HOURS` against the directory's
core-hour ceiling. A ceiling stop ends the count directory.

For Linux with local storage, let $D$ be the batch reserve in seconds divided
by `WORKERS`. It must exceed one second. A single monotonic deadline runs
from command startup for the first batch and from the preceding receipt for
each later batch. The supervisor syncs the reservation before starting the
child that builds the frame source, decoder and worker pool. Intake closes
at $(D-1)/2$ seconds. The supervisor and an independent watchdog in the child
terminate unfinished work at $D-1$ seconds. The child inherits the directory
lock, so even after supervisor failure replay waits for the child to exit
and a concurrent attempt is refused.

Use a host where one second covers the following response allowances.

- 250 ms for the supervisor or watchdog to run, including the supervisor's
  1 ms polling interval.
- 500 ms to kill and reap one local process with all its workers. The
  decoders run on the CPU and have no external worker processes.
- 150 ms for local result handling and a synced log append, then 100 ms for
  the small acceptance receipt. Keep the log and temporary files on responsive
  local storage.

These are admission assumptions. Host stalls can exceed them. The supervisor
discards late results. For an accepted batch the charge is `WORKERS` times
elapsed time through the synced result, including setup, plus the 100 ms
receipt allowance per worker. A stop charges preflight and its receipt,
limited to the remaining budget. An observed budget or receipt overrun
records the actual elapsed charge and invalidates the directory for both
resume and summary. A surviving receipt after a crash relies on the host
meeting its funded allowance. A supervisor killed during the sync cannot
record a simultaneous host stall.

Without an acceptance receipt the full reservation stays charged, including
frames that no worker claimed. Allow for those losses in the frame and
core-hour ceilings. Resume starts at the first unscored frame and accepts
each frame once. A timely partial batch returns unused frame and time
reservations and the next batch continues the point.

The summary writes one JSON line per point with the frame error rate, the
unbiased variance across wave error fractions, dispersion and core-hours.
Complete points carry the requested Clopper–Pearson interval at width one
or empirical Bernstein interval at wider widths. An incomplete point has
a null interval and dispersion.

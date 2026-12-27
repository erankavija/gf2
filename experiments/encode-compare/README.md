# Encoder comparisons

Throughput of gf2's encoders against the reference implementations on
identical seeded messages (@/issue/be6d6f45, @/issue/040bc2b8). `compare.sh nr`
times NR rate-matched LDPC encoding at redundancy version 0, one bit per
symbol, against srsRAN (`@/citation/Srsran2026`) with the encoder its "auto"
factory selects and AFF3CT 4.7.0 (`@/citation/Cassagne2019`)
`Encoder_LDPC_QC_fast` with `Puncturer_5G` at int8 and int32 bits.
`compare.sh bch` times the DVB-T2 rate-1/2 outer BCH codes of both frame sizes
(`@/citation/Etsi2015`) through `DvbT2BchCode::encode_into` against bchlib
(`@/citation/Bchlib2026`) `bch_encode`, cycling a pool of 1 or 256 distinct
messages. bchlib runs in two builds: its runtime-parameter one and one with
`CONFIG_BCH_CONST_PARAMS` fixed to each cell's (m, t), the configuration its
source documents as the faster encoder; the table marks the faster per cell.

Each arm takes its library's native input format, converted before timing.
An arm is timed only after it reproduces gf2's codewords for every message of
the cell; AFF3CT derives its own base graph and lifting size, and a cell where
those differ from gf2's is reported and skipped. A row is the median of the
repetitions [`src/lib.rs`](src/lib.rs) states, every worker running its own
encoder over the shared messages.

For an indication with the staged trees, run `bash experiments/encode-compare/compare.sh nr`
or `bash experiments/encode-compare/compare.sh bch`. A stated result adds
`--window` after the suite, runs on the full host and needs a quiet host,
which the caller arranges.
For the cutover comparison, use
`CUTOVER_CELLS=W1/B1/B=16 bash experiments/encode-compare/cutover.sh`.

The comparison binary is the [`external/`](external/) crate, outside the
workspace. Follow the
[AFF3CT build instructions](../../docs/how-to/reproduce-performance-evidence.md#build-aff3ct)
to set `GF2_AFF3CT_ROOT` and build its static libraries. The comparison
build compiles srsRAN's LDPC translation units and bchlib from
`GF2_SRSRAN_ROOT` and `GF2_BCHLIB_ROOT` with `-O3 -march=native`.
gf2 builds with `-C target-cpu=native`.

[`cutover.sh`](cutover.sh) times the BCH cutover (@/issue/fd9d5416): gf2 at a
pre-cutover revision and at HEAD, and the external baselines, on W1 batch
encoding at batch 1, 16, 256 and 4096 and W2 generator materialization, over
the rows of [`src/cutover/harness.rs`](src/cutover/harness.rs).
`CUTOVER_PRE_REVISION` names the pre-cutover revision; it defaults to
`da47ec768`, the epic's (@/issue/ae03bcd0) pre-cutover revision, and must be a
commit of this repository. Each revision is extracted with `git archive` under
`target/` and builds the `bch_cutover` example of `gf2-coding` from
[`cutover/main.rs`](cutover/main.rs), the harness and its adapter:
[`cutover/pre.rs`](cutover/pre.rs) over the legacy `BchEncoder::encode_batch`,
and [`src/cutover/current.rs`](src/cutover/current.rs) over the current API.
The script takes `test-support` out of the extracted manifests, and
[`timed_build.py`](../common/timed_build.py) refuses an arm that still resolves
it.
The pre-cutover adapter compiles only against the pre-cutover API. It times
W1 only and reports each W2 cell as skipped (@/issue/027ce155); W2's last
pre-cutover reading, `BchCode::generator_matrix` at `da47ec768`, is the
2026-12-06 evidence section of @/issue/ae03bcd0. Both adapters
write the descending `[message | parity]` layout.

The W1 counted cell (D-7) is the like-for-like comparison.
`BatchEncoder::encode_batch_into` reuses the workspace and codeword buffers.
The allocating `BatchEncoder::encode_batch` row is an unlike comparison under
@/inv/performance-deliverable. Its timed call allocates the new batch and
drops the previous one. Neither bchlib nor AFF3CT allocates or frees memory
in its timed call.

`LayoutView` and `DvbT2BchCode` declare descending `[message | parity]`
coordinates, and W2 calls `generator_matrix`.
Rounds of the pre, current and external arms interleave in a rotating order.
The table header names the host, the cores, both revisions, the resolved gf2
features of both `bch_cutover` executables and the SHA-256 of
both `bch_cutover` executables, the comparison binary and the AFF3CT and M4RI
libraries. A window configuration is `CUTOVER_ROUNDS=3` and
`CUTOVER_CALL_BUDGET_S=2000`; `CUTOVER_CELLS` limits cells by ID prefix, for
example `W1/B1/B=16,W2/B1`. `cutover.sh --build` builds every arm and prints
the digests; a later `--measure` run times that build without compiling.
`--window` before either selects the window result, pinned through
`bench-pin.sh`.
The external arms
are bchlib (`@/citation/Bchlib2026`; runtime and const-parameter builds) and
AFF3CT (`@/citation/Cassagne2019`) `Encoder_BCH` and `Encoder_BCH_inter` at
int8 and int32 on W1, and M4RI version 20260122 (`@/citation/AlbrechtBard2026`;
`mzd_echelonize_m4ri` and `mzd_echelonize_pluq` of the cyclic generator matrix,
`GF2_M4RI_ROOT` naming its install prefix) and AFF3CT's basis-vector encoding
on W2. AFF3CT 4.7.0 has no generator-matrix entry point, so the AFF3CT W2 arm
is harness-composed: it encodes the unit messages in waves and packs each
codeword into the zeroed packed matrix inside the timed call, the output
contract gf2's timed `generator_matrix` meets. Each current gf2 row carries a ratio
and verdict against the pre-cutover arm where it is timed and each external arm's fastest valid configuration in that
cell. The table also reports those external configurations. Timed
configurations must produce a stable digest over the interleaved rounds and
match the current gf2 digest when one is available. A row gives the median and range
over rounds. Calls projected to exceed `CUTOVER_CALL_BUDGET_S` are reported
as projections.

The final column of `rounds.tsv`, `start_utc_ms`, records the UTC start
of the reported repetition in milliseconds since the Unix epoch. If the
first call serves only as a probe, the timestamp belongs to the first
call of the subsequent batch. Projected and skipped rows leave it empty.

[`selection.sh`](selection.sh) runs the pinned external-baseline selection
campaign (@/issue/9b8ba003). Its contract is @/issue/4e732b56's
`workload-selection` §§ 1–8 and `findings` §§ 3–5 and 7. It reuses the cutover
arms and full cell definitions; `CUTOVER_CELLS` and `CUTOVER_CALL_BUDGET_S`
do not affect it. Every cell runs at one worker. Thread-count environment
variables for Rayon, OpenMP, OpenBLAS and MKL are set explicitly to one.

| Candidate | W1 coverage (every batch in the contract) | W2 coverage | Configurations |
|---|---|---|---|
| bchlib | B2, T2S, T2N; B1 and B3 skip because the message is not byte-aligned | Skip: no survey route | Runtime and matching const-parameter build |
| AFF3CT | All rows | All rows | Scalar and interleaved, each at int8 and int32 |
| M4RI | Skip: matrix multiplication is not a systematic W1 survey baseline | All rows | M4RI and PLUQ echelonization |
| IT++ 4.3.1 | B1, B2, B3; T2S and T2N skip because IT++ requires a primitive length | Skip: no survey route | Native systematic batch `BCH::encode` |

IT++ is enabled at build time with `GF2_ITPP_ROOT`, an install prefix
containing `$GF2_ITPP_ROOT/include/itpp` and
`$GF2_ITPP_ROOT/lib/libitpp.so`. The shim uses `-O3
-march=native`, matching the survey's library build. The other prefixes are
the same as for `cutover.sh`; srsRAN is needed to build the combined external
binary, although the selection campaign never measures its LDPC arm.

Messages use the cutover harness's SplitMix64 generator, root seed
`0xAE03BCD0`, for every W1 arm, including IT++. W2 is deterministic and
seed-free: it materializes the basis or cyclic generator. IT++ chooses its
own primitive polynomial, so its output is checked for stability within its
own configuration, and its rates are labelled equal-shape comparisons.
The other candidates must agree on the packed output digest for each cell.

One unit is one cell × candidate × round and contains every available
configuration of that candidate. Each configuration has two untimed warmup
calls and repeats for at least the cutover harness's minimum repetition
time. W1 reuses native buffers; W2 allocates the packed matrix in each timed
call. Candidate order rotates between rounds. The table reports each
configuration's median and range over rounds and chooses each candidate's
fastest configuration by median. Per-cell winners carry the margin over
the next candidate. The row-selection lines use the largest W1 batch and
the W2 materialization cell. These lines provide evidence for the issue
record; they do not change the epic's comparison cells or baseline choices.

`SELECTION_ROUNDS` defaults to 7. `SELECTION_UNIT_TIMEOUT_S` defaults to
3600 seconds for the entire unit, including preparation and all its
configurations; a timed-out unit is an explicit failure, never a projected
measurement. `SELECTION_MAX_UNITS` bounds the number of new units in one
invocation. Exit 75 means the invocation reached this bound with units
pending; resume with the same settings and run directory. Failed units
also remain pending. Exit 0 means the campaign is complete, so a caller
cannot mistake a bounded partial run for completion.

`SELECTION_RUN_DIR` defaults to
`target/encode-compare/selection/indication` or
`target/encode-compare/selection/window`. It holds one exclusively locked,
append-only `execution.jsonl`, using `experiments-common::ExecutionLog`,
and derived `record.json`, `configuration.json` and `table.md` projections.
Interrupted JSON appends are ignored on replay; complete units are never
rerun. Each invocation records the shared `RunRecord`: the running binary's
SHA-256 (including the native shims, bchlib builds and statically linked
code), build flags, configuration SHA-256, seed, generator and observed
CPU/accelerator facts. The configuration also pins the AFF3CT archive and
every loaded shared library's SHA-256, verifies that the loaded M4RI and
IT++ libraries match the supplied prefixes, and records hostname, kernel,
CPU governors and actual affinity. Changed identity requires a new run
directory; source revision is only a rebuild pointer and does not invalidate
evidence. No receipt, log or table belongs in the tracked tree.

For an indication, set the staged prefixes and run one full round:

```sh
export GF2_SRSRAN_ROOT="$GF2_EXT_ROOT/c077a88b/srsran"
export GF2_AFF3CT_ROOT="$GF2_EXT_ROOT/c077a88b/aff3ct"
export GF2_BCHLIB_ROOT="$GF2_EXT_ROOT/040bc2b8/bchlib"
export GF2_M4RI_ROOT="$GF2_EXT_ROOT/6c6b09b1/prefix"
export GF2_ITPP_ROOT="$GF2_EXT_ROOT/9b8ba003/prefix"
SELECTION_CORES=2-5 SELECTION_ROUNDS=1 \
  SELECTION_RUN_DIR="$PWD/target/encode-compare/selection/indication-one-round" \
  bash experiments/encode-compare/selection.sh
```

Indications are labelled as such. `SELECTION_CORES` defaults
to `2-5`; `SELECTION_CELLS` optionally limits indications by comma-separated
cell-ID prefixes. A full-round indication's logged unit wall times provide
the measurement part of a window estimate: scale their sum by the window's
round count, convert to minutes, then add build and orchestration margin.
A partial indication cannot estimate unmeasured cells without an explicitly
labelled extrapolation.
`selection.sh --window` selects window mode, which pins through `bench-pin.sh`
as `cutover.sh` does, requires the full cell inventory and needs a quiet
host, which the caller arranges. `--measure` uses an already built binary.

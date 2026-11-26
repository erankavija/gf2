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

The comparison binary is the [`external/`](external/) crate, outside the
workspace: its build compiles srsRAN's LDPC translation units and links
AFF3CT's static library and compiles bchlib from the trees `GF2_SRSRAN_ROOT`,
`GF2_AFF3CT_ROOT` and `GF2_BCHLIB_ROOT` name, all `-O3 -march=native`; gf2
builds with `-C target-cpu=native`.

[`cutover.sh`](cutover.sh) times the BCH cutover (@/issue/fd9d5416): gf2 at a
pre-cutover revision and at HEAD, and the external baselines, on W1 batch
encoding at batch 1, 16, 256 and 4096 and W2 generator materialization, over
the rows of [`src/cutover/harness.rs`](src/cutover/harness.rs).
`CUTOVER_PRE_REVISION` names the pre-cutover revision; it defaults to
`da47ec768`, the epic's (@/issue/ae03bcd0) pre-cutover revision, and must be a
commit of this repository. Each revision is extracted with `git archive` under
`target/` and builds the `bch_cutover` example of `gf2-coding` from
[`cutover/main.rs`](cutover/main.rs), the harness and its adapter:
[`cutover/pre.rs`](cutover/pre.rs) over the legacy `BchEncoder::encode_batch`
and `BchCode::generator_matrix`, and [`src/cutover/current.rs`](src/cutover/current.rs)
over the current API. The pre-cutover adapter compiles only against the pre-cutover API. Both
write the descending `[message | parity]` layout. The current W1 arm times
`BatchEncoder::encode_batch_into` with a reused workspace and preallocated
codewords, and `BatchEncoder::encode_batch` with owning outputs. Charter D-7
counts the caller-buffer row. `LayoutView` and `DvbT2BchCode` declare
descending `[message | parity]` coordinates, and W2 calls `generator_matrix`.
Rounds of the pre, current and external arms interleave in a rotating order.
The table header names the host, the cores, both revisions and the SHA-256 of
both `bch_cutover` executables, the comparison binary and the AFF3CT and M4RI
libraries. A window configuration is `CUTOVER_ROUNDS=3` and
`CUTOVER_CALL_BUDGET_S=2000`; `CUTOVER_CELLS` limits cells by ID prefix, for
example `W1/B1/B=16,W2/B1`.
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
and verdict against the pre-cutover arm and each external arm's fastest valid configuration in that
cell. The table also reports those external configurations. Timed
configurations must produce a stable digest over the interleaved rounds and
match the current gf2 digest when one is available. A row gives the median and range
over rounds. Calls projected to exceed `CUTOVER_CALL_BUDGET_S` are reported
as projections.

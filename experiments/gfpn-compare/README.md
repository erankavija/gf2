# GF(p^n) paired comparison

This experiment implements @/issue/96df996c and @/issue/0c0de91f. Its grid originates in the
`frozen-grid` contract of @/issue/47c1538f, in
[the epic plan](../../.jit/docs/47c1538f-gfpn-sota-gaps/plan.md).
The plan's `reference-selection` contract defines eligibility and timing;
`evidence-placement` defines where executable builds and campaign records live.

[`src/grid.rs`](src/grid.rs) and [`src/frozen_fields.rs`](src/frozen_fields.rs)
define the frozen field presentations, operations, shapes, regimes, output
contracts and budgets.
`gfpn-fixture --list` prints one workload identifier per line;
`--list-json` exports the complete grid, including input shapes and output
contracts. Budget is a separate run dimension. Identifiers encode field,
operation, shape and regime and never depend on filtering or enumeration order.
The following projection is generated with `--list-markdown` and checked by a
test; changing the grid requires regenerating it.

<!-- grid:begin -->
| Field | p | Modulus, low-first (monic coefficient included) |
|---|---|---|
| 7^2 | 7 | `[3, 6, 1]` |
| 7^3 | 7 | `[4, 0, 6, 1]` |
| 31^2 | 31 | `[3, 29, 1]` |
| 3^5 | 3 | `[1, 2, 0, 0, 0, 1]` |
| (2^31-1)^2 | 2147483647 | `[1, 0, 1]` |
| p62^2 | 4611686018427387847 | `[2, 1, 1]` |
| p62^4 | 4611686018427387847 | `[2, 1, 0, 0, 1]` |

Each field uses these workload suffixes:

| Workload suffix | Inputs | Output contract |
|---|---|---|
| `gemm/n64` | A: 64×64; B: 64×64 | C = A B, dense row-major |
| `gemm/n256` | A: 256×256; B: 256×256 | C = A B, dense row-major |
| `gemm/n1024` | A: 1024×1024; B: 1024×1024 | C = A B, dense row-major |
| `ple/n64-full-rank` | A: 64×64 | rank and P,L,E: A = P L E; P destination-to-source; L unit lower-trapezoidal; E echelon with increasing pivots |
| `ple/n256-full-rank` | A: 256×256 | rank and P,L,E: A = P L E; P destination-to-source; L unit lower-trapezoidal; E echelon with increasing pivots |
| `ple/n256-r128` | A: 256×256 | rank and P,L,E: A = P L E; P destination-to-source; L unit lower-trapezoidal; E echelon with increasing pivots |
| `rref/m256-n512-full-rank` | A: 256×512 | rank and canonical R |
| `rref/n256-r128` | A: 256×256 | rank and canonical R |
| `inv/n256-full-rank` | A: 256×256 | A inverse, dense row-major |
| `solve/n256-full-rank` | A: 256×256; b: 256×1 | x solving A x = b |
| `charpoly/n64` | A: 64×64 | monic polynomial coefficients, constant first |
| `charpoly/n256` | A: 256×256 | monic polynomial coefficients, constant first |
| `minpoly/n256` | A: 256×256 | monic polynomial coefficients, constant first |
| `minpoly/n256-degree8` | A: 256×256 | monic polynomial coefficients, constant first |
| `sparse-matvec/n65536-w8` | A: 65536×65536; b: 65536×1 | y = A b |
| `sparse-matvec/n65536-w32` | A: 65536×65536; b: 65536×1 | y = A b |
| `sparse-matmat/n16384-w8` | A: 16384×16384; B: 16384×16 | C = A B, dense row-major |
| `sparse-matmat/n16384-w32` | A: 16384×16384; B: 16384×16 | C = A B, dense row-major |
| `sparse-matmul/n4096-w4` | A: 4096×4096; B: 4096×4096 | canonical CSR, sorted unique columns and nonzero values |
| `sparse-matmul/n4096-w16` | A: 4096×4096; B: 4096×4096 | canonical CSR, sorted unique columns and nonzero values |
| `sparse-rref/m256-n512-w4` | A: 256×512 | canonical CSR, sorted unique columns and nonzero values |
| `sparse-rref/m256-n512-w16` | A: 256×512 | canonical CSR, sorted unique columns and nonzero values |

154 workloads per budget; 308 workload/budget pairs.

- `one-core`: Every arm on one pinned core with one worker.
- `core-set`: Driver CPU set (inherited affinity in window mode); gf2 uses its default workers for that set; references run at one worker and at the set size.
<!-- grid:end -->

`full-rank` means rank equal to the smaller dimension,
including full row rank for wide dense `rref`.

Create and run a small frozen cell in release mode, writing evidence outside
the tracked tree:

```sh
cargo run --release -p gfpn-compare --bin gfpn-fixture -- \
  --cell '7^2/gemm/n64' --out "$TMPDIR/gfpn-fixture"
cargo run --release -p gfpn-compare --bin gfpn-gf2-arm -- \
  --cell '7^2/gemm/n64' --fixture "$TMPDIR/gfpn-fixture" \
  --out "$TMPDIR/gfpn-output" --workers 1 --min-sample-ms 100
```

The arm emits one JSON line with `cell`, `calls`, `total_ns`, `ns_per_call`,
`workers` (its pool's `rayon::current_num_threads()`) and
[`calling_thread`](#calling-thread).
The arm writes the first call's output. `--min-sample-ms 0` is the default
and runs exactly once. Positive floors follow the [sample timing rules](#sample-timing).
`--workers N` builds a Rayon pool with N positive
workers; absent that option, gf2 uses its global default pool. CPU affinity is
the invoking driver's responsibility. A stated performance result needs a
quiet host, which the caller arranges; any other run is an indication.

Each workload has a fixture directory. `fixture.json` records its identifier,
master seed, field characteristic, degree, monic modulus, and an ordered
`operands` array with names, rows, columns, storage, derived seeds, CSR `nnz`
and per-file SHA-256 digests. Payloads have no header. Each integer is a
little-endian `u64`. Each field element has exactly d canonical prime
coordinates in [0,p), constant coefficient first; dense matrices are row-major.
A vector is stored as a one-column dense operand. Dense files are `A.bin`,
`B.bin` or `b.bin`. CSR operands have `<name>.offsets.bin` (m+1 row offsets),
`<name>.cols.bin` (column indices, sorted and unique within each row), and
`<name>.vals.bin` (d coordinates per nonzero); explicit zero values are absent.
The loader checks metadata, digests, canonical coordinates and CSR structure
before executing a call.

Every input sampler is a witness generator from
`gf2_core::bench_seed`, enabled through gf2-core's `bench-seed` feature.
The master is that module's `MASTER_SEED`. Operand i, indexed from zero in the
manifest order (A, then B or b), uses
`derive_seed(MASTER_SEED, workload_id, i, 0, 0)`. Neither budget nor worker count
enters the seed. Dense random inputs use `field_matrix_from_seed`; exact-rank
and full-rank inputs use `field_matrix_with_rank_from_seed`; sparse inputs use
`field_sparse_from_seed` with the grid's row weights. These sample prime
coordinates without modulo bias over the whole field; sparse values are
nonzero and supports have distinct uniformly drawn columns per row.

The degree-8 minimal-polynomial construction repeats the companion matrix of
f(x) = x^8 + x + 1 on the diagonal and forms A = S D S⁻¹ with public `inv` and
`gemm`, where S comes from the full-rank witness generator at A's operand seed.
The repeated identical cyclic blocks make the matrix minimal polynomial f;
conjugation preserves it. Fixture generation, including these products and
inverse, is outside the measurement.

The quotient arm first certifies its exact `ConstQuotient<d,C>` presentation
with `ConstQuotient::extension()` and fails on a rejected modulus. It builds
gf2-core with the `parallel` feature, so the core-set budget
runs gf2's parallel paths on the set's workers, and
[without `test-support`](#timed-executables). The timed
region covers the shipped public operation with default settings and the
matrix construction required for forward sparse first use. Fixture loading
and coordinate import, result projection, output writing, worker-pool
setup and result destruction are excluded. Dense `rref` times
`A.rref()`, which returns canonical R and rank. The gf2 arm writes both
outputs. Reference checks compare the canonical R payload, which determines
the rank.
The arm calls `gemm`, `ple`, `rref`, `inv`, `solve`, `charpoly`, `minpoly`, or
the sparse `matvec`, `matmat`, `matmul`, `rref` directly.
For forward sparse matvec and matmat, first use also includes sparse matrix
construction and lazy matrix packing. Each gf2 call includes RHS packing and result decoding.
The route report names the sparse product and the bytes of packed CSR values.

Outputs consist only of the payload files below, using the fixture encoding;
there is no output manifest or per-file digest. The driver derives shapes and
storage from the cell, the minimal-polynomial length from its file size, and
CSR nnz from file sizes and row offsets. Here m and n are the cell's rows and
columns, d is its field degree, and r is the factorisation rank.

| Operation | Payload files | Shape and meaning |
|---|---|---|
| `gemm` | `C.bin` | Dense m×n product. |
| `rref` | `R.bin`, `rank.txt` (gf2 reduced arm) | Dense m×n canonical reduced form and rank. |
| `inv` | `inverse.bin` | Dense m×n inverse. |
| `solve` | `x.bin` | Dense n×1 solution. |
| `charpoly` | `coefficients.bin` | m+1 monic coefficients, constant first, d coordinates each. |
| `minpoly` | `coefficients.bin` | 1 to m+1 monic coefficients, constant first, d coordinates each. |
| `sparse-matvec` | `y.bin` | Dense m×1 result. |
| `sparse-matmat` | `C.bin` | Dense m×16 product. |
| `sparse-matmul` | `C.offsets.bin`, `C.cols.bin`, `C.vals.bin` | Canonical m×n CSR product. |
| `sparse-rref` | `R.offsets.bin`, `R.cols.bin`, `R.vals.bin` | Canonical m×n CSR reduced form. |
| `ple` | `rank.txt`, `P.bin`, `L.bin`, `E.bin` | Decimal rank r, m permutation indices, dense m×r L and r×n E. |

For PLE, P[i] is the source row moved to destination row i, so
(P M)[i,:] = M[P[i],:]. The factorisation satisfies A = P L E, with unit
lower-trapezoidal L and increasing echelon pivot columns in E. Reference
factors may differ; validity requires the prescribed rank and reconstruction,
not coefficient equality of arbitrary valid factors.

Fast-tier tests use small versions of the same constructions and check exact
ranks, inverse identities, degree-8 minimal polynomials, all output contracts,
field certification, serialization and seed reproducibility. Full-size fixture
generation and reference-library installation are unnecessary for those tests.

## Paired driver

### Timed executables

gf2-core's `test-support` feature adds observation stores and route overrides
to library paths, and that of gf2-kernels-simd adds entry points, so a timed gf2
executable is built without either:

```sh
experiments/gfpn-compare/run.sh build
```

The command builds the binaries and the `scaling-cell` example through
[`timed_build.py`](../common/timed_build.py). It reads the resolved features of
every gf2-core and gf2-kernels-simd unit from Cargo's build messages, fails if
any unit has `test-support`, and otherwise writes `<executable>.build.json` with the
executable's SHA-256 and those features. `indicate`, `window` and
`scaling-curves.py` refuse an executable without a matching record, as after
a workspace build that unifies the feature into it. The diagnostic probes need
the observations and build with `--features test-support`.

### Indications and windows

Build the binaries before an indication:

```sh
experiments/gfpn-compare/run.sh build
experiments/gfpn-compare/run.sh indicate '7^2/gemm/n64'
experiments/gfpn-compare/run.sh indicate '7^2/ple/n64-full-rank'
```

These are fast indication cells; installed reference arms join gf2. Arm
commands in `arms.json` expand `${GF2_EXT_ROOT}`, so set it before any
`indicate`, `window` or `verify` run; an unset variable is an error. An indication always
measures a fresh unit, labels its printed ratio `indication`, prints its
completed paired-round count, and has a 60 s wall deadline, including fixture
generation and checking; `--deadline-s N` sets another. If timing reaches the deadline after at least one
complete round, the indication reports ratios over completed rounds
and writes an incomplete unit that a window will not reuse. Before one complete
round of timing, it prints `ratio=none` and exits nonzero. With no installed
reference, the ratio is `none`. It requires prebuilt release binaries and
pins to `GF2_GFPN_INDICATION_CPUS` (default: the first four CPUs
in the process affinity, or all available CPUs when fewer than four).
`--budget one-core` is the default; `--budget core-set` selects the other budget.
A failed unit exits nonzero with a diagnostic.

A complete named snapshot is a stated result and needs a quiet host, which
the caller arranges:

```sh
experiments/gfpn-compare/run.sh window baseline --deadline-s 28800
```

`window` builds release binaries, then re-executes under
`dev/scripts/bench-pin.sh`, located through `dev/scripts/repository_files.py`.
The wrapper sets affinity. The driver reads its
own `Cpus_allowed_list` from `/proc/self/status`, inheriting the wrapper's
actual CPU set (including a `GF2_CCX1_CPUS` override supplied to the wrapper).
The frozen window runs every workload in both budgets. The default overall
measurement deadline is eight hours, beginning after the build. At the deadline, the active fixture, arm or validation child
is terminated, the log remains resumable, and the command exits nonzero.
The internal `__check` worker performs validation under the same affinity and
deadline. Linux `taskset`, GNU `timeout`, Git and Python 3 are required.

For `one-core`, every arm uses the first CPU of the set and `--workers 1`.
For `core-set`, every arm uses the entire set, gf2 omits `--workers`, calls from
the main thread and uses its default pool, and each reference configuration
runs twice: with one worker
and with the set size. The driver removes inherited `RAYON_NUM_THREADS` from
children so gf2's default pool follows affinity. Both reference variants run
even when the set contains only one CPU. A variant's logged name is
`<name>/workers-<N>/variant-<index>`, with the zero-based index distinguishing
those variants; gf2's name is `gf2`.

The frozen dense RREF workloads also time `A.rref_with_transform()` as the
informative arm `gf2-rref-with-transform`. The call returns (X,R) with XA = R
and the arm writes R for validation. Its median is recorded under that arm name
and printed with the reduced-to-transform time ratio. It is comparable to the
`gf2` median from a baseline that times the transform form. Both gf2 arms
use the same fixtures, rotation and worker budget.

### Calling thread

Every check and sample of an arm that made a call states in `calling_thread`
which thread made it: `main`, or `pool-worker` for a worker of a Rayon pool.
A parallel route called from the main thread hands its work over to the pool
and waits, at an estimated 20 µs per pool entry. A call from a pool worker stays in
the pool. With one worker no counted route enters it.

| Arm | Budget | Invocation | `calling_thread` |
|---|---|---|---|
| gf2 carriers and the transform arm | `one-core` | `--workers 1` | `pool-worker` |
| gf2 carriers and the transform arm | `core-set` | no `--workers`, global pool | `main` |
| `gf2-pool-worker`, `gf2-tower-pool-worker` | `core-set`, listed cells | `--workers` with the set size | `pool-worker` |
| references | both | the arm protocol | `main` |

[`both-threads.json`](both-threads.json) lists the cells timed from both
threads. On a listed core-set cell the driver adds the `-pool-worker` arm of the
quotient and tower carriers. It passes the same checks and takes part in the same
rounds as the other arms, so a window or indication needs no extra option.
A core-set cell belongs on the list when its pool entries per
call times 20 µs reach 1 % of its fastest recorded gf2 core-set median, the
lower guard of the reference tie margin. Every recorded window and indication counts:

- The entries are counted for one call on six workers from the main thread. A
  cell without entries or without a count of its own is off the list.
- A cell of the scaling grid uses its fastest recorded six-worker gf2 first-use time.
- A cell is also listed when the time of its counting run meets the threshold.
- A cell without a recorded median uses the time of its counting run, divided by
  the largest ratio of such a time to a recorded median among the cells of the same
  operation, or among all cells where the operation has fewer than three. Its
  place on the list is provisional. These are the full-rank `rref` cells over
  `2^128` at orders 256 and 1024.

A cell under `core-set` passes a reading when both calling-thread ratios for
that reading are at or below 0.95. A cell under `scaling` passes when both
threads pass under charter D-49 (@/issue/47c1538f, REQ-07, REQ-13 and REQ-15).
Each recorded ratio is the main-thread reading on core-set cells. That report
line gives `both_readings` as `pass`, `fail`, or `missing` when a ratio is absent.
The `-pool-worker` line gives its ratio. Both lines state the timing and calling
thread.

A client that does not report its thread is recorded by its invocation, as in
the table; one that reports another thread fails its call. A record without
the member is older than it and is shown as `unrecorded`. The names of the listed
cells enter the run configuration as `both_threads`.

`scaling-curves.py` times gf2 from the main thread at every worker count and
adds the arm `gf2-pool-worker` on the cells under `scaling` in the same file.
Under `--timing first-use`, the default, each scaling measurement is one call in
a fresh process. Under `--timing steady-state`, each process of either arm makes
one untimed warm-up call, then timed calls until their total reaches the floor
(`STEADY_FLOOR_MS`), at least one. The FLINT client takes this as `--warmup 1`
beside `--min-sample-ms`, `scaling-cell` as `steady <floor-ms>` and
`m4rie_bench` as `--steady-ms <floor-ms>`. No arm times the release of a result.
`ns` is their mean, and the row also holds `calls` and the warm-up's duration
`warmup_ns`. Cells, worker counts and calling threads are those of first use.
Outside the timed region, the output of the last timed call must equal that of the first. The first output of
each arm must agree with gf2's: the paired driver's check for the fields with
output files, and for GF(2^8), whose arms compare their outputs in process, a
checksum of the product or inverse, or the rank of a factorization that each arm
multiplies back to the input.

Rows in `timings.jsonl` and `curves.csv` state `timing_kind`, and a row without
one is first use. An output directory and `--winners-from` hold one kind, so the
reference of a steady-state curve comes from a steady-state screen. The scaling
verdict refuses mixed input and starts with a `timing-kind` line. The closed
verdicts of @/issue/24499dc6 are first-use verdicts. The journals also state
`calling_thread`. `scaling-verdict.py` reduces the two
contexts separately against the same references, prefixes the lines of the
second with `pool-worker-`, and names each cell whose verdicts differ in a
`threads-disagree` line. A cell under `scaling` counts as `pass` only when both
contexts pass under D-49, whose bar is the reference time, and as `incomplete`
where a pool-worker reading is absent at one of its worker counts. For journals
older than the member, `--both-threads` takes a file whose `scaling` list is empty.

### Off-grid fields

The off-grid presentations come from @/issue/1ad745b2. The workload set
implements @/issue/c86144aa. [`offgrid.json`](offgrid.json) supplies the
default fields for @/issue/40a15e4b. Each record has a prime characteristic
`p` and the modulus coefficients in low-first order, including the leading
one. The build checks flat moduli against gf2-core's `select_modulus_for_prime` and
generates const carriers in Cargo's output directory. The binaries read the
same configuration bytes at run time, and their SHA-256 enters the off-grid
run identity. `gfpn-fixture --list-json --grid offgrid` lists the active
presentations, workloads and budgets.

Fields of odd characteristic can have degree one or higher. Characteristic
two accepts degrees 2 through 256. A degree-one field uses the monic modulus
`x` (`[0, 1]`) and the decimal prime as its name.

The gf2 arm uses `Fp<P>` for prime fields, `ConstQuotient` over `Fp<P>` for
odd-characteristic extensions, and `Gf2mWide` for characteristic two, including
the default fields GF(2^16) and GF(2^128). These carriers call the library's
matrix operations directly. `gf2-runtime` shares the `Fp<P>` route for prime
fields and uses `QuotientElement<Fp<P>>` for odd-characteristic extensions and
`Gf2mField_` for characteristic two, including GF(2^128) with a `u128` backing
integer.
Binary degrees above 128 appear as run-time carrier gaps. The driver reports
the run-time median divided by the const median as `runtime_over_const` for
each cell and budget with both medians. `render.py` includes the ratio and
carrier gaps in `cells.md`. The run-time ratio is informational.

A record with `"tower": true` selects $z^6 - \alpha$
with the first positive $\alpha$ that makes it irreducible. The additional
`gf2-tower` arm uses $x^2 = y$ and $y^3 = \alpha$. It imports and exports the
same power-basis coordinates as the flat arm, placing $x^i y^j$ in the slot
for $z^{2j+i}$.

Each field uses the workload shapes in the frozen grid above plus
`rref/n64-full-rank`, `rref/n256-full-rank` and `rref/n1024-full-rank`, in
both the one-core and core-set budgets. All carriers
for a cell share the same fixtures and references.

```sh
experiments/gfpn-compare/run.sh indicate '31^6/gemm/n64'
experiments/gfpn-compare/run.sh window generality --grid offgrid --deadline-s 28800
target/release/gfpn-compare draw --grid offgrid --list
target/release/gfpn-compare verify --grid offgrid --order 16
```

`window SNAPSHOT --grid offgrid --units FILE` runs only the units the file
lists, one `CELL BUDGET` per line, in file order. Every listed cell must belong
to the selected grid; an empty file, an unknown cell or budget, or a repeated
unit is refused before any measurement. The run record carries the file's
SHA-256, and a later run of the same snapshot with a different selection is
refused, so a resumed snapshot keeps one selection. Unit records, identities and
reuse are those of a run without `--units`.

A unit that fails ends alone: the window goes on with the remaining units, names the
failed ones in its last line as `CELL BUDGET` and exits nonzero. A unit whose fixture cannot be
made has the line `window CELL BUDGET failed: fixture: <reason>`.

`start-check` takes the options of the window it precedes, without the snapshot:

```sh
experiments/gfpn-compare/run.sh start-check --grid offgrid --units FILE
```

It runs the fixture, the gf2 check and the reference checks of every unit of that window,
at the window's sizes, worker counts and CPU set, and no timing round. It prints
`start-check CELL BUDGET ok` or `failed: <reason>` for each unit, names every failed unit in
its last line and exits nonzero if there is one. It states no time, writes no log record and
needs no quiet host. An off-grid check that it stops as `dominated` compares no product, as in
the window; `verify` compares every arm at a small order. A deadline ends it like a window.

For the D-34 held-out set, pass the closure pin's commit ID to `draw`.
The draw uses one odd prime of each specified bit width and one degree from
each degree range per width. It also draws one field from each binary range
and one byte-prime tower. The draw excludes the fields of
both grids and those in `TIMED_DURING_WORK` of
[`src/driver/draw.rs`](src/driver/draw.rs), which were timed during the work. The
limb-based FLINT arms support the full draw domain, so generating a
configuration works without an installed reference. Add `--list` after the
seed to list each arm's capability per stratum. `guaranteed` means the arm
supports at least one operation on every field in the stratum. `excluded`
means an eligibility rule rules out the entire stratum. `probed` means
stratum-wide capability needs further evidence. The listing includes
the drawn field's outcome from the eligibility rules or a one-core order-one
client check. An ineligible sample describes that field alone. The arm rules
in `arms.json` supply the same rejection reasons to the listing and `verify`
before either launches a client. A probe that needs a missing executable
reports `ineligible` with reason `absent`. The draw skips strata excluded
by every configured arm. `draw --grid offgrid --list` applies the same
capability and eligibility checks to each active working field.

```sh
target/release/gfpn-compare draw --seed "$CLOSURE_PIN" > "$TMPDIR/gfpn-held-out.json"
target/release/gfpn-compare draw --seed "$CLOSURE_PIN" --list
GFPN_OFFGRID_CONFIG="$TMPDIR/gfpn-held-out.json" experiments/gfpn-compare/run.sh build
target/release/gfpn-compare verify --grid offgrid --order 16
```

For the held-out window (@/issue/8cbfdb8f), set `TOWER_FIELD` to the field
name from the tower stratum of the draw. Run the window with the same
configuration file used for verification.

```sh
GFPN_OFFGRID_CONFIG="$TMPDIR/gfpn-held-out.json" experiments/gfpn-compare/run.sh window closure --held-out "$TOWER_FIELD"
```

`--held-out` selects every configured off-grid workload in the one-core
budget. Only the named field uses `gf2-tower`. All other fields use the flat
`gf2` carrier, including any other field with tower support. An unknown field
or a field without a tower carrier is an error. Reference selection and the
five paired rounds follow the off-grid rules below. The run configuration
records `held_out_tower`, so resume keeps these units separate from ordinary
off-grid runs and runs with a different tower selection.

Off-grid logs and scratch space use `<root>/offgrid/snapshots/<snapshot>/`.
The driver offers each fixture to all installed reference configurations.
Their `pairs` lists apply to the frozen grid.

| Reference family | Operations offered off-grid, subject to the client checks |
|---|---|
| FLINT dense | Automatic selection serves every dense operation. Forced KS and classical serve `gemm`. |
| NTL | `gemm`, `rref`, `inv`, `solve`, including GF2E over binary fields. |
| M4RIE | Binary `gemm` for degrees 2 through 16, using sliced Karatsuba and direct bilinear maps. |
| Givaro dense with FFLAS or LinBox | `gemm`. The GFqDom MatrixDomain configurations also serve `solve`. |
| LinBox Toom-Cook | `gemm`, subject to the modular base, presentation and evaluation-point limits. |
| LinBox sparse | `sparse-matvec`, `sparse-matmat`, `sparse-matmul` over GFqDom, Extension or NTL GF2E. |
| FFLAS sparse | `sparse-matvec`, `sparse-matmat` over GFqDom. |
| Threaded LinBox and FFLAS sparse | `sparse-matvec`, `sparse-matmat` over GFqDom, and LinBox also over Extension or NTL GF2E. |
| FLINT sparse fallback | `sparse-rref` through dense FLINT. |

The clients report `ineligible` with a reason when the operation or field
presentation is outside their support. See [dense reference builds](#dense-reference-builds-and-verification),
[LinBox, Givaro and FFLAS dense arms](#linbox-givaro-and-fflas-dense-arms),
and [sparse reference arms](#sparse-reference-arms) for the representation and
table limits. Verification failures cause `verify` to exit nonzero. A carrier
gap appears in its check record as `ineligible` with the library limit.

The driver applies D-12 of @/issue/47c1538f per off-grid unit, which has one
shape. The frozen grid's `pairs` apply the rule across shapes and keep a
configuration for an operation and field when it qualifies at the smallest or
largest shape. Each off-grid unit ranks configurations at its own shape.
For forward sparse matvec and matmat, the frozen grid admits clients that
declare the operation and meet its field and budget rules regardless of
historical `pairs`. The off-grid driver verifies and times every eligible
reference under the unit deadline. Forward sparse check times include process
startup, fixture loading and validation, so they supply no ranking or
per-reference time bound.

For operations ranked by D-12, each reference has a provisional wall-time
bound of the larger of 3 s and five times the faster of the completed const
and tower checks, where a tower is configured. For the same variant at the
same cell, five times its verified check duration in the previous completed
CPU budget also sets a floor on the initial bound. Each budget runs its own
checks and timing rounds. A provisional stop is logged as
`deferred` with its pass count and elapsed time. If no reference passes in a
pass, the driver doubles the bounds and retries the deferred arms. When only
one deferred arm remains and none has passed, its retry runs up to the unit
deadline because no other candidate is waiting. Once a
reference passes, remaining and deferred arms run under the D-12 bound of the
larger of 3 s and five times the fastest verified reference check so far.
The provisional bound is a scheduling device that leaves the selection rule
unchanged. The unit deadline takes precedence whenever it comes first. The unit
record keeps `deferred` for an arm if the deadline prevents its recheck.

A check stopped by the D-12 bound is `ineligible` with reason `dominated`
and records its elapsed check time, the fastest check time, the bound, and
`output_verified: false`. A failing check retains its `failed` status. An
available arm that the unit deadline prevents from starting is `not-reached`.
When no reference passes its check, the driver prints
`eligible-references=none` and `ratio=none`.

The driver records the elapsed wall time of each started reference check,
including the arm invocation and coefficient validation. Every verified
reference ranked by D-12 whose check lies within twice the fastest check is in the selection
window. When two or more references pass, each reference in the window,
including a window of one, is checked twice more, so each has three checks, and is ranked by the median of them. The
tie margin is the largest relative range (longest over shortest minus one) of
those three-check sets, never below a 1 % guard. Every reference whose
median check lies within `fastest × (1 + margin)` of the fastest median enters
the timing rounds. A reference outside the margin enters them if its median
ranks among the three fastest and lies within twice the fastest median. Ties
use configuration order. Other verified references are `ineligible` with reason
`pruned` and retain their check times. A reference whose repeated check fails or
does not validate takes the outcome of that result (`failed`, `mismatch` or
`ineligible`), exactly as a first check would; it is not timed or ranked, and
its repeats so far stay in the record. A repeat stopped by a deadline or bound
leaves the reference as it is. The margin comes from the references that kept
two or more checks. When none did, `margin_source` is `unmeasured`: the margin
spans the selection window, nothing inside twice the fastest check is pruned,
and the guard sets nothing. `floor` means the measured spreads all lie below
the guard. With one passing reference nothing is repeated and nothing is pruned.

The repeated checks add two check times per windowed reference to a unit. On the
230 off-grid units of the generality-3 log, 202 units have two or more passing
references, which adds an estimated 1,439 s over the window (generality-2 log:
1,440 s), at most 113 s for one unit.

An off-grid `unit` record for an operation ranked by D-12 carries `pruning`
once a reference passes:
`tie_margin`, `margin_source` (`spread`, `floor` or `unmeasured`), `margin_floor`,
`fastest_check` (the fastest median), `tie_limit`, `repeated` (each windowed
reference's `arm`, `checks` with the ranking check first, and `median`) and
`pruned` (each pruned reference's `arm` and median `check_elapsed`).

The off-grid run uses five paired rounds and prints each gf2 arm's ratio over
the fastest selected reference median for each reading, the reference's name
and the completed round count. The check record and summary include packed-power table admission
and, for GEMM, the algorithm and base-product count from `panel_route`.

## Reference arm protocol

[`arms.json`](arms.json) is the authoritative JSON array of reference configurations.
Each object has only these members:

| Member | Meaning |
|---|---|
| `name` | Unique configuration name using letters, digits, `-`, `_` or `.`. The names of the gf2 arms are reserved. |
| `command` | Nonempty argv array, with the executable first; no shell interpretation. |
| `denominator` | `native` or `fallback`; fallback serves sparse `rref` only. |
| `pairs` | Optional array of `"<operation>/<field>"` pairs the arm runs on in the frozen grid. Omission selects every pair. An empty array selects none except forward sparse products admitted by the capability rules. |
| `budgets` | Optional nonempty array of `one-core` and `core-set`, the budgets the arm runs in on both grids. Omission selects both. |
| `rules` | Optional capability rules. `draw` and `verify` apply them before launching a client, and `window` uses them to determine required clients. They also admit frozen forward sparse candidates outside `pairs`. Timed runs honor the client's eligibility reply and exclude the defect marked by `zero-subleading-coefficient`. |

`${GF2_EXT_ROOT}` is the only expansion, in command arguments. Relative paths
resolve from the repository root when using `run.sh`;
a bare executable name resolves through `PATH`. A `window` needs the client of every
arm that `pairs`, `budgets` and `rules` leave on one of its units, with all libraries
the client loads. It names every arm that lacks one and exits nonzero before it opens
the log. An indication goes on, names those arms on its first line and marks each ratio with
the ones its unit lacks, `missing-arms=<name>,<name>`. Their checks are logged
`ineligible` with reason `absent` or `absent library`; pairs and budgets outside an arm's selection are logged
`ineligible` with reason `not-selected`. Worker variants are derived by the driver,
never separate configuration entries.

The executable receives the gf2 arm's unchanged interface:

```text
<command...> --cell <id> --fixture <dir> --out <dir> [--workers <N>] --min-sample-ms <ms>
```

A reference times its public operation on native, pre-imported operands.
Forward sparse first use includes matrix construction as described under
[sample timing](#sample-timing). Each reference makes the timed call from the
main thread of its process, outside any parallel region.
Required basis changes to and from an isomorphic presentation, and any
materialisation needed by an adapted operation, belong inside that call.
Context setup, import and restoration of mutated inputs stay outside it.
A minimal-polynomial arm must establish the matrix result; one uncertified
projection's polynomial is ineligible.

Success means exit zero, the canonical payloads in the operation table above,
and exactly one stdout JSON line containing `cell`, positive `calls`,
`total_ns` and positive finite `ns_per_call = total_ns / calls`. The timing
reply may also include `"workers": <n>` to report the worker count actually
applied. The driver records that value in checks and samples when present;
omitting it leaves the applied count unknown.
An unsupported cell instead prints one JSON line with `cell` and
`ineligible` (a reason string), and exits zero. Other exit statuses or invalid
stdout are failures. Diagnostics belong on stderr. A check uses
`--min-sample-ms 0` for one call. Timed samples use `100`. A forward sparse
matvec or matmat reply also requires positive `cold_ns`. A client that times
construction from compressed rows reports `"cold_scope":"compressed-rows"`.

Before timing, the driver creates a fixture, checks gf2's output, then processes
the reference checks. Non-PLE outputs must match gf2's payload bytes and
the cell's shapes/storage; the canonical loader checks coordinates and CSR
structure without hashing child output. A mismatch records the first differing
file, word, field element and prime coefficient, or the differing shape/length. PLE factors can differ:
for gf2 and every reference, rank must agree with gf2, P must be a permutation,
L must be m×r unit lower-trapezoidal, E must be r×n echelon with strictly
increasing pivots, and public `gemm` must reconstruct A = P L E.

An ineligible, failed or mismatching reference is excluded. In a `window`, a failed or
mismatching check of an arm that `pairs`, `budgets` and `rules` leave on the unit also fails
the unit before timing, and its line names the arm. A window unit with a mismatching
reference and none that matches gf2 fails too. A unit whose references are all `ineligible`
is timed, with `ratio=none` and `eligible-references=none` on its line. An indication times
the other arms and marks each ratio with `failed-arms=<name>,<name>` and
`mismatching-arms=<name>,<name>`. A check that the end of the run's time interrupts counts
as unfinished: its arm is not named, and a later window checks every arm of the unit again.
In both modes the unit fails if no reference matches gf2 and two distinct reference
configurations produce the same valid canonical output: agreement between worker variants of
one configuration does not establish that consensus. A failing gf2 check also fails the
unit.
Other units continue until the deadline; any failed unit makes the run exit
nonzero. A failure during timing leaves the unit incomplete for a later rerun.

### Sample timing

The grid driver sets a 100 ms sample floor and starts a fresh process for every
sample. The clients write the first call's output, and the driver checks
canonical output before admitting an arm to the paired rounds.

| Workload | gf2 and reference rule |
|---|---|
| Forward sparse matvec and matmat | `cold_ns` measures from the caller's compressed rows through the first product. With a positive floor, `calls`, `total_ns` and `ns_per_call` cover later products on the built matrix until their measured duration reaches the floor. A zero floor reports first use in both `cold_ns` and the one-call totals. |
| Every other operation, including sparse matmul and sparse RREF | The first call counts toward the floor. A one-call sample is first use. A repeated sample is the mean including the first call. |

For forward sparse products, each arm starts with the same compressed rows in
memory. Row offsets and sorted column indices are 64-bit words. Stored values
are native field elements in row order. The field, its tables and the dense
right-hand side are ready when the timer starts.
gf2 converts the index words to `usize` and constructs the matrix with
`SpFieldMatrix::from_csr`. It packs the rows lazily during the product. LinBox
constructs its sparse matrix, calls `setEntry` and finalizes. FFLAS expands the
row numbers for `sparse_init` and initializes its CSR matrix. Each arm allocates
its first output inside the timer and stops timing when the first product finishes.
With a positive floor the reference clients reuse that output buffer for later
calls, and gf2's public methods return a new owned output each time.
The first output is written after the timer and supplies the correctness check.

Each window unit runs five paired rounds on either grid. Every eligible
variant appears in every round. Round r rotates the list `[gf2, eligible
references in configuration and variant order]` left by r. The driver takes
each arm's median across all completed rounds. For forward sparse matvec and
matmat, `timing=steady-state` uses `ns_per_call` and `timing=first-use-from-csr`
uses `cold_ns` with `cold_scope=compressed-rows`. Each has its own fastest
reference and ratio. A first-use ratio requires matching scopes. For every other operation,
`timing=including-first-call` uses `ns_per_call` across all completed rounds.
The report lists `first-use-arms` whose samples all have `calls == 1`.

For each reading, the denominator is the smallest eligible reference median,
with ties in arm order. The ratio divides the gf2 median by that denominator.
The denominator kind is `native` or `fallback` according to the selected
configuration, or `none` when no reference qualifies. Checking, fixture
generation, process startup, file IO and result projection are outside the
arms' measured sample times.

## Execution log and resume

`GF2_GFPN_COMPARE_OUT` names the campaign root. Its default is
`<main checkout>/.agents/campaign-evidence/47c1538f`, resolved from Git's common
directory, including in a linked worktree. Set the variable to an out-of-tree
location for local work, for example:

```sh
export GF2_GFPN_COMPARE_OUT="$TMPDIR/gfpn-compare"
```

For each append, `run.sh` prints the host, mode, journal path, half-open byte
range, command and status on stderr and in the adjacent `execution.jsonl.report`.
This human-readable diagnostic is separate from campaign evidence.

A snapshot uses `<root>/<snapshot>/execution.jsonl`; indications use snapshot
`indication`, a label `window` refuses. Snapshot labels contain letters,
digits, `-`, `_` or `.`, excluding `.` and `..`. All fixtures and arm outputs live under that snapshot's `work/`
directory and are replaced between units. They are inputs and scratch output;
the append-only execution log carries the evidence. `ExecutionLog` holds an
exclusive writer lock, syncs each append and ignores torn JSON appends on replay.
No evidence is written into the tracked tree.

Records are JSON objects with the `event` discriminant, without a schema version:

| `event` | Members and meaning |
|---|---|
| `run` | `snapshot`, `mode` (`indication` or `window`), `budgets`, `deadline_s`, `run` (shared `RunRecord`), `identity`, `configuration`, optional `units_sha256`, and `gf2_core_features`: the sorted feature lists of the distinct gf2-core units in the timed arm's build, the build script's unit included. A record without this member does not state the features. |
| `check` | `cell`, `budget`, `check`: `arm`, optional applied `workers`, optional `calling_thread`, off-grid gf2 `routes` and off-grid reference `check_elapsed`, plus `outcome`, tagged by `status` (`eligible`, `ineligible` + `reason`, `failed` + `reason`, `mismatch` + `location`, or off-grid `not-reached`). A dominated outcome includes `dominance` with `fastest_check`, `bound`, and `output_verified`. Check durations have integer `secs` and `nanos` members. |
| `sample` | `cell`, `budget`, `sample` with zero-based `round` and `position`, `arm`, `calls`, `total_ns`, `ns_per_call`, `timing_kind`, first-use `cold_ns` and its optional `cold_scope` for forward sparse matvec and matmat, optional applied `workers`, and optional `calling_thread`. |
| `unit` | `unit` with `cell`, `budget`, `identity`, `checks`, `samples`, `medians_ns` by arm, `denominator_arm`, `denominator_kind`, `ratio`, `failure`, `complete`, and off-grid `pruning`. For forward sparse matvec and matmat the top-level summary is steady state. The `first_use` member holds the same four summary fields for first use. |
| `reuse` | `cell`, `budget`, `identity`: a completed unit is reused without executing arms. |

`cell` is the serialized grid workload (field, operation, rows, columns, regime);
`Cell::id()` derives its displayed identifier. `configuration` contains the
`arms` entries after `${GF2_EXT_ROOT}` expansion and `PATH` lookup, with their `rules`, `grid`, field presentations (`fields`), the cells timed from both
calling threads (`both_threads`) and normalized CPU set (`cpus`); its compact JSON encoding supplies `configuration_sha256`.
`run.identity` is the shared `RunIdentity`, including build flags, RNG,
toolchain, executable digest, configuration digest, master seed and `HostFacts`.
`run.source_revision` is a rebuild pointer only.

Reuse is exactly one equality over `identity`: `driver_sha256`, `gf2_sha256`,
`fixture_sha256` (the fixture generator), `references` (configuration-name map
of `executable.sha256` and ordered `libraries[].sha256`),
`configuration_sha256`, `master_seed` and observed `host` (the shared
`HostFacts`). The driver runs `ldd` on each executable and hashes resolved
library paths in path order; if `ldd` is unavailable or the executable is
static, this list is empty. A missing file has a null digest; its appearance
invalidates reuse. Executable and library paths do not add identity components.
Reuse requires an equal driver digest; a changed digest measures afresh
without by itself invalidating earlier evidence (@/inv/campaign-evidence), and
snapshot labels, deadlines and Git revisions do not enter equality. There are
no additional validity tokens or protocol versions.

A window reuses only `complete: true` unit records with the same workload,
budget and identity. Otherwise it appends a fresh measurement. A failure has a
non-null `failure` and `complete: false`; deadline interruption can leave just
check/sample records, which are never reused. Off-grid check events are written
after selection and before the timing rounds. Per-unit arrays repeat the check
and sample events so a renderer can read completed units directly. Streaming
events preserve progress when interruption precedes the unit record.

Sample `timing_kind` labels `ns_per_call`. It is `steady-state` for forward
sparse matvec and matmat, `first-use` for other one-call samples, and
`including-first-call` for other repeated samples. Earlier forward sparse
units lack `first_use`. The renderer shows their medians with the label
“gf2 first call excluded, reference first call included” and omits the ratio
and verdict. Those units supply no minimum.
Forward sparse samples with `cold_ns` and no `cold_scope` measure the first
product on an already constructed sparse matrix, including any lazy packing
inside the product. The driver and renderer label these
`first-use-product-only`, including replies from preserved gf2 executables.
Each arm's scope travels with its samples. The renderer uses it for the first-use
medians, ratios and round whiskers. Earlier records for other operations
retain their stored summaries and identify single-call arms from `calls`.

A change to the driver, arm or fixture executable digest prevents grid reuse,
and the minimum command requires equal reference build identities.

## Reading the minimum across logs

```sh
target/release/gfpn-compare minimum LOG...
```

reads execution logs and prints tab-separated cell, budget, timing, smallest
reference median in milliseconds, reference configuration
(`<name>/workers-N/variant-K`), and source log. It uses complete units and
prints one line per cell and budget for `including-first-call`, or one line
each for `steady-state`, `first-use-from-csr` and `first-use-product-only`
for forward sparse matvec and matmat when reference medians exist. Equal
medians within a reading keep the earlier log. The command
requires a `run` record in each log and matching `references` identities
across the `run` and `unit` records.

## Dense reference builds and verification

The reference arms implement @/issue/e81e637f. Configuration names in
[`arms.json`](arms.json) combine a representation, product selector and build:
`flint-{fq_nmod,fq_zech,fq}-{auto,ks,classical}-{system,native,native-lto}` and
`ntl-{GF2E,zz_pE,ZZ_pE}-{system,native}`. These are separate denominator candidates.
FLINT automatic selection serves every dense operation; forced KS and classical
selection serve GEMM only. NTL serves GEMM, inverse, solve and reduced row
form. Its reduced form includes `gauss`, pivot normalisation and backward
elimination in the measured call. Unsupported operations report `ineligible`.
Both libraries receive the fixture's exact modulus and the requested worker
count; the FLINT arm also sets OpenBLAS's pool, which FLINT's dense products
call, to that count and fails if the two differ. Replies report
`flint_get_num_threads()` or `NTL::AvailableThreads()`.
Zech eligibility checks the limb bound and the reference table allocation budget, then uses
`fq_zech_ctx_init_modulus_check`; a nonprimitive modulus is ineligible.
NTL word arithmetic requires the characteristic to be below `NTL_SP_BOUND`.
The table-based reference arms admit up to 1 GiB of field tables during setup,
including FLINT's reverse Zech table and Givaro's prime-subfield tables. An arm
above that budget reports `ineligible` with the table size it would need.

M4RIE uses the fixture polynomial and a single worker. Slicing inputs and
packing the result are representation conversions outside the timed product.
The system build requires the `m4rie` pkg-config module. The LinBox GF2E
client sets NTL’s modulus from the fixture before importing coefficients.

Build optimized clients against an installation prefix:

```sh
export GF2_EXT_ROOT=/path/to/external-builds
GF2_REFERENCE_PREFIX="$(pkg-config --variable=prefix flint)" experiments/gfpn-compare/ext/build.sh "$GF2_EXT_ROOT/47c1538f/system/bin"
```

[`ext/build.sh`](ext/build.sh) uses C11/C++17, `-O3 -march=native`, headers
under `$GF2_REFERENCE_PREFIX/include`, libraries under its `lib`, and an rpath
for that library directory. When the staging script builds system clients,
`GF2_REFERENCE_PREFIX` defaults to the FLINT pkg-config prefix; a caller-set
value takes precedence. `CC` and `CXX` select the compilers. The system
configuration loads the installed FLINT 3.6.0 and
NTL 11.6.0 packages, without rebuilding those libraries. The driver discovers
and hashes each executable's resolved shared dependencies with `ldd` at run
time, including GMP, MPFR, CBLAS/OpenBLAS, gf2x and runtime libraries where
loaded.

To stage native versions without network access, first extract release sources
under `$GF2_EXT_ROOT/47c1538f/src/{flint-3.6.0,ntl-11.6.0}`. Release tarball
SHA-256 values are `b95e2c7792f5eea4a1c8d2d42c4098434756832e57a094b295eb5dfdc9b4c36b`
(FLINT) and `bc0ef9aceb075a6a0673ac8d8f47d5f8458c72fe806e4468fbd5d3daff056182`
(NTL). Then run:

```sh
experiments/gfpn-compare/ext/stage-references.sh
```

[`ext/stage-references.sh`](ext/stage-references.sh) copies the extracted sources
into `native/build`, installs into `native/prefix`, and builds both system and
native clients in their respective `bin` directories under the epic staging
root. Its optional arguments `system`, `native` and `native-lto` select stages;
without arguments it runs all three, and a selected stage leaves the other
stages' prefixes, clients and configure records unchanged. `GF2_SYSTEM_PREFIX` defaults to the FLINT pkg-config prefix and selects
the system GMP and gf2x prefix; `GF2_REFERENCE_PREFIX`, when set, selects the
system clients' FLINT/NTL installation. `GF2_BLAS_INCLUDE` defaults to
`pkg-config --variable=includedir openblas`; a caller-set value takes
precedence. The staging script records the
exact configure commands in `$GF2_EXT_ROOT/47c1538f/native/configure-options.txt`.
FLINT uses `--enable-shared --disable-static --enable-pthread --enable-assembly
--enable-avx2`, `CFLAGS=-O3 -march=native` and `CXXFLAGS=-O3 -march=native`.
Its configure host/instruction checks enable `fft_small`; staging requires the
resulting `FLINT_HAVE_FFT_SMALL` definition. OpenBLAS libraries use the
pkg-config library directory. NTL uses `SHARED=on NATIVE=on NTL_GMP_LIP=on`
with `GMP_PREFIX` and `GF2X_PREFIX` set to `GF2_SYSTEM_PREFIX`, plus
`NTL_THREADS=on NTL_THREAD_BOOST=on CXXFLAGS=-O3`.
NTL's native configuration chooses its architecture flags.

The `native-lto` build uses the same FLINT 3.6.0 source and native configuration,
adds `--enable-lto` and appends `-funroll-loops` to `CFLAGS` and `CXXFLAGS`.
Staging builds FLINT in `native-lto/build/flint-3.6.0`, installs it into
`native-lto/prefix`, requires `fft_small`, and records the configure command
with the other builds. `ext/build.sh --flint-only` builds `flint_arm` into
`native-lto/bin` for the `-native-lto` arms, which use their native counterparts'
arguments and workload selections.

The build parallelism is `CARGO_BUILD_JOBS`, default six. All build artifacts
stay outside the tracked tree. These native clients and libraries target the
staging host.

Run the driver's check phase on small dense workloads:

```sh
experiments/gfpn-compare/run.sh build
target/release/gfpn-compare verify --order 16
# Select one configuration by its exact name:
target/release/gfpn-compare verify --order 16 --arm flint-fq_nmod-auto-system
```

`verify` defaults to the frozen grid. It creates the order-N analogue of every frozen dense workload, including
both full-rank and half-rank regimes and the repeated degree-eight companion
construction. Wide matrices have 2N columns. N must be a positive multiple of
eight. `--grid offgrid` scales the off-grid cells and checks each configured
tower against its flat carrier on the same fixture. Workloads that scale to the same cell
remain separate checks: each JSON line identifies the `source`, scaled `cell`, and `check` (arm, outcome
and applied workers). gf2 runs once with one worker; each selected reference
runs once with `--min-sample-ms 0 --workers 1`, pinned to the first allowed CPU,
with a 60-second child deadline. The same pre-timing payload checks validate
all results, including PLE reconstruction. A mismatch or failure makes the
command exit nonzero; an unavailable installation is ineligible. Fixtures and
outputs use temporary storage and are removed on exit. There are no timed
samples or execution log records in this mode.

<!-- dense-linbox:begin -->
## LinBox, Givaro and FFLAS dense arms

[`ext/givaro_dense_arm.cpp`](ext/givaro_dense_arm.cpp) selects
`--type gfq32|gfq64|extension` and `--mul classic|matrixdomain`.
`classic` is FFLAS `fgemm` with its explicit Classic/Default helper over
`GFqDom<int32_t>` or `GFqDom<int64_t>`; `matrixdomain` is LinBox
`MatrixDomain::mul`, also over `Extension<Modular<int64_t,__int128_t>>`.
LinBox's table-field blackbox charpoly (`DensePolynomial`, `Method::Blackbox`)
crashes intermittently in `BBcharpoly::findMultiplicities`
(`linbox/algorithms/bbcharpoly.h:605` in LinBox 1.7.1). A crash during the
timing rounds would fail the whole cell, so the arm reports `charpoly`
ineligible with that reason.

GFqDom receives the fixture's prescribed modulus and chooses its own primitive
logarithm generator. Its polynomial conversion imports and exports the agreed
coordinates outside timing. Setup checks the stored modulus and round-trips
all polynomial indices. Field order is checked against the storage type's
`GFqDom::maxCardinality()` before table construction. Extension checks its base
field's `maxCardinality()`; construction failures report `ineligible`.

The installed dense FFPACK factorisation, echelon, inverse, solve and polynomial
defaults fail template instantiation over these fields: the Winograd helper
requires `Outmax`, and some Extension paths require `reduce`. LinBox's dense
wrappers inherit those limits; its generic Extension solve/echelon dispatch
also rejects the method. Extension blackbox charpoly fails a polynomial factor
overload and its Auto dispatch does not link. These configurations report their
limit as `ineligible`. A single-projection minpoly, including FFPACK `MinPoly`
and LinBox Wiedemann, is ineligible even when it happens to match the matrix
polynomial. LinBox's dense-elimination minpoly reaches the same unsupported
FFPACK helpers. No local elimination or polynomial algorithm replaces a failed
library operation.

The `matrixdomain` GFqDom configurations serve `solve` through LinBox's
`WiedemannSolver::solveNonsingular` with `checkResult`. Solver construction,
its retries and the result check all run inside the timed call. The
general `LinBox::solve` wrapper reaches the unsupported FFPACK helpers, and
over `Extension` the solver fails instantiation (missing `size`), so that
configuration reports `ineligible`.

The exclusions, with library versions, configurations, failure sites,
reproduction rates and the order-16 verification counts per arm, are recorded
in [the arm issue's exclusion notes](../../.jit/docs/fd6a205a-reference-arms-linbox-fflas/exclusion-notes.md).

[`ext/linbox_toomcook_arm.cpp`](ext/linbox_toomcook_arm.cpp) serves GEMM with
`--type float|double|int64|integer` (Givaro modular bases),
`--repr agreed|binomial` and `--mul streaming|unlimited` (LinBox's two memory
modes). The floating and fixed-width bases check their own `maxCardinality()`;
`integer` uses Givaro arbitrary-precision integers. The `int64` arm requires
`(p-1)^2` to fit in the signed type used by FFLAS to compute its delayed-product
bound. Every configuration requires `2d-1` distinct evaluation points in the
prime field.

The `agreed` presentation runs the fixture modulus directly. LinBox's Toom-Cook
fold omits the modulus coefficient of degree `d-1`, so its products are right
exactly when that coefficient is zero, whatever the number of terms. The rule
`zero-subleading-coefficient` in `arms.json` makes these arms `ineligible` over
every other modulus, in `draw`, `verify` and timed runs, before the client
starts. `binomial` finds an irreducible
`s^d-c` using FLINT, finds a root of the agreed modulus in that field, and
inverts its power-basis matrix during setup. Both operand basis changes and
the result's inverse basis change are inside the timed product. No binomial
presentation exists unless every prime divisor of d divides p-1, and when
4 divides d, p is 1 modulo 4. A missing presentation reports `ineligible`.
FLINT performs setup only; the timed product is LinBox Toom-Cook.

The dense block in [`ext/build.sh`](ext/build.sh) builds these clients only when
`GF2_REFERENCE_PREFIX` matches the FLINT pkg-config prefix, using system LinBox
1.7.1, Givaro 4.2.2 and FFLAS-FFPACK 2.5.0. `pkg-config` supplies their flags
and dependencies.
The `-sequential` binary has no OpenMP client flag; the `-openmp` binary uses
`-fopenmp`, enabling the installed FFLAS OpenMP headers. Both use the selected
BLAS library. The build does not stage native versions of these libraries.
Configuration names in [`arms.json`](arms.json) contain the library, type,
method, presentation/memory mode where applicable, and build configuration.

Both builds set OpenBLAS's worker limit from `--workers`, check its getter,
and report that applied value. The OpenMP build also disables dynamic teams,
sets `omp_set_num_threads`, and checks both its maximum and an actual team
against OpenBLAS's limit. The sequential build has sequential outer library code
with the requested BLAS worker limit. Algorithms without a parallel path can use fewer workers.

Use `verify --order 16 --arm <name>` for any configuration in `arms.json`, or
omit `--arm` to include all installed configurations. Every eligible check must
pass: a mismatch makes `verify` exit nonzero, and its JSON line gives the location.
<!-- dense-linbox:end -->

<!-- sparse-references:begin -->
## Sparse reference arms

The sparse clients serve @/issue/47c1538f. System configurations are
`linbox-sparse-{gfq32,gfq64,extension}-system`,
`fflas-sparse-{gfq32,gfq64}-system`, and
`flint-sparse-rref-fallback-system`. The build command above also builds
`linbox_sparse_arm`, `fflas_sparse_arm`, and `flint_sparse_fallback`, and for the system
configuration the two `-parallel` clients of [threaded entries](#threaded-entries).
LinBox also offers `linbox-sparse-ntl-gf2e-{system,native}` for binary fields
through `--repr ntl-gf2e`. The Givaro representations use
`--repr gfq32|gfq64|extension`. GFqDom uses signed
32-bit or 64-bit table elements, while Extension uses
`Modular<int64_t,__int128_t>` polynomial coefficients. All receive the
fixture's exact modulus. GFqDom imports polynomial coordinates through its
radix-p conversion and exports through `convert`; internal logarithms never
enter payloads. GFqDom checks `maxCardinality()` before construction and
reports an ineligible reason when the bound or construction rejects a field.
FFLAS reports Extension as ineligible because its CSR initialization does not
instantiate for that coefficient type.

LinBox times `SparseMatrix::apply` for matrix-vector products,
TPL `applyLeft` for sparse-times-dense products, and
`MatrixDomain::axpyin` into a zero SparseSeq for sparse-times-sparse products.
FFLAS times CSR `fspmv` and `fspmm`. Forward sparse first use also includes
format construction in both the serial and parallel clients. Sparse matmul
imports both operands before timing. LinBox sparse matmul has a weaker timed output contract because
export sorts columns and drops zeros after the timer. The gf2 call returns
canonical CSR within its timer. C++ clients set the OpenMP and OpenBLAS worker pools to the
requested count, check their agreement and report the applied count; the
selected public entry point may execute sequentially.

Sparse RREF uses the explicitly labelled `fallback` denominator: the timed
call constructs a dense FLINT `fq_nmod_mat` from pre-imported CSR values,
runs `fq_nmod_mat_rref`, and materializes canonical CSR. Both conversions
and result allocation are timed; file writing and destruction are excluded.
It sets FLINT and OpenBLAS workers as the dense FLINT client does. The driver
admits fallback configurations only for sparse RREF. Sparse product cells
without an eligible native reference retain denominator kind `none`.

`verify --order N` also checks every scaled sparse workload at all fields;
row weights are capped at the scaled width. Additional verification inputs
exercise an 8×8 sparse matrix times an 8×16 dense block and a constructed
sparse-times-sparse product whose first row cancels to empty, with other empty
rows and sorted nonzero output. Their `source` labels are
`<field>/rectangular-dense-block` and `<field>/constructed-cancellation`.
They are check inputs only; the frozen grid is unchanged. A rectangular
sparse-times-sparse cell is outside the grid's square-product shape contract.

### Threaded entries

The arms above call entries that run on one thread at either worker count. The
libraries' own OpenMP entries are separate arms, from the same sources compiled
with `GFPN_PARALLEL_ENTRY`:

| Arms | Timed call | Client |
|---|---|---|
| `linbox-sparse-tpl-omp-{gfq32,gfq64,extension,ntl-gf2e}-system` | `SparseMatrix<F, TPL_omp>::apply` and `applyLeft` | `linbox_sparse_arm-parallel` |
| `fflas-sparse-parallel-{gfq32,gfq64}-system` | CSR `pfspmv` and `pfspmm` | `fflas_sparse_arm-parallel` |

They serve `sparse-matvec` and `sparse-matmat`; LinBox's sparse-times-sparse
`axpyin` has no parallel form. The fastest reference for each reading sets
its denominator.

Like every reference, each arm runs with one worker and with the set size under
`core-set`, and with one worker under `one-core`. The exception is
`fflas-sparse-parallel-gfq32-system`, which `budgets` limits to `core-set`: on one
thread it runs the row loops of `fflas-sparse-gfq32-system` over the same CSR arrays,
and that arm serves the same cells. The worker count is the size of the
OpenMP team, with dynamic teams off. OpenBLAS keeps one thread, so the two
levels do not multiply, and the client checks both counts. The main thread makes the
timed call, as for the other references, and is a member of the team.
`TPL_omp` and `pfspmv` open the team inside the call. `pfspmm` creates tasks for an
enclosing team, which the client opens with the library's `PAR_BLOCK` inside the timer.
Opening and joining a team is therefore part of every timed call. The runtime keeps the
threads between the calls of one sample. NTL keeps its modulus per thread, so the GF2E
client installs it in every team member before the timer.
<!-- sparse-references:end -->

## Deterministic comparison figures

`render.py` reads the matching `gfpn-fixture --list-json` grid and execution
logs in snapshot order. Write the grid, logs and outputs outside the tracked
tree. For the closure reading, run `minimum` on all eligible window logs from
the same reference builds, including the remeasured baseline and closure.
Keep the source logs accessible at the paths printed by that command. For
example, with the eligible log paths in the shell's positional arguments:

```sh
target/release/gfpn-fixture --list-json > "$TMPDIR/gfpn-grid.json"
target/release/gfpn-compare minimum "$@" > "$TMPDIR/gfpn-minimum.tsv"
python3 -B experiments/gfpn-compare/render.py \
  --grid "$TMPDIR/gfpn-grid.json" --out "$TMPDIR/gfpn-render" \
  --reference-minimum "$TMPDIR/gfpn-minimum.tsv" \
  --baseline-date "$GF2_BASELINE_DATE" --now-date "$GF2_CLOSURE_DATE" \
  "$GF2_BASELINE/execution.jsonl" "$GF2_PRODUCT/execution.jsonl" \
  "$GF2_CLOSURE/execution.jsonl"
```

Each frozen `result-<budget>.svg` shows gf2 median time divided by reference
median time on a log scale. Parity is 1.0 and the gate is at or below 0.95.
The first and last snapshot use the supplied cross-window minimum.
A forward sparse reading uses a minimum for its own timing scope when available,
then falls back to a compatible reference in its own window.
Intermediate snapshots and renders without `--reference-minimum` use the
same-window reference. `--provisional` labels an interim reading.
Ratio whiskers span the smallest and largest complete-round ratios. Each
round divides gf2 time by the selected reference's time in that round. For a
cross-window minimum, each gf2 round divides by the fixed reference
median. Whiskers appear when round samples are available.

Numbered cells follow grid order and resolve to workload IDs in `cells.md`.
For forward sparse matvec and matmat, the main markers show steady state and
square markers show first use. Open markers show pool-worker ratios.
Status markers show missing pool-worker and first-use readings at their
thread and timing positions, with the reading status named in the legend.
`cells.md` gives one row per cell and an adjacent first-use row for forward
sparse matvec and matmat. Each row states its timing and calling thread, with
pool-worker figures beside main-thread figures when present. `Ratio min` and
`Ratio max` give the bounds for the row's main ratio. The detail column gives
the pool-worker range when available. The `First-use arms` column names arms
with only single-call samples in an
`including-first-call` row. A cross-window reference is classified by the
samples of its own window. The detail column identifies calling-thread
ratios on different sides of the gate or parity. It flags a single eligible
reference configuration in the denominator's source window and timing scope
and counts its worker variants when several qualify. It also flags a LinBox
sparse matmul denominator's weaker output contract.

For each square dense GEMM, full-rank PLE and dense characteristic polynomial
series, `series-<operation>-<budget>.svg` shows complete matrix operations per
second against order using the including-first-call medians. Each snapshot's
dashed line gives its corresponding fastest reference throughput. Whiskers
span the minimum and maximum rates over complete rounds in each arm's source
window. An eligible reference point and its whiskers remain when the gf2
median is missing. A cross-window minimum remains whatever the status of the
snapshot's own unit.

For off-grid figures, supply the matching `--list-json --grid offgrid` output
and a single closure log, with the corresponding minimum and window date. The
run configuration identifies the campaign. The working figure shows both
budgets and both presentations of the working tower field. The held-out
figure shows one core with the designated tower presentation and the remaining
fields on their flat presentations. Give each campaign its own output
directory for its cell table.

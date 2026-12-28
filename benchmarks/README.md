# benchmarks/ — reference reproducibility harness

This directory holds the pinned-container reference harness for the
`FieldMatrix` linear-algebra benchmarks. Matrices, build flags, library
versions and OS userspace are all pinned, so any host with a container
runtime can reproduce the reference configuration. Paired cells use
identical seeded matrices in gf2 and the reference drivers.

## Container runtime

The host is assumed to have **rootless podman** available. Docker is
also supported but is not the default; pass `GF2_RUNTIME=docker` to
`run.sh` or set the env var.

Rootless podman quirks worth noting:

- File ownership inside the container maps via subuid/subgid. `run.sh`
  bind-mounts `benchmarks/` into the container with `:Z,U` so the
  container can write CSV output back to the host. On Debian/Ubuntu
  hosts (no SELinux), `:Z` is harmless. On Fedora/RHEL it forces a
  private relabel.
- `--security-opt label=disable` is also passed to keep relabel-related
  surprises out of the gate path; the harness only writes into a bind
  mount we control.
- Rootless podman uses `slirp4netns` for networking, but the harness
  needs no network at run time once the image is built.

## Pinning strategy

| Pin                                    | Source                                  |
|----------------------------------------|-----------------------------------------|
| Base image (`debian:bookworm-...-slim`) | Docker Hub digest in `image.lock`       |
| `gcc-12`, `g++-12`, `libopenblas-dev`, `libgmp-dev`, `liblapack-dev`, `cmake` | Debian bookworm apt versions (`image.lock`) |
| `givaro 4.2.0`                         | upstream tarball + sha256 (`image.lock`) |
| `fflas-ffpack 2.5.0`                   | upstream tarball + sha256 (`image.lock`) |
| `m4ri 20260122`                        | upstream tarball + sha256 (`image.lock`) |

The reference clients compile with `-O3 -march=native` by default, and
the `Containerfile` defines each library's build options. `host.txt`
captures the CPU model, microarchitecture flags, and cache topology for
the resulting host-specific timings.

All run output goes to `target/reference-benchmarks/` under the repository
root (override with `GF2_BENCH_OUT`): `host.txt`, `results/`, and
`image-id.txt`, the local content-addressable id of the built image. The
bitpoly comparison writes its expected coefficient words to a per-run
`bitpoly-expected.*` directory there, and its NTL clients, with
`configurations.txt` recording the resolved features of the gf2 client and each
NTL client's digest and resolved NTL, gf2x and GMP libraries, to a per-run
`bitpoly-clients.*` directory.
`run.sh --skip-build` warns when the image id differs from the recorded one.

## CSV schema

Every row in `results/<timestamp>.csv` has exactly **ten** columns:

| Column           | Type     | Description                                                                                                                                |
|------------------|----------|--------------------------------------------------------------------------------------------------------------------------------------------|
| `lib`            | string   | Reference implementation, e.g. `fflas-ffpack` or `m4ri`.                                                                                       |
| `operation`      | string   | One of `fgemm`, `pluq`, `echelon`, `invert`, `solve`, `charpoly`, `minpoly`, `spmv`, `matmul` (m4ri spelling for `fgemm`), or one of the sparse ops `sparse-matmul`, `sparse×dense`, `sparse-elim`.               |
| `field`          | string   | Field tag, e.g. `GF(2^31-1)`, `GF(65521)`, `GF(251)`, `GF(7)`, `GF(2)`.                                                                   |
| `m`, `k`, `n`    | usize    | Matrix shape passed to the kernel. For square ops `m = k = n`. For rectangular `fgemm`, `m`, `k`, `n` differ. |
| `rank_regime`    | string   | `uniform` (sample i.i.d.) or `deficient` (rank exactly `n/2`, generated as L·R with shared inner dimension).                              |
| `seed`           | uint64   | The 64-bit deterministic seed for *this row*'s matrix. Derived from the master seed via `SplitMix64(tag, op_idx, size_idx, regime_idx)`. |
| `wall_ns`        | uint64   | Mean wall-clock nanoseconds per iteration (steady_clock / CLOCK_MONOTONIC, total wall time / `--iters`).                                  |
| `throughput_ops` | float    | Conventional op-count divided by `wall_ns`. `fgemm`: `2·m·k·n`. Square `n×n` factorizations and `charpoly`: `n³`. `minpoly`: `n⁴` (LCM-merge sweep over `n` Krylov passes). `spmv`: `nnz` (one mul + one add per stored entry). M4RI `matmul`: `2·n³`.       |

The FFLAS and LinBox sweeps omit matrix `minpoly` because their native
paths compute the annihilator of a sampled vector, which can be a proper
divisor of the matrix minimal polynomial. The FLINT sweep measures the
matrix minimal polynomial.

A header row is emitted by `run.sh` exactly once per file. Bitpoly rows use
`GF(2)[x]`, with `m = 0` and `n` equal to polynomial degree. Each row records
elapsed nanoseconds for one call and calls per second. Gcd and extended gcd
rows have `k = 0`, `rank_regime = dense_monic` and the input seed.
Irreducibility rows test the trinomial $x^n + x^k + 1$ of
[`trinomials.tsv`](trinomials.tsv), with seed 0 and `rank_regime`
`irreducible_trinomial` or `reducible_trinomial` by the verdict. NTL rows name
their configuration as `ntl:<label>`, and `analyze.py` takes the configuration
with the smallest mean time as the cell's denominator.

### Column rationale

- `(m, k, n)` rather than just `n` because `fgemm` is genuinely
  rectangular.
- `seed` is per-row, not per-run, because rank-deficient and uniform
  draws need independent seeds for the same operation/size cell. The
  master seed is a derivation key.
- `throughput_ops` is computed with the *dominant* term op-count rather
  than the exact constant; the goal is to give a single normalized
  yardstick across operations. Don't compare absolute throughput across
  *different* operations naively — compare gf2 vs reference within the
  same `(operation, field, n, rank_regime)` cell.

### Seed derivation (matches `gf2-core` side)

```
splitmix64(state) ::= ... see fflas_bench.cpp / m4ri_bench.c

derive(master, tag, op_idx, size_idx, regime_idx):
    s = master
    for byte in tag.bytes(): s ^= byte; splitmix64(&s)
    s ^= op_idx;     splitmix64(&s)
    s ^= size_idx;   splitmix64(&s)
    s ^= regime_idx; splitmix64(&s)
    return splitmix64(&s)
```

The reference harnesses define the tags and matrix fills for each row.
`fp_matrix_from_seed` and the FFLAS prime-field fill reduce successive
SplitMix64 outputs modulo the characteristic. The GF(2) fills differ.
`bitmatrix_from_seed` draws packed words with `BitMatrix::random_seeded`
and `StdRng`. The M4RI harness takes one low bit per SplitMix64 output.
Consequently a shared cell seed produces different GF(2) matrix entries.

## Reference driver coverage

The default and opt-in executable inventory is defined by the targets in
[`reference/Makefile`](reference/Makefile). It covers dense prime-field
drivers for FFLAS, FLINT, LinBox and NTL; dense binary-field drivers for
M4RI, M4RIE and NTL GF(2^32); and sparse FFLAS and LinBox drivers. The
remaining targets provide the dense seed probe, bit-polynomial and
single-cell drivers, and smoke or cross-library checks.

## Coverage of `fflas_bench` and `m4ri_bench`

| Operation              | Sizes (square)       | Fields                                       | Rank regimes        |
|------------------------|----------------------|----------------------------------------------|---------------------|
| fgemm                  | 64, 256, 1024, 4096  | Configured comparison primes                  | uniform             |
| PLUQ (≡ PLE)           | 64, 256, 1024        | Configured comparison primes                  | uniform + deficient |
| RowEchelonForm         | 64, 256, 1024        | Configured comparison primes                  | uniform + deficient |
| Invert2                | 64, 256, 1024        | Configured comparison primes                  | uniform + deficient |
| Solve (Ax=b)           | 64, 256, 1024        | Configured comparison primes                  | uniform + deficient |
| CharPoly               | 64, 256              | Configured comparison primes                  | uniform             |
| M4RI mzd_mul (matmul)  | 64, 256, 1024, 4096  | GF(2)                                         | uniform + deficient |
| M4RI echelonize        | 64, 256, 1024        | GF(2)                                         | uniform + deficient |
| M4RI pluq              | 64, 256, 1024        | GF(2)                                         | uniform + deficient |
| M4RI invert            | 64, 256, 1024        | GF(2)                                         | uniform + deficient |
| M4RI solve (Ax=b)      | 64, 256, 1024        | GF(2)                                         | uniform + deficient |

`uniform`        — i.i.d. samples from the field's canonical range.
`deficient`      — rank at most `n/2`, generated as `L · R` with a shared
                   inner dimension.

FFLAS inversion reports uniform timings when `Invert2` returns zero
nullity and deficient timings when it returns positive nullity.
Its smoke check verifies both inverse products for the GF(7) witness
and verifies the nullity of a rank-two control.

The harness applies a **per-cell wall-clock cap** of 30 s (configured
in `benchmarks/reference/fflas_bench.cpp` as `kCellBudgetNs`). Cells that exceed the cap
emit an `early_exit` warning on stderr and a CSV row with the
measurements taken so far; downstream consumers can filter on the
warning when comparing.

**M4RI scope.** `m4ri_bench` covers dense operations, including rectangular
`mzd_addmul`. The M4RI library has no `charpoly` or `minpoly` interface.

## Paired GEMM

The Rust `fieldmatrix_gemm` executable prints the prime grid with
`--rect-list` and the binary grid with `--rect-binary-list`. Each descriptor
contains `field,m,k,n,seed_a,seed_b`. The field ID is the prime or the full
binary modulus, including its leading bit. The GF(2) arm uses the mask
for $x$ and the packed `BitMatrix` product. The M4RIE arms include the standard
moduli for degrees 2 through 8 and 16. In particular, GF(2⁸) uses `0x11d`.
The separate AES benchmark uses `0x11b`.
Append `square` to `--rect-binary-list` or `--rect-binary-smoke` for the
GF(2⁴) cells with modulus `0x13` and their reduced fixtures.

Each operand takes one SplitMix64 draw per row-major entry, starting at
its own seed. Prime fields reduce the draw modulo their characteristic.
Binary fields take the low degree bits as polynomial coefficients.
`--rect-smoke` and `--rect-binary-smoke` dump A, B and C for comparison
with the Rust fixtures and an independent scalar product. The reference
launcher repeats this check for every selected entry point in the pinned
image. It also checks reduced shapes that exercise forced recursion and
the multi-table Newton–John entry.

Native drivers advertise their entry points with `--rect-config-list`.
`--rect-config NAME` selects one entry point for either a dump or a
timed call. M4RI covers prepared transposes, DJB maps, M4RM, naive
products and vector entries. M4RIE includes packed and pre-sliced
inputs, Newton–John, naive, Karatsuba, legal Strassen cutoffs and
prepared bilinear maps. FLINT covers specialized word products,
generic word and 32-bit modular contexts, integer modular representations
and a degree-one field.
FFLAS includes classical and one-worker parallel entries, with
balanced and canonical floating carriers, integer products and forced
Winograd depths over GF(251). NTL covers matrix and vector entries.

Native inputs are prepared before timing. This includes transposes,
compiled maps and sliced operands where the selected entry consumes
them. The measured call includes output allocation, computation,
any required output conversion and release. gf2 runs on its owned
matrix type and accounts for its private packing inside that call.
Paired native product rows use the `uniform_rect_owned` regime. The
standalone native square sweeps reuse their output buffers.

## Reference launcher

`bash benchmarks/reference-window.sh --staged STAGE` qualifies and times
paired GEMM cells pinned through `dev/scripts/bench-pin.sh`. A stated result needs a
quiet host, which the caller arranges. `--dense` or `--dense-window`
runs dense cells and `--all` or `--all-window` runs both grids. Individual driver paths can also be supplied
with `--fflas`, `--flint`, `--linbox`, `--m4ri`, `--m4rie` and `--ntl`.
The launcher accepts `--list` and `--dense-list` for the command plan
and `--check` for paired GEMM qualification without timing.
`--check-fixtures` checks the Rust grid and reduced fixtures without
starting containers.

Run `bash benchmarks/reference-window.sh --prime-eligibility` to list each
configured prime, native library and supported operation. The rows in
`benchmarks/reference/comparison-primes.inc` give the modulus, Criterion
name, CSV field label, legacy seed salt and native reference scope. A
`shared` row participates in each prime-capable reference; an `fflas`
row selects FFLAS alone. Both scopes instantiate the Rust field.

Repeat `--cell LIB:OP:FIELD` to select cells. Each component supports
comma-separated alternatives and `*`. Use a decimal characteristic,
a hexadecimal binary modulus, or the field label from the table.
For example, `--cell fflas,flint:invert,solve:7` selects those dense
operations over GF(7), and `--cell 'm4rie:fgemm:0x7'` selects GF(2²)
at both widths. Paired products use the operation name `fgemm`
in the plan and result table.

The launcher uses one pinned native image. It takes the full local ID
from `--image` or resolves `GF2_BENCH_TAG` (default `gf2-bench:ref`).
Plans and timing tables begin with the image ID and the pinned library
versions, compiler flags, BLAS and configure options from the Containerfile.
Lines beginning with `#` precede the timing CSV header.
Native commands run with networking disabled and a read-only driver
mount. The launcher runs under the CPU affinity `dev/scripts/bench-pin.sh` gives it, sets
one worker, and logs the affinity and observed frequency governor.

Each paired native configuration has three interleaved samples
with one warm-up in each sample process. The table reports their mean
and range. The gf2 time is Criterion's sample mean in nanoseconds per
call from a fresh directory. The smallest mean in each complete
library sweep is marked for each field and shape, as is the smallest
mean across a complete sweep of the selected references. The gf2 row
gives its time divided by that winning reference time, labelled
`against the pinned build`. The table includes the host, operation,
field, shape, seeds, image, executable digest, entry point, budget,
status and time.
Each reference cell names its denominator build from
`benchmarks/denominators.tsv`, the result of @/issue/89934c1b. Tables written
before this result have no `denominator_build` column and stay labelled as
against the pinned build.

`--budget` sets the outer deadline per cell in seconds and defaults to
30. It covers startup, input preparation, the operation and driver
cleanup. Rectangle samples share the allowance for their configuration.
An expired deadline reports `timeout_pending`. Qualification failures
retain rows with status `qualification_failed` and skip measurement.
The launcher confirms removal of every container with separate bounded
control calls. The summary gives counts by status and measurement exits
1 on a timeout, singular input, qualification failure or driver failure.

Order-4096 dense cells time one call and distinguish REF from RREF.
The host-side `fieldmatrix_dense` benchmark uses the same one-worker
environment, affinity and monotonic wall clock as the native drivers.
It prepares the seeded inputs before starting the timer. The REF cell times
`FieldMatrix::echelon_form`, which returns `(E, rank)` without a transform.
The RREF cell times `FieldMatrix::rref`, which returns `(R, rank)`.
The dense driver also accepts `rref-with-transform` to time
`FieldMatrix::rref_with_transform`, which returns `(X, R)` with $XA = R$.
For the dense PLUQ cells over the comparison primes and the supported
binary extension fields, gf2 times
`FieldMatrix::ple` on the PLUQ cell's seeded input. These rows report that
the measured form is PLE without the column permutation applied; forming Q
would cost no field arithmetic. Reduced qualification compares PLE's rank
with the reference RREF rank, while the gf2 smoke path checks
`P · L · E = A`. GF(2) PLUQ remains unsupported because gf2 has no bit-packed
PLE; @/issue/ca69bb6f tracks that implementation.
The GF(2) arm uses packed inversion and RREF and solves with
`FieldMatrix<Fp<2>>`.
The dense `fgemm` cell over GF(2³¹−1) times gf2's `gemm` against FLINT's
`nmod_mat_mul`, the product of the `auto` rectangle configuration. Both draw
A from the cell seed and B from the seed XOR `0x1111111111111111`. FLINT
allocates its output before the timer starts; gf2's `gemm` allocates it
inside the timed call.

An independent `dense_seed` executable selects the timing seed for
inversion and solve, once per field and shape. It uses the common
row-major stream and residue basis, checks rank, and increments the
seed modulo $2^{64}$ until the matrix has full rank. Those operations
receive the same effective seed across libraries. Other operations
use the initial seed. `--seed` overrides the initial `0xC0FFEE`.
The seed probe has its own setup deadline of at least 600 seconds
and runs outside the measurement allowance. Drivers receive the
effective seed explicitly. A driver disagreement reports `singular`.

Before timing, gf2 and a native reference dump their seeded inputs and
results at reduced order. The launcher compares the residues exactly
and compares REF results by their canonical row space after checking
echelon form. FFLAS qualifies prime fields, FLINT qualifies minimal
polynomials and the dense product, M4RI and M4RIE qualify their binary fields, and NTL
qualifies GF(2³²). These drivers must be available to qualify the
corresponding gf2 cells, even when a filter omits their timings.
The plan and CSV report missing gf2 operations as `unsupported` with a
reason. Dense PLE rows retain a note describing their column-permutation
difference in the result table. The gf2 ratio uses the fastest selected reference when every
selected reference for that pair reports a time. LinBox dense rows
call its interface to FFPACK.

### Staging and verification

Run these commands from the repository root. `GF2_RECT_STAGE` names a
writable staging directory outside the tracked tree. The staging
script uses the existing pinned image. To prepare the image when needed,
use `bash benchmarks/run.sh --skip-fflas --skip-m4ri --skip-ntl --skip-bitpoly`.

```sh
./scripts/cargo-ci.sh
rust_exe=$(cargo bench --locked -p gf2-core --bench fieldmatrix_gemm --no-run --message-format=json |
    python3 -c 'import json,sys; print([item["executable"] for item in map(json.loads, sys.stdin) if item.get("executable") and item["target"]["name"] == "fieldmatrix_gemm"][-1])')
dense_tree=$(mktemp -d -p "$(dirname "$GF2_RECT_STAGE")")
git archive HEAD | tar -x -C "$dense_tree"
tools=$(dirname "$(python3 dev/scripts/repository_files.py file d37_build.py)")
PYTHONPATH="$tools" python3 -B -c 'import sys; from pathlib import Path; from d37_build import drop_test_support
drop_test_support(Path(sys.argv[1]))' "$dense_tree"
(cd "$dense_tree" && CARGO_TARGET_DIR="$dense_tree/target" python3 -B experiments/common/timed_build.py \
    -p gf2-core --bench fieldmatrix_dense)
dense_record=$(find "$dense_tree/target" -name 'fieldmatrix_dense-*.build.json')
dense_exe=${dense_record%.build.json}
bash benchmarks/stage-reference-window.sh "$GF2_RECT_STAGE" "$rust_exe" "$dense_exe"
rm -rf "$dense_tree"
image=$(cat "$GF2_RECT_STAGE/image-id.txt")
GF2_REFERENCE_GEMM="$GF2_RECT_STAGE/fieldmatrix_gemm" \
GF2_DENSE_SEED_PROBE="$GF2_RECT_STAGE/dense_seed" GF2_REFERENCE_IMAGE="$image" \
    python3 -B -m unittest discover -s benchmarks -p 'test_reference_window.py'
bash benchmarks/reference-window.sh --list --staged "$GF2_RECT_STAGE" --image "$image"
bash benchmarks/reference-window.sh --check --staged "$GF2_RECT_STAGE" --image "$image"
bash benchmarks/reference-window.sh --dense-list --budget 600 --staged "$GF2_RECT_STAGE" --image "$image" \
    --cell '*:invert,solve:7'
```

The CI gate checks formatting, lint, the workspace test build and the
fast tier. Staging compiles the native drivers and the seed probe and
copies the prime comparison configuration used to check staged grids.
For a stage without that configuration, pass its complete pinned
rectangle listing with `--rect-plan`.
The dense driver is built from an extracted commit whose manifests
`drop_test_support` edits, because the dev-dependencies of `gf2-core` give its
benches `test-support`. [`timed_build.py`](../experiments/common/timed_build.py)
records the resolved features beside the executable. Staging and every mode that
times gf2 dense cells refuse a dense driver without a matching record, and a
timed run prints the features. The rectangular driver keeps `test-support`.
The unit suite checks filtering, output metadata and the native seed
probe. The paired GEMM list prints a budget per entry point.
Qualification reports zero failed rows when the seeded inputs and every
product entry agree. The dense list gives one common advanced GF(7) seed
for both operations across the selected drivers. Use `--gf2-dense` to
supply the Rust dense driver outside the staging directory.

### Candidate builds

Build arguments of the `Containerfile` select candidate configurations
of the references; each image records its arguments, and the tables
name them. `build-triples-row.sh ROW` runs one row of
indication triples against the pinned build: the pinned build, the
candidate and the pinned build again, with five driver calls each, on
the cells `build-triples.tsv` lists for that row. It reads the staged
driver directories, image IDs and rectangle listing from
`$GF2_EXT_ROOT/3d593744`, checked against `SHA256SUMS` there. The
pinned listing supplies the expected paired rectangles and the shared
prime fields for dense driver validation. With
`build-triples-row.sh --check ROW`, the launcher verifies the checksums
and checks every staged Rust rectangle grid and reduced fixture without
containers. Without `--check` it pins itself through `dev/scripts/bench-pin.sh`, qualifies the
selected reference routes against those fixtures, and checks that each
selected dense cell appears in its driver's `--dense-list` before running
the triples. Cells the driver lists beyond the selection are ignored; a
selected cell the driver does not list stops the row with an error naming
the driver and the cell. Each driver call is capped at the
harness's 30 s cell budget; a cell beyond it is recorded as excluded.
A triple whose two pinned medians differ by more than 3 % is void and
the cell is attempted again, up to three attempts per invocation. The
row stops, listing the cells that remain, at `GF2_TRIPLES_ROW_MAX_MIN`.
A result needs a quiet host, which the caller arranges.

Every row, triple or extended, keeps one campaign folder under `$GF2_EXT_ROOT/3d593744/rows`.
The input manifest pins the host, runner and row selection, plus the
digests of `images.txt` and `SHA256SUMS` that pin the image IDs and
staged drivers. The saved job list stores the prepared commands and
seeds. A completed cell, timed, excluded or expired, is not run again. A deadline stop lists the remaining cells and exits 3. Invoking
the same row resumes those cells under the same pins, using its
append-only JSON Lines log.

#### Square BitMatrix product on k workers

The `--square-m4ri` row compares owned products of two `BitMatrix`
operands with M4RI on identical SplitMix bits, on one or more CPU sets. Each
`--cpus LIST` names a set of k CPUs on distinct physical cores within the
affinity `dev/scripts/bench-pin.sh` takes from `GF2_CCX1_CPUS`, by default
CPU 8 for this row; without `--cpus` the row takes that whole affinity. A set
spanning more than one L3 domain is labelled `cross-CCD`. Both libraries run with k
workers: gf2 with a Rayon pool of k, M4RI with `OMP_NUM_THREADS=k`.

[`square-m4ri-arms.tsv`](square-m4ri-arms.tsv) lists the gf2 arms: the driver
route, its claim, `parallel` or `observed`, and its record label. Every arm
runs one driver, built with the `parallel` feature by
`cargo bench -p gf2-core --features parallel --bench fieldmatrix_gemm --no-run`.
The default image and each M4RI variant in the image manifest of
@/issue/3d593744 supply their own headers and library. With more than one
worker the sweep adds `m4ri-openmp`, the pinned M4RI of
[`Containerfile`](Containerfile) configured with `--enable-openmp`:

```bash
podman build --build-arg M4RI_CONFIGURE_OPTIONS=--enable-openmp \
  -t gf2-bench:cand-m4ri-openmp -f benchmarks/Containerfile benchmarks/
```

Write a manifest of `label image` lines for the M4RI builds the row uses and
stage the drivers from the checkout being measured:

```bash
benchmarks/stage-square-m4ri.sh STAGE IMAGES "$FIELDMATRIX_GEMM_EXE"
```

The runtime verifies the staged image IDs and checks both inputs and every
output bit on a reduced square against scalar multiplication. Before timing
each order on each set, every route must reproduce the gf2 digests of both
inputs and the product. Run just these checks, which time nothing, with
`python3 benchmarks/square-m4ri.py STAGE IMAGES --check [--cpus LIST ...]`.
`--quick-workers K ...` runs them at the smallest order only, for each K on the
inherited affinity, which may hold fewer than K physical cores.

This command measures orders 1024, 2048 and 4096 with 1, 2, 4 and 6 workers on
CPUs 6-11 and 12 workers on CPUs 0-11. The CPU lists are for a host where these
are distinct physical cores and CPUs 6-11 share one L3 domain:

```bash
GF2_CCX1_CPUS=0-11 bash benchmarks/reference-window.sh --square-m4ri STAGE IMAGES \
  --cpus 6 --cpus 6-7 --cpus 6-9 --cpus 6-11 --cpus 0-11
```

For each order and set the sweep ranks the median of three sample means from
`mzd_mul_m4rm`, default `mzd_mul`, and explicit power-of-two cutoffs from 64
through the order, in every build. With more than one worker it adds
`mzd_mul_mp`, the four-section OpenMP product, at the default and each
cutoff. The row compares the winner with every gf2 arm over five rounds,
alternating the order. Each sample warms the operands with one call and times five
owned products including output destruction: a steady-state reading that states no
first-call cost for either library. The ratio divides the two paired
medians.

Each driver reports the threads whose scheduler run time advanced during the
timed calls, read from `/proc/self/task/*/schedstat`. gf2 also reports its
Rayon pool size, whether it was built with `parallel`, and the number of row
strips the last timed call ran on. The library stores that number in a
thread-local cell when the strips are done, in builds with `test-support`,
which every gf2-core benchmark has and the log header and rows name in the gf2
features. The store is inside the timed call, once per product, and the driver
reads the cell after the timer stops. An indication put its cost at 0.1 to
0.4 µs on products of 6 to 12 µs, on weak evidence: few rounds passed the
control, and code layout may explain it. Orders below 256 would take the count
from an untimed call.

The gf2 driver calls every product from its main thread, outside the Rayon pool,
and the log header states this as `gf2_caller`. The time of a parallel product
therefore includes handing the work to the pool and waiting for it, which a call
from a pool worker does not pay.

The row refuses a gf2 driver built without `parallel`, a gf2 arm with a pool
other than k, an `m4ri-openmp` route on other than k threads and any other build
on other than one. A `parallel` arm with a paired sample on one strip at k above
one has that cell refused with the reason
`missing evidence: serial route at pool k`; the other arms and cells are still
measured. An `observed` arm's strip count is never refused, and its label gains
the route its paired samples show, serial on one strip.

A gf2 arm on more than one but fewer than k strips is measured like any other.
Whenever a product ran on n strips with n below k, the sample in the log
carries the label `n strips on k workers`, and so does the arm's label in the
cell's JSON row and in the Markdown table that ends the run, with the fewest
strips of its paired samples. The gf2 active count is recorded only: it covers
every thread that ran, including a caller waiting outside the pool and pool
workers that woke without finding work. The M4RI count is threads started, not
threads busy: an OpenMP team keeps k threads while `mzd_mul_mp` keeps at most
four of them busy.

One invocation measures every cell, the one-worker cells included. It writes a new append-only log in the stage, headed by the
host, configuration, executable digests and invocation, and never resumes an
earlier one: a rerun measures the whole grid again. A stated result needs a
quiet host, which the caller arranges.

#### Extended-budget result rows

Rows `r2` and `r3` of `build-triples.tsv` apply the ruling in
@/issue/89934c1b and DEC-02 in @/issue/3d593744. Their fifth column
names the dense operations. The row launcher uses
`reference-window.py --dense-list --include-expired` to print the
driver commands for the reference expiry exclusions. A `dec-02:`
selection takes the named operations, listed as exclusions or not. Each build gets a call with a 600 s
budget. When it completes the first call, the runner collects four
more calls at the same budget. The explicit NTL GF(2^32) selections
run all five calls at 600 s per call. All calls of a build on a cell
run in one container.

Each cell attempt runs the pinned build once, then its candidates in
row order. The extended rows use one pinned arm, so the pinned-gap check
of the triples does not apply to them. An expiry counts as a completed
outcome for that build, and the runner continues to the next build or cell.

The log records `library`, `cell`, `cpu`, `rule`, the per-call
`budget_s`, and the `attempt` number. It records `start` and `end`
timestamps. The `builds` map gives each build's
`status` (`timed` or `expired`) and `times_ns` in call order,
with `null` for an expiry. A build has a `median_ns` when all five
calls complete. The attempt's `error` field, when
present, makes its outcomes ineligible for the result table.

## Gate coverage

`cargo-ci` validates neither the container build nor the harness
binaries. `./benchmarks/run.sh` on a host with a container runtime
validates both and writes `target/reference-benchmarks/results/<timestamp>.csv`
and `target/reference-benchmarks/host.txt`. `benchmarks/smoke.sh` builds the image and runs
the harnesses with `--warmup 0 --iters 1`, without a full timing run.

## Determinism guarantees

- Re-running with the same `--seed` produces *identical* matrices on
  every (field, op, size, regime) cell. Timing of course varies.
- The Containerfile and `image.lock` pin the base image digest,
  source tarballs and listed Debian package versions. The native
  compilation targets the build host's microarchitecture, and
  `image-id.txt` records the resulting local image ID.
- The harnesses use `clock_gettime(CLOCK_MONOTONIC)` /
  `std::chrono::steady_clock` so wall-time timings are immune to wall-
  clock adjustments mid-run.

## Running

```bash
# Build the image, capture host info, and run the matrix and bitpoly harnesses.
./benchmarks/run.sh

# Override the master seed (for cross-validation with a sibling run).
./benchmarks/run.sh --seed 0xCAFEBABEDEADBEEF

# M4RI only, single warm-up and iteration.
./benchmarks/run.sh --skip-fflas --skip-ntl --skip-bitpoly --warmup 1 --iters 1

# Paired bitpoly only, with five samples per degree and operation.
./benchmarks/run.sh --skip-build --skip-fflas --skip-m4ri --skip-ntl --iters 5

# Use Docker if podman is unavailable.
GF2_RUNTIME=docker ./benchmarks/run.sh
```

The bitpoly comparison times gf2 through the `bitpoly-ntl` binary of
[`experiments/bitpoly-ntl`](../experiments/bitpoly-ntl/src/main.rs), which
[`timed_build.py`](../experiments/common/timed_build.py) builds and checks.
It measures every NTL configuration it is given.
`--ntl-image LABEL=IMAGE:PREFIX` names an NTL install inside an image, and by
default the pinned image's `/opt/ntl-gf2x` and `/usr/local` builds.
`--ntl-prefix LABEL=DIR` names a host install. `--gf2x-prefix LABEL=DIR` adds
one configuration per host NTL built with `NTL_GF2X_LIB`, which loads that
gf2x install; `run.sh` stops if the loader resolves another one.
`--bitpoly-op` and `--bitpoly-degree` select cells, and
`--bitpoly-timeout` bounds each call, 1800 seconds by default. Before the
samples of a cell, every NTL client must reproduce the gf2 client's input
words and result, and for a trinomial the verdict of `trinomials.tsv`.
`--bitpoly-check` runs these checks alone and times nothing.

```bash
# Qualify the irreducibility cells against the image builds and a host NTL with two gf2x installs.
./benchmarks/run.sh --skip-build --skip-fflas --skip-m4ri --skip-ntl \
    --bitpoly-op is_irreducible --bitpoly-check \
    --ntl-prefix native=/opt/ntl --gf2x-prefix native=/opt/gf2x-native \
    --gf2x-prefix tuned=/opt/gf2x-tuned
```

## Prerequisites

1. **Rootless podman** installed (or Docker, with the env var set).
   `which podman` should resolve.
2. **Network access** at *build time* so the Containerfile can fetch
   the upstream tarballs. Run-time of the container itself is offline.
3. **At least ~6 GiB of free disk** for the layer cache (Givaro +
   fflas-ffpack + M4RI source trees + build artefacts).
4. **A host CPU that satisfies `-march=native`**. The `host.txt` file
   at run time captures the microarchitecture.
5. **The workspace Rust toolchain and Python 3** on the host for the bitpoly
   comparison. Python drives Cargo and checks the features of the build.

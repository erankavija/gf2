# benchmarks/ — reference reproducibility harness

This directory holds the pinned-container reference harness for the
`FieldMatrix` linear-algebra benchmarks. Matrices, build flags, library
versions and OS userspace are all pinned, so any host with a container
runtime reruns the same reference configuration. The gf2-side criterion benches
(under `crates/gf2-core/benches/`) consume the same master seed so each
matrix is identical on both sides.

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

The Containerfile compiles every C and C++ artefact with
`-O3 -march=native` so timings reflect what production code on the
target host can actually achieve. `-march=native` does mean numbers are
not portable across host CPUs — `host.txt` (in the output directory) captures the CPU model,
microarchitecture flags, and cache topology so any reader can verify
the substrate before drawing conclusions.

All run output goes to `target/reference-benchmarks/` under the repository
root (override with `GF2_BENCH_OUT`): `host.txt`, `results/`, and
`image-id.txt`, the local content-addressable id of the built image.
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

A header row is emitted by `run.sh` exactly once per file. Both
harnesses emit only data rows on stdout so they can be concatenated
without de-duplication.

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

The exact tag strings used per row are listed in the harness sources
(`benchmarks/reference/fflas_bench.cpp` and `benchmarks/reference/m4ri_bench.c`). For the gf2-side benches to
produce the *same* matrix, they must use the same SplitMix64 seed
followed by the same uniform-fill routine (one `splitmix64` call per
field element, reduced mod `p`). The reduction-into-field step is
biased only for non-power-of-two fields, but the bias is identical on
both sides.

## Coverage of `fflas_bench` and `m4ri_bench`

| Operation              | Sizes (square)       | Fields                                       | Rank regimes        |
|------------------------|----------------------|----------------------------------------------|---------------------|
| fgemm                  | 64, 256, 1024, 4096  | GF(2^31-1), GF(65521), GF(251), GF(7)         | uniform             |
| PLUQ (≡ PLE)           | 64, 256, 1024        | GF(2^31-1), GF(65521), GF(251), GF(7)         | uniform + deficient |
| RowEchelonForm         | 64, 256, 1024        | GF(2^31-1), GF(65521), GF(251), GF(7)         | uniform + deficient |
| Invert                 | 64, 256, 1024        | GF(2^31-1), GF(65521), GF(251), GF(7)         | uniform + deficient |
| Solve (Ax=b)           | 64, 256, 1024        | GF(2^31-1), GF(65521), GF(251), GF(7)         | uniform + deficient |
| CharPoly               | 64, 256              | GF(2^31-1), GF(65521), GF(251), GF(7)         | uniform             |
| MinPoly                | 64, 256, 1024        | GF(2^31-1), GF(65521), GF(251), GF(7)         | uniform             |
| M4RI mzd_mul (matmul)  | 64, 256, 1024, 4096  | GF(2)                                         | uniform + deficient |
| M4RI echelonize        | 64, 256, 1024        | GF(2)                                         | uniform + deficient |
| M4RI pluq              | 64, 256, 1024        | GF(2)                                         | uniform + deficient |
| M4RI invert            | 64, 256, 1024        | GF(2)                                         | uniform + deficient |
| M4RI solve (Ax=b)      | 64, 256, 1024        | GF(2)                                         | uniform + deficient |

`uniform`        — i.i.d. samples from the field's canonical range.
`deficient`      — exact rank `n/2`, generated as `L · R` with a shared
                   inner dimension. For `invert` and `solve` this means
                   the call hits its singular-matrix path; the timing
                   measures the work fflas-ffpack does to detect that,
                   which is the same PLUQ pass it would otherwise use
                   to compute the inverse / solution.

The harness applies a **per-cell wall-clock cap** of 30 s (configured
in `benchmarks/reference/fflas_bench.cpp` as `kCellBudgetNs`). Cells that exceed the cap
emit an `early_exit` warning on stderr and a CSV row with the
measurements taken so far; downstream consumers can filter on the
warning when comparing.

**M4RI scope exclusions.** The M4RI library does not expose a
`charpoly` or `minpoly` interface, so those operations have no M4RI
lane. `m4ri_bench` covers neither `mzd_addmul` (rectangular fgemm) nor
sparse paths.

## Paired rectangular GEMM

The Rust `fieldmatrix_gemm` executable prints the paired prime grid with
`--rect-list` and the binary grid with `--rect-binary-list`. A descriptor
contains six decimal integers, `field,m,k,n,seed_a,seed_b`. Prime descriptors give the
characteristic. Binary descriptors give the full polynomial bitmask,
including its leading bit. GF(2) uses the mask for $x$ and the packed
`BitMatrix` product. For each operand, start SplitMix64 at its seed and
consume one output per entry in row-major order. Prime fields reduce
the draw modulo their characteristic. Binary fields retain its low
degree bits in the polynomial basis.

FFLAS, FLINT, and NTL accept `--rect P M K N SEED_A SEED_B` for the
prime fields they already cover. M4RI, M4RIE, and NTL accept
`--rect-binary POLY M K N SEED_A SEED_B` for their supported binary
bases. M4RIE's GF(2⁸) uses `0x11d`. The AES basis at `0x11b` remains
a separate, Rust-only benchmark. The LinBox dense driver covers
polynomials and solving. It contributes no existing product lane.

Each paired timing includes native output allocation and release,
matching the owning Rust product. Rectangular reference rows carry
the `uniform_rect_owned` regime. Square reference sweeps reuse their
output buffers across samples.

Build the Rust benchmark with
`cargo bench --locked -p gf2-core --bench fieldmatrix_gemm --no-run`.
Pass its executable path to `python3 benchmarks/check-rect-gemm.py`,
followed by the FLINT executable and optional named paths
`--fflas`, `--m4ri`, `--m4rie`, and `--ntl`. The checker validates
both full-size cell lists and runs reduced fixtures. The reference
modes `--rect-smoke` and `--rect-binary-smoke` print one row-major
line each for A, B, and the product. The checker compares every
entry with the Rust fixtures and independently multiplies the matrices
in the specified prime field or polynomial basis.

## Bounded benchmark-window runs

`bash benchmarks/reference-window.sh RUST --image IMAGE --fflas FFLAS
--flint FLINT --ntl NTL --m4ri M4RI --m4rie M4RIE` runs the paired rectangle sweep
under the benchmark-window lock. The arguments are executable paths
built from the current checkout ahead of the window. `IMAGE` is the
full local ID of the image built from the locked references. When
`--image` is omitted, the launcher resolves `GF2_BENCH_TAG` (default
`gf2-bench:ref`) once and uses the observed immutable ID throughout.
Native commands run in that image
with the driver's directory mounted read-only and networking disabled.
The launcher propagates the lock wrapper's effective CPU affinity and
sets one thread for the reference drivers and Rust.
`python3 benchmarks/reference-window.py --list` accepts the
same paths and prints the untimed command plan after checking the
Criterion filter against its actual benchmark IDs.

The launcher repeats the reduced exact checks before measuring
rectangles. Use `--check` to run only those checks. It reads the
Criterion sample mean in nanoseconds per call from a fresh directory.
Each native row is a single measured call.
Each row gives the host, operation, field, dimensions, outer budget,
status, and measured time. The default outer budget is 30 seconds per
cell and `--budget` sets it in seconds. It covers process startup,
seed and input setup, the measured call, and driver cleanup. The
timing column covers the benchmarked operation. An expired deadline
prints `timeout_pending` with an empty timing column. Native commands
also have an in-container deadline. The launcher verifies removal
of each container with separately bounded lifecycle commands.

`bash benchmarks/reference-window.sh --dense --image IMAGE --flint FLINT` runs
the selected order-4096 cells. Supply any combination of established
dense driver paths. Inspect their operation and field selections
with `python3 benchmarks/reference-window.py --dense-list --flint FLINT`
and the same driver options. The FLINT slice includes RREF, inversion,
one-column solve, characteristic polynomial, and matrix minimal
polynomial over its existing prime fields. The table distinguishes
REF from RREF. Each timing covers one native operation. Inversion
or solve on a singular seeded input reports `singular` with an empty
timing column. The launcher explicitly passes the effective seed to
each selected input generator and checks it against completed rows.
`--seed` overrides the dense default of `0xC0FFEE`. A common seed
starts the same stream. Matching matrix entries also require matching
draw order, residue encoding, and any driver-specific preconditioning.
M4RIE prepares the bit-sliced input before the PLUQ timer and checks
rank before the inversion timer. Both steps count toward the outer
deadline. LinBox's dense operations delegate to FFPACK, so its rows
identify the LinBox interface to that backend.

Use `--all` as the first launcher argument and add `--linbox LINBOX`
to run both grids under one lock. Completed, singular, and expired
cells retain their rows. An incomplete rectangle measurement still
allows the dense measurements to run. Failed qualification or
unconfirmed container cleanup ends the run.

The paired grid has 56 cells including Rust. The dense grid has 106.
At the default 30-second cap, their measurement allowances alone
total 28 and 53 minutes respectively. Qualification and bounded
container recovery are additional. Queue the combined run for a
window sized for both grids.

To build the local pinned image without timing any cells, run
`bash benchmarks/run.sh --skip-fflas --skip-m4ri --skip-ntl`.
Build the current checkout's native drivers with the existing
`benchmarks/reference/Makefile` in that image. Copy the reference
sources to a writable staging directory outside the tracked tree,
mount it in the container, and run
`make fflas_bench flint_bench linbox_bench m4ri_bench m4rie_bench ntl_bench`
there. Build `fieldmatrix_gemm` on the host with the `cargo bench
--no-run` command above. The launcher needs those executable paths,
a local rootless Podman installation, and the pinned image.

## Gate coverage

`cargo-ci` validates neither the container build nor the harness
binaries. `./benchmarks/run.sh` on a host with a container runtime
validates both and writes `target/reference-benchmarks/results/<timestamp>.csv`
and `target/reference-benchmarks/host.txt`. `benchmarks/smoke.sh` builds the image and runs
the harnesses with `--warmup 0 --iters 1`, without a full timing run.

## Determinism guarantees

- Re-running with the same `--seed` produces *identical* matrices on
  every (field, op, size, regime) cell. Timing of course varies.
- Re-building the image from the pinned Containerfile + `image.lock`
  on the **same host** produces an identical local image-id (recorded
  in `image-id.txt`); cross-host the digest will differ because
  every C/C++ object is built with `-O3 -march=native` and is therefore
  microarchitecture-specific. The library-source pins (base-image
  digest, tarball sha256s, Debian apt versions) are reproducible across
  hosts; only the final compiled binaries' content-id is host-specific.
  Debian's stable-release semantics guarantee no apt-side drift within
  bookworm's lifetime.
- The harnesses use `clock_gettime(CLOCK_MONOTONIC)` /
  `std::chrono::steady_clock` so wall-time timings are immune to wall-
  clock adjustments mid-run.

## Running

```bash
# Default: build the image (if not already built), capture host info,
# run both harnesses, write target/reference-benchmarks/results/<timestamp>.csv.
./benchmarks/run.sh

# Override the master seed (for cross-validation with a sibling run).
./benchmarks/run.sh --seed 0xCAFEBABEDEADBEEF

# CI smoke run: M4RI only, single warm-up + iter.
GF2_BENCH_WARMUP=1 GF2_BENCH_ITERS=1 ./benchmarks/run.sh --skip-fflas

# Use Docker if podman is unavailable.
GF2_RUNTIME=docker ./benchmarks/run.sh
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

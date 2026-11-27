# GF(p^n) comparison fixtures and gf2 arm

This experiment implements @/issue/96df996c. Its grid originates in the
`frozen-grid` contract of @/issue/47c1538f, in
[the epic plan](../../.jit/docs/47c1538f-gfpn-sota-gaps/plan.md).
The plan's `reference-selection` contract defines eligibility and timing;
`evidence-placement` defines where executable builds and campaign records live.

[`src/grid.rs`](src/grid.rs) is the authoritative machine-readable source for
field presentations, operations, shapes, regimes, output contracts and budgets.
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
| `rref/m256-n512-full-rank` | A: 256×512 | canonical R from (X,R) = A.rref(), X A = R |
| `rref/n256-r128` | A: 256×256 | canonical R from (X,R) = A.rref(), X A = R |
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
- `core-set`: Pinned set from GF2_CCX1_CPUS (ccx1-bench-flock.sh default); gf2 uses its default workers for that set; references run at one worker and at the set size.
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

The arm emits one JSON line with `cell`, `calls`, `total_ns` and `ns_per_call`.
The default `--min-sample-ms 0` runs exactly once. Otherwise the first output
is written, and calls repeat until their accumulated measured duration reaches
the requested minimum. `--workers N` builds a Rayon pool with N positive
workers; absent that option, gf2 uses its global default pool. CPU affinity is
the invoking driver's responsibility. A run outside the benchmark window is
an indication, not a stated performance result.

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
`gf2_core::bench_seed`, enabled through gf2-core's `test-support` feature.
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

Every arm dispatch first certifies its exact `ConstQuotient<d,C>` presentation
with `ConstQuotient::extension()` and fails on a rejected modulus. The timed
region is the shipped public operation on pre-imported native operands, with
default settings. Import, conversions, result projection, output writing,
worker-pool setup and result destruction are excluded. Dense `rref` times the
whole `A.rref()` call, which returns (X,R) satisfying XA = R, and writes R.
The arm calls `gemm`, `ple`, `rref`, `inv`, `solve`, `charpoly`, `minpoly`, or
the sparse `matvec`, `matmat`, `matmul`, `rref` directly.

Outputs use the same encoding, with shapes and per-file digests in
`output.json`. Dense product outputs are `C.bin`, reduced forms `R.bin`,
inverses `inverse.bin`, solutions `x.bin`, and sparse matvec results `y.bin`.
`charpoly` and `minpoly` write `coefficients.bin`: monic coefficients,
constant first, d coordinates each. Sparse products and sparse reduced forms
write `C` or `R` as canonical CSR. PLE writes `rank.txt`, `P.bin`, `L.bin` and
`E.bin`, with rank also in the manifest. `P.bin` has one u64 per row: P[i] is
the source row moved to destination row i, so (P M)[i,:] = M[P[i],:]. The
factorisation satisfies A = P L E, with L of shape m×r, E of shape r×n, unit
lower-trapezoidal L and increasing echelon pivot columns in E. Reference
factors may differ; validity requires the prescribed rank and reconstruction,
not coefficient equality of arbitrary valid factors.

Fast-tier tests use small versions of the same constructions and check exact
ranks, inverse identities, degree-8 minimal polynomials, all output contracts,
field certification, serialization and seed reproducibility. Full-size fixture
generation and reference-library installation are unnecessary for those tests.

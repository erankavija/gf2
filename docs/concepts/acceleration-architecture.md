# Acceleration architecture

gf2 binds SIMD kernels at run time, uses HIP kernels selected by the caller
or simulation executor, and uses Rayon for independent work. These paths
have scalar or CPU equivalents with the same observable result within their
declared numerical contract
(`@/inv/backend-behavioral-equivalence`).
Hardware requirements and the Cargo features that enable each path are listed
in [Supported configurations](../reference/supported-configurations.md).

## Crate layering

Production `unsafe` code lives in `gf2-kernels-simd` and `gf2-kernels-hip`,
apart from the layout views the invariant names as exceptions
(`@/inv/unsafe-kernel-isolation`). Both kernel crates expose safe entry points, and the
library crates decide when to call them:

| Layer | SIMD | HIP |
|---|---|---|
| Kernels | `gf2-kernels-simd`: `#[target_feature]` kernels behind safe detection | `gf2-kernels-hip`: device code, FFI, and the `host` resource layer |
| Selection | `gf2-core`, `gf2-coding`, `gf2-algebra` | `gf2-coding`, `gf2-algebra`, `gf2-sim` |
| Fallback policy | per bundle, at detection | per consumer |

`gf2-core` links `gf2-kernels-simd` in every build; its `simd` feature gates
only detection and dispatch.

## SIMD dispatch

Each kernel family of `gf2-kernels-simd` exports a `detect` function that
returns `Option` of its accelerated kernels, usually a bundle of function
pointers such as `LogicalFns` for bitwise and population-count operations or
`gf2m_batch::Gf2mBatchFns` for batched $\mathrm{GF}(2^m)$ multiplication.
`None` means the host lacks an instruction set extension the kernels require,
and the caller runs its scalar code. The consuming crate keeps the result: the
layered and quasi-cyclic LDPC decoders in the decoder they construct, the
others in a process-wide static that probes the CPU once per process. In
`gf2-core` the statics sit behind `maybe_*` accessors (`maybe_simd`,
`maybe_gf2m_batch`, `maybe_fp_small` and their siblings); `gf2-coding` holds
its own for the LLR, modem, BCH-encode and LDPC-lane bundles, and
`gf2-algebra` for the bipedal bundle.

Bundles are detected independently. A host can bind the logical bundle and
lack the extensions of the $\mathrm{GF}(2^m)$ batch bundle, in which case bit
operations run vectorized and $\mathrm{GF}(2^m)$ batches run scalar.

### Route selection

Where a route depends on operand shape, a selector decides whether the
detected bundle is used:

- **Bit-backend threshold.** The word operations of `gf2_core::kernels::ops`
  route to the bundle from the narrowest vector width in 64-bit words over
  the bundles compiled for the target, four on x86_64 where AVX2 is the only
  bundle, and NOT from two widths; `gf2_core::kernels::select_backend_for_size`
  reports the one-width boundary, a compile-time constant. The `resolve_*`
  functions of `gf2_core::kernels::ops` route from the detected bundle's own
  width. `Routes::with_bit_backend` selects a kernel family for a comparison.
- **Compile-time word thresholds.** `gf2_core::matrix::matvec_route` compares
  a word count with the conservative constant. A runtime profile does not
  move this boundary.
- **Runtime tuning selectors.** Algorithm schedules (polynomial arithmetic, BCH encode family,
  parallel thresholds, LDPC batch decode route) read the process-wide tuning
  authority in `gf2_core::tuning`. `tuning::install` accepts one `PreparedEnvelope` of
  crate-owned sections (`CoreTuning`, `CodingTuning`, `AlgebraTuning`) before
  first access; a section read before installation resolves to its owner's
  conservative defaults for the rest of the process.

Owned products over one-word and byte-wide binary extension carriers of
degrees 2 through 8 can use a row-major route after panel selection and
before transposing the right operand.
For comparisons, `Routes::with_skinny_output` selects the shape limits or
forces one route. `Routes::with_skinny_bytes` sets the working-set budget
for the same call.

- **Degrees 2 through 7.** The shared packed Newton–John route reuses
  right-row tables across output rows and builds them in cache-sized groups.
  By default, `Automatic` checks that a word-rounded output row fits in one
  cache line, one row table fits in half of L1 data cache, and enough left
  rows reuse each table to amortize construction. `SkinnyOutput::Force` also handles
  wider outputs by tiling them (@/issue/a6610fce).
  If the shared route declines, `Automatic` can also admit byte-carrier squares.
  When the right operand fits in half of the private-cache budget, the
  single-coefficient plan derives its column limit and table budget from the
  slab limit, which defaults to half of private L1 data cache. Larger
  squares use the widest group of coefficients that fits a byte index,
  amortizes table construction and fits the cache budget. When only one
  coefficient fits a byte, the tiled table must also move fewer bytes
  than the two nibble lookups per result lane. At that width, a product
  can use interpolation over a proper subfield or reconstruction from
  coprime polynomial residues and the leading coefficient. Both routes
  require all extension tables to fit the same cache limits. The private-cache
  budget defaults to the size of private L2, and the grouped table slab
  defaults to a quarter of that cache (@/issue/3eeb57f6).
- **Degree 8, one-word carrier.** `SkinnyOutput::Force` pads eligible short right
  rows to one AVX2 byte strip and widens only the logical output columns.
  A padded vector pass costs the same for every live column count, while the
  scalar tail pays per live column. By default, `Automatic` pads every nonempty
  output narrower than one strip when the padded scratch fits in the packed
  left operand's size.
  `Baseline` uses the regular byte product, which uses the scalar byte kernel
  when AVX2 is unavailable. The padding comparison is in `@/issue/e5797469`.

Mersenne31 products and Schur updates use the same AVX2 strip kernel after
panel selection. Owned products pack adjacent right-hand columns directly.
Schur updates pack those columns from the transposed operand. By default,
`Automatic` requires at least two left rows, four inner coefficients and one
eight-column output strip. The L1 space beside a packed right strip sets the
row batch size, rounded down to a power of two and capped by the matrix
height. Two vector accumulators hold each row's sums. Half the vector
registers are available for sums, giving a four-row block on x86-64. The
kernel folds every four products and also handles a trailing pair or single
row.

The planner packs one full-depth strip at a time when the output fits one
panel and the entire padded right operand fits the L2 budget. Wider or deeper
products pack column panels in depth slabs, carrying canonical partial sums
in the destination between slabs (`@/issue/ad2a128e`).

The default panel width is at most $g\lfloor H_1/(f g s)\rfloor$ columns, where
$g$ is the strip width, $f$ the fold group size and $s$ the source residue
size in bytes. The `slab_bytes` extent of `SkinnyOutput::Force` sets $H_1$ for the source rows
and the kernel slab, defaulting to half of private L1 data cache.
`Routes::with_skinny_bytes` bounds the resident packed right block, defaulting to half of
private L2. A tight budget narrows the panel until one fold group fits.
The panel width then determines how many depth rows fit.
`SkinnyLimits::with_max_cols` sets the panel width limit and caps the whole
output in `SkinnyOutput::Admit`.
`SkinnyOutput::Force` bypasses the automatic shape limits and can stream a
single strip at partial-group depths when L2 fits at least one packed row
and the kernel slab fits in L1. `Baseline` selects the transposed AVX2 dot
product. Hosts without AVX2 use the scalar product (`@/issue/0d6bb452`).

The `CodingTuning` section carries an `encode` family for BCH batch encoding
and a `decode` family for LDPC batch decoding, whose canonical selectors
are defined by [`DecodeSelectors`](../../crates/gf2-coding/src/tuning.rs). `LdpcBatchDecoder` gives each wave of a batch a route through
`gf2_coding::ldpc::decide_batch_route`: the lane kernels of
`gf2_kernels_simd::ldpc_lanes`, frame by frame on `QcDecoder` over the kernels
of `gf2_kernels_simd::ldpc_qc`, or frame by frame on `LdpcDecoder`. The
conditions are in
[Route LDPC batch decoding](../how-to/select-acceleration.md#route-ldpc-batch-decoding).
`granules_per_task` sizes the tasks of `PooledBatchDecoder`
([Parallelism](#parallelism)).

Route reporters run the dispatcher's own selector and report its decision
without executing it: `gf2_core::matrix::matvec_route`,
`gf2_core::alg::m4rm::m4rm_schedule_route` and
`gf2_core::reference::prime_gemm_route::<Fp<P, M>>`, and
`LdpcBatchDecoder::batch_route` for a wave of LDPC frames.
`gf2_core::field::panel_gemm::panel_route` reports the owned extension-field
product's per-cell or panel route for a field sample, shape and
`PanelThreshold`. A panel result includes its algorithm, base-product
count and whether the products can run concurrently. `fused_panel_route`
in the same module applies the view-product policy, and
`gf2_core::field::matrix::fused_gemm_axpy_route` reports its per-cell or
whole-product decision.

Hot loops that repeat one operation width resolve the route once, as
`gf2_core::kernels::ops::resolve_xor_inplace` does for row XOR.

### Equivalence evidence

SIMD and scalar routes run shared behavioral suites, for example
[`tests/simd_equiv/`](../../crates/gf2-core/tests/simd_equiv/mod.rs) and
[`popcount_routes.rs`](../../crates/gf2-core/tests/popcount_routes.rs) in
`gf2-core`. The scalar lane runs unit tests in modules that switch on
`simd` or use their dispatch functions and field hooks. It also runs eligible
integration targets that use those interfaces, check the feature themselves,
or share the SIMD/scalar equivalence driver. Selection takes place at each
invocation. The packages build together with their default features minus
`simd`. The script prints their resolved features, including dev-dependencies,
and fails if any workspace package in the build enables `simd`.
Inspect the selection without a build with
[`scripts/scalar-lane-tests.sh --list-selection`](../../scripts/scalar-lane-tests.sh).

## HIP backend

`gf2-kernels-hip` holds the device kernels, listed in its
[crate documentation](../../crates/gf2-kernels-hip/src/lib.rs), and a `host`
layer for device resources, including `HipStreamPool`, `DeviceBuffer`, and
`PinnedHostBuffer`. `GfxTarget::detect` matches the device's `gcnArchName`
against the architecture of the linked kernels.

A GPU path runs only when the caller or the pipeline configuration selects it.
`HipError::is_recoverable` divides the failure vocabulary into recoverable
cases (device memory exhaustion, an unsupported architecture) and
fatal ones, and the consumers differ in how they act on it:

- `gf2_sim::gpu::map_hip_error` maps recoverable errors to
  `RecoverableError` and fatal ones to `FatalError`.
  `gf2_sim::executor::failure::dispatch_with_fallback` then runs the stage's
  CPU fallback for a recoverable error, or, with `PipelineConfig::strict_gpu`,
  promotes out-of-memory to fatal. A fatal error writes a JSON diagnostic dump
  and aborts the run (`@/inv/accelerator-safe-fallback`).
- The BCH batch syndrome evaluator in `gf2-coding` computes rows on the CPU
  after a recoverable error and returns the fatal ones as `BchError::Device`.
- The GPU BCJR product decoder uses CPU BCJR when device setup fails
  recoverably, and keeps the engine it starts with. `TurboDecoder::with_config`
  returns other setup failures, and `TurboDecoder::try_decode` every device
  failure of a decode, as `TurboDecoderError::Device`. `TurboDecoder::decode`
  and its `SoftDecoder` methods `decode_soft` and `decode_soft_with_result`
  panic on them.
- The `gf2_algebra::gpu` batch permanent functions return HIP errors to the
  caller, which chooses whether to retry or use a CPU backend.

### Hybrid executor

In `gf2-sim`, every stage declares an `ExecutionClass` (`CpuOnly`, `GpuOnly`,
`Hybrid`), and a `GpuOnly` stage a CPU fallback. The `Scheduler` builds a rayon pool of
`parallelism` threads and, with the `hip` feature, one HIP stream per worker.
Each worker owns a strided partition of the frame indices and processes it in
batches: it prepares batch `N+1` on the CPU while batch `N` runs on its own
stream, synchronizing per stream rather than per device.
[`gpu_hybrid.rs`](../../crates/gf2-sim/examples/gpu_hybrid.rs) runs one chain
on both paths and compares the results.

## Parallelism

Each crate's `parallel` feature fans independent work out over rayon, with
the fan-out threshold or chunk size read from a tuning selector where one
exists. Examples are extension-field batch arithmetic in `gf2-core` above
two full `soa_batch.parallel_chunk_len` chunks, and
`permanent_bipedal3_parallel` in
`gf2-algebra`, which splits the Gray-code subset walk into chunks of
`permanent.gray_chunk_subsets` subsets. Library calls use the current rayon
pool. `RAYON_NUM_THREADS` sizes the global pool, and `gf2-sim` builds its
own pool from `parallelism`.

Packed GF(2) products test skinny-output admission before selecting M4RM or
Rayon row strips. By default, at least 64 rows and 64 inner bits amortize
the transpose, the output fits in one word, and the grouped transposed columns
fit in half the L1 data cache. AVX2 groups four columns and scalar execution
uses one. Admitted products run serially, including through the `BitMatrix`
multiplication operator and `CpuBackend::matmul`.
`Routes::with_skinny_output` can override the bounds, force parity
across multiple output words, or select baseline M4RM (@/issue/0598cfec).

For M4RM, a worker builds a group of tables by doubling. Each output row
reads one packed window of the left operand and combines the indexed table
entries in a single XOR pass. The
[product schedule](../../crates/gf2-core/src/alg/m4rm.rs) sizes groups and
row blocks from the output stride, selected vector width and per-core caches.
For comparisons, `Routes::with_m4rm` overrides
the inner columns per table, tables per group and output rows per block.

With the `parallel` feature, the `BitMatrix` multiplication operator and
`CpuBackend::matmul` partition output rows into independent strips on the
current Rayon pool. The candidate is the most strips, up to one per worker, for
which the estimated output reads and writes of each strip across all groups
cover its own table builds. A single inner column uses direct row XOR and
builds no tables, and each strip initializes at least the L2 capacity.

The product is split into those $n$ strips only if the lookup work that leaves
the caller exceeds the cost of the hand-over:

$$W \cdot \frac{n - 1}{n} > h \cdot \text{workers} \cdot \text{L1d}$$

$W$ counts one lookup per output row and table, in equivalent bytes of
cache reads. For an output row of $w$ words and a cache line of $L$ words,
each lookup costs $\max(\lceil w/L\rceil, Q(w)/Q(L))$ lines. The first
term counts lines read. The second accounts for the shift, mask and stride
multiply used to locate an entry, then one access per vector and per
remaining word (@/issue/072c2e63).

$$Q(t) = 3 + \lfloor t/v(t)\rfloor + (t \bmod v(t))$$

Here $v(t)$ is the selected vector width in words at stride $t$, or one
for scalar execution. Direct row XOR and a forced
`BitBackend::SimdFrom` threshold use the line count alone. The same
fallback applies outside the supported cache geometry, which requires
whole words per line and a line size in bytes that fits in 32 bits.

The right side models the cost of using the pool. Each hand-over costs
one L1 data cache of reads per worker. A caller on
a worker of the current pool pays for waking the workers and for waiting for the
last strip, $h = 2$. A caller outside the pool also pays for its own wake-up,
$h = 3$. The cost grows with the pool, so a small product can run in
parallel on a small pool and serially on a larger one.

A pool of one worker runs serially, and `alg::m4rm::multiply` always runs on
the calling thread. For tests and comparisons,
[`M4rmSplit::AtLeastWorkerBytes`](../../crates/gf2-core/src/reference.rs)
replaces the strip minimum and the hand-over condition for one product.

Results do not depend on worker count or scheduling
(`@/inv/deterministic-seeded-execution`):

- Library reductions combine exact finite-field or integer values, so their
  order does not change the result.
- In `gf2-sim`, an SNR point has one ChaCha20 stream, whose key `point_key`
  derives from the seed and the point's Es/N0. The global frame index `g`
  draws from position `frame_word_pos(g)`. A frame's noise and decode outcome
  are therefore independent of the worker that runs it and of the other points
  of the sweep, and per-worker counters reduce in worker-index order.

The `gf2-sim` [crate documentation](../../crates/gf2-sim/src/lib.rs) states
which result columns are byte-identical across worker counts, across
checkpoint resume and between CPU and GPU runs, and names the tests that check them.
The `gpu_*_byte_identity.rs` tests in the same directory compare the CPU and
GPU stages.

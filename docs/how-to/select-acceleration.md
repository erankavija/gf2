# Select SIMD, GPU and parallel execution

This page enables and checks the SIMD, HIP and rayon paths for `gf2-core` and
`gf2-coding` workloads. The dispatch model is in
[Acceleration architecture](../concepts/acceleration-architecture.md); CPU and
GPU requirements and each crate's feature defaults are in
[Supported configurations](../reference/supported-configurations.md).

## Enable the features

Each path is a Cargo feature; `gf2-core`'s `simd` is on by default:

```toml
[dependencies]
gf2-core = { git = "https://github.com/erankavija/gf2", features = ["parallel"] }
gf2-coding = { git = "https://github.com/erankavija/gf2", features = ["parallel", "hip"] }
```

Cargo unifies features across the build, so a feature that any dependency
enables in `gf2-core` applies to every user of `gf2-core`. `hip` requires
ROCm at build time
([workspace exclusion](../reference/supported-configurations.md#workspace-exclusion)).

## SIMD

### Select the instruction set

No build option selects an instruction set. Each kernel bundle probes the CPU
on first use and binds for the life of the process, or leaves its operations
on scalar code
([SIMD dispatch](../concepts/acceleration-architecture.md#simd-dispatch)).
In `gf2-core` and for `gf2-coding`'s LLR operations, detection runs only with
the `simd` feature; the `gf2-coding` Gray-QAM demapper and BCH encode kernels
detect in every build. The `avx2` and `avx512` features of `gf2-kernels-simd`
gate no code. To pin scalar code on a SIMD-capable host, build `gf2-core` with
`default-features = false` and no dependency enabling `gf2-core/simd` (for
`gf2-coding`, `default-features = false` as well), construct the demapper with
`FastGrayQamDemapper::new_with_scalar_kernel`, and for BCH encoding install a
coding tuning section whose `bitslice_interleaved_min_batch` and
`clmul_fold_min_batch` are `usize::MAX`. The default section selects those two
families, which run the detected BCH encode kernels.

`RUSTFLAGS="-C target-cpu=native"` lets the compiler use the build host's
extensions in code outside the dispatched kernels and produces a binary that
requires those extensions.

### Check what the host binds

The bundle accessors in `gf2_core::kernels::simd` return `None` when the host
lacks an extension the bundle requires, and the route reporters return the
arm a selector picks for an operand size. `matvec_route` reports the
word-count comparison alone; the dispatcher runs scalar code when the bundle
is absent:

```rust
use gf2_core::kernels::simd::{maybe_gf2m_batch, maybe_simd};
use gf2_core::kernels::Backend;
use gf2_core::matrix::matvec_route;

println!("logical bundle: {:?}", maybe_simd().map(|backend| backend.name()));
println!("GF(2^m) batch bundle: {}", maybe_gf2m_batch().is_some());
println!("BitMatrix::matvec at 16 words per row: {:?}", matvec_route(16));
```

The [route selection](../concepts/acceleration-architecture.md#route-selection)
section lists the other reporters.

### Install a tuning profile

The matrix-vector word threshold and SIMD field-vector dot-product scratch
length are compiled into the library. Classical GEMM tiles derive from the
shape, the element size and the per-core L2, with no setting.
`gemm_winograd` peels a level when the half dimension $h$ meets
$h^2 s \ge L_2/2$ for $s$-byte elements and the field's own product takes
no subcubic route at that shape, such as the bit-sliced $\mathbb{F}_{2^8}$
product. Tests and comparisons select the scalar or SIMD matrix-vector lane
per call with `gf2_core::reference::matvec`.
The tuning envelope applies process-wide to runtime selectors.
`gf2_core::tuning::install` accepts one envelope, once, before the first
tuning read; after a read it returns `AlreadyResolved`, and the process keeps
the conservative defaults.
Insert every section the process needs into that one envelope.

To install the committed conservative `gf2-core` profile, enable `gf2-core`'s
`tuning-profile` feature and decode
`crates/gf2-core/data/tuning-profiles/conservative.json`. A calibrated profile
records the CPU model and toolchain it was measured on in its `measurement`
object, and `from_json` rejects one whose harness schema the codec does not
support.

```rust
use gf2_core::tuning::{self, CoreTuning, CoreTuningCodec, ProfileRegistryBuilder};

let registry = ProfileRegistryBuilder::new()
    .register::<CoreTuning, CoreTuningCodec>()?
    .build()?;
tuning::install(registry.from_json(&std::fs::read_to_string(profile_path)?)?)?;
```

### Tune extension-field matrix routes

For an individual dense product over `QuadraticExt`, `CubicExt`, an element
of `QuotientField`, or `ConstQuotient`, pass `PanelThreshold::MinVolume(v)`
to `gf2_core::field::matrix::gemm_with_panel_threshold` to set the inclusive
threshold on $mkn$. Use `MinVolume(0)` to admit panels at every non-empty
shape, or `Generic` to force per-cell arithmetic. `Karatsuba` and
`EvaluationInterpolation` force their named panel algorithms. Evaluation
requires at least $2d-2$ distinct points in the prime subfield, with $d$
the degree over the immediate base. The view-writing and fused
`*_with_panel_threshold` functions take the same overrides.
[`PanelThreshold`](../../crates/gf2-core/src/field/panel_gemm.rs),
[`field::matrix`](../../crates/gf2-core/src/field/matrix.rs)

```rust
use gf2_core::field::matrix::gemm_with_panel_threshold;
use gf2_core::field::panel_gemm::PanelThreshold;

let product = gemm_with_panel_threshold(&a, &b, PanelThreshold::Generic);
```

For process-wide settings, start with `gf2_core::tuning::CoreSelectors::CONSERVATIVE`
and set the relevant families before building a section with
`CoreTuning::from_selectors`. Insert it into the envelope before calling
`tuning::install`. In a JSON profile for `CoreTuning`, use the corresponding
field names.

| Setting | Selector | Profile field |
|---|---|---|
| Retained panel workspace and per-buffer scratch limits | `GemmSelectors::with_panel_workspace_retention_bytes` | `gemm.panel_workspace_retention_bytes` |
| Packed word-prime matvec stack budget | `GemmSelectors::with_word_matvec_stack_bytes` | `gemm.word_matvec_stack_bytes` |

For comparisons, [`gf2_core::reference::Routes`](../../crates/gf2-core/src/reference.rs)
selects an execution for a single operation. For example, use
`Routes::AUTOMATIC.with_pivot_products(PivotProducts::Direct).on(&a).rref()`
to exercise direct sparse pivot products. Use `with_panel_batch_cap` to limit
staged Karatsuba pairs or `with_skinny_bytes` to limit the packed working set
for skinny product admission. `SkinnyOutput::Force` bypasses admission.
Forced Newton–John uses its slab budget with room for at least one word's table.

A tower configuration can supply a power-basis generator to
`ConstQuotient::for_tower`. This lets owned GEMM, dense PLE, RREF, inverse,
vector solve and the characteristic and minimal polynomials, forward CSR
products, sparse-times-sparse products and sparse RREF use a compiled flat
quotient over the prime field. Batched solve
can use flat PLE for its factorization. The flat carrier uses the tower's
resource marker and results return in tower coordinates. Automatic selection
prices the basis change at absolute degree $d$ as follows.

- **Owned GEMM.** The flat panels must be admitted and the product volume
  must cover at least $d$ times the combined input and output entries.
  The work estimate divides prime-field product work by the kernel's lane
  width. When serial flat panels replace tower panels, the estimate credits
  the intermediate gathers and base products saved by the change.
  [`field::flat`](../../crates/gf2-core/src/field/flat.rs),
  [`field::matrix`](../../crates/gf2-core/src/field/matrix.rs)
- **Dense elimination.** The estimate multiplies the number of input entries
  by the maximum pivot count, then weighs that work against the number of
  entries converted for the input and operation-specific outputs.
  [`field::flat`](../../crates/gf2-core/src/field/flat.rs),
  [`field::ple`](../../crates/gf2-core/src/field/ple.rs),
  [`field::inverse`](../../crates/gf2-core/src/field/inverse.rs),
  [`field::charpoly`](../../crates/gf2-core/src/field/charpoly.rs)
- **Sparse products and RREF.** Products require at least $3d$ pairs, one
  per coordinate across two operands and a result. They compare the pair
  count against converted entries, using the average right-hand row weight
  to estimate pairs for sparse-times-sparse. Each pair counts as one unit
  when the flat packed table is eligible within the resource budget and
  $d^2$ units otherwise. RREF estimates pivot-row width from average row
  occupancy. When the average exceeds two and nonzeros outnumber columns,
  the estimate also allows a tail as wide as the columns in excess of rows.
  It counts the estimated width less the $d^2$ pivot-map cost per nonzero
  and prices conversion at twice the input nonzeros.
  [`field::flat`](../../crates/gf2-core/src/field/flat.rs),
  [`field::sparse_matrix`](../../crates/gf2-core/src/field/sparse_matrix.rs)

After the setup allowance, the per-entry budget must cover $d$ for a
coordinate permutation or $d^2$ for a general basis map. General maps use
packed lanes when a full coordinate sum fits and dense maps otherwise.
Permutations can gather directly into GEMM panels or fuse conversion with
forward convolution. A converted tower matvec that skips fused convolution
computes CSR dots in the flat basis and converts the results back.
[`field::flat`](../../crates/gf2-core/src/field/flat.rs)

Choose the [resource policy](../../crates/gf2-core/src/field/resources.rs)
on the base field. `Ordinary` admits packed powers up to the private L2
capacity. `Prepare` admits every eligible table. `Prohibit` excludes these
tables and retained convolution packings. The field presentation determines
the decoder for an admitted table.
[`SpFieldMatrix`](../../crates/gf2-core/src/field/sparse_matrix.rs)

For tests and comparisons, [`gf2_core::reference::Routes`](../../crates/gf2-core/src/reference.rs)
selects an algorithm for one call, including nested operations. Use
`with_table_budget(Some(bytes))` to replace the packed-power budget under
`Ordinary` or `Prepare`. A one-byte cap excludes packed powers and still
allows polynomial convolution. To skip convolution in forward sparse
products, use `with_sparse_forward(SparseForward::Native)`. To start
sparse-times-sparse selection at the decoded power table, use
`with_sparse_product(SparseProduct::Unpacked)`. The `Table` and `Carrier`
routes force the decoded table when eligible or carrier arithmetic,
respectively. All reference routes respect `Prohibit`.

### Admit the BCH encode families

The `gf2-coding` section, `CodingTuning`, holds two selector families:
`encode` for BCH batch encoding and `decode` for LDPC batch decoding
([Route LDPC batch decoding](#route-ldpc-batch-decoding)). With no section
installed, single-message and batch BCH encoding take the family the
host's kernel bundle offers: the carry-less-multiply fold where
`gf2_kernels_simd::bch_encode` detects PCLMULQDQ, the table remainder
otherwise, each from the bounds where its step shape is whole (one 32-bit
table block of redundancy, one 64-frame lane group for the bit-sliced family).
An installed `CodingTuning` moves those bounds. Every family writes the same
codeword bits ([algorithm families](../../crates/gf2-coding/src/bch/encode.rs)).
The sample sets the `encode` family and takes the `decode` family from the
default section:

```rust
use gf2_coding::tuning::{CodingSelectors, CodingTuning, EncodeSelectors};
use gf2_core::tuning::{self, CompiledProfileProvenance, PreparedEnvelope, ProfileId};

// Table family from redundancy 32 at any batch length; bit-sliced and fold
// families from 64 messages per batch.
let encode = EncodeSelectors::new(32, 1, 64, 64);
let id = ProfileId::parse("bch-encode-local")?;
let prepared = PreparedEnvelope::compiled(id.clone(), CompiledProfileProvenance { artifact_id: id })
    .insert(CodingTuning::from_selectors(CodingSelectors {
        encode,
        ..CodingSelectors::CONSERVATIVE
    }))?
    .build()?;
tuning::install(prepared)?;
```

Construct the code and its `LayoutView` after installation. Import
`gf2_coding::traits::block::BatchEncoder`, prepare scratch with
`code.encode_workspace()?`, and call `code.encode_batch_into(&messages,
&mut workspace, &mut codewords)?`. `selected_encode_family(batch_len)` reports
the family in that code's declared layout; no encode call forces a family.

### Route LDPC batch decoding

`BatchSoftDecoder` decodes a batch of frames, each a slice of `f32` LLRs, into
caller-provided `BitVec` words and `DecodeIntoResult`s in input order. Its scope
is soft-decision whole-frame block decoding. `LdpcBatchDecoder` implements it
for `gf2-coding`'s LDPC codes in waves of eight frames (`LANES`), each frame
stopping as the single-frame decoder `LdpcDecoder` stops it. Each wave takes
one of the routes
[`BatchRoute`](../../crates/gf2-coding/src/ldpc/route.rs) names:

- `Lane` runs the wave in the lane kernels, one frame per lane. The kernels are
  the AVX2 ones when `gf2-coding` is built with the `simd` feature and the host
  reports AVX2, and the portable ones otherwise; the two backends write the
  same bits.
- `Qc` decodes each frame on `QcDecoder`, in its AVX2 kernel when `gf2-coding`
  is built with the `simd` feature and the host reports AVX2, and in its
  portable kernel otherwise; the two write the same bits.
- `SingleFrame` decodes each frame on `LdpcDecoder`.

The route follows from the algorithm and the decode family of the coding
section. A wave takes `Lane` when the algorithm is of the min-sum family
(`MinSum`, `NormalizedMinSum`, `OffsetMinSum`), the wave holds at least
`lane_min_frames` frames, the code has at most `lane_max_edges`
Tanner-graph edges, and configured decode concurrency is at most
`lane_max_workers`. An omitted worker bound resolves to one.
`decode_batch` uses one-worker semantics for standalone decoders;
`decode_batch_with_workers` accepts the caller's configured concurrency.
`PooledBatchDecoder` supplies the execution pool's width, preserving a larger
explicit caller width; simulation stages pass their executing pool's width.
`SumProduct` takes `SingleFrame`.

A wave of a code that retains quasi-cyclic structure takes `Qc` instead under
a min-sum rule, within the bounds of `gf2_coding::ldpc::QcRouteBounds`: the
lifting size is at least `min_lifting_size`, configured decode concurrency is
at most `max_workers`, and the lane route is ineligible, the wave holds fewer
than `lane_claim_min_frames` frames or the lifting size exceeds
`lane_claim_max_lifting_size`. The bounds are no tuning selector. By default
they are `QcRouteBounds::structural` of the QC backend: every lifting size and
worker count, with an eligible lane route claiming a full wave of eight frames
at lifting sizes up to `LANE_CLAIM_QC_VECTORS` vectors of the backend's QC
kernels, three vectors of eight `f32` lanes on AVX2 and three positions on the
portable kernels. `DecodeSelectors::with_qc_route` sets other bounds, such as
`QcRouteBounds::OPEN`, which gives every such wave `Qc`, or
`QcRouteBounds::CLOSED`.
`LdpcCode::nr_5g`, the DVB-T2 constructors and `LdpcCode::from_quasi_cyclic` retain
the structure.
`LdpcCode::attach_quasi_cyclic` retains it on a code read from elsewhere when
the lifted parity-check matrix equals the code's exactly.

`granules_per_task` is
the number of `batch_granularity` frame groups in a task of
`PooledBatchDecoder` ([Decode LDPC frames in parallel](#decode-ldpc-frames-in-parallel)).
The conservative family closes the lane route and opens the QC route, so a
process that installs no section decodes a code with QC structure on `Qc` and
every other code frame by frame. Take the bounds from a measurement on the
target host and install a compatible envelope with `gf2-coding`'s
`tuning-profile` feature by registering `CodingTuning` with
`CodingTuningCodec` in the profile registry above. The `gf2-batch-tuned`
experiment arm embeds its measured envelope under
`experiments/aff3ct-ldpc-gaps/tuning-profiles/`.
`LdpcBatchDecoder::new` reads the family once at construction;
`with_selectors` takes one explicitly.

`batch_route(frames)` reports the route of a wave of `frames` frames without
decoding: a batch longer than eight frames takes the route of eight frames in
each full wave and of `r` frames in a final wave of `r` frames. `last_wave_route` reports the route the last wave
decoded on. The frames of a wave
decode as in the single-frame decoder
([numerical contract](../reference/ldpc-decoder-numerical-contract.md)), so the
selectors move time only. The sample lets the lane route claim a wave of at
least four frames from the QC route, checks the routes and decodes through the
trait
([rustdoc example](../../crates/gf2-coding/src/ldpc/batch.rs) with the code and
`frames` built):

```rust
let selectors = DecodeSelectors::new(1, usize::MAX, 1, 1)?
    .with_qc_route(QcRouteBounds::new(0, NonZeroUsize::MAX, 4, usize::MAX));
let decoder = LdpcBatchDecoder::with_selectors(code, DecoderConfig::default(), selectors)
    .with_max_iterations(20);
assert!(matches!(decoder.batch_route(frames.len()), BatchRoute::Lane(_)));
assert!(matches!(decoder.batch_route(3), BatchRoute::Qc(_)));

let mut decoder: Box<dyn BatchSoftDecoder> = Box::new(decoder);
let views: Vec<&[Llr]> = frames.iter().map(Vec::as_slice).collect();
let mut decoded = vec![BitVec::new(); views.len()];
let mut outcomes = vec![DecodeIntoResult::default(); views.len()];
decoder.decode_batch(&views, &mut decoded, &mut outcomes);
```

`with_portable_lanes()` holds the portable lane and QC kernels on an AVX2 host.

## Thread parallelism

With `parallel`, batch entry points distribute independent items over rayon,
for example `CpuBackend::batch_matvec` and `BatchExtField` multiplication in
`gf2-core` and BCH batch encoding in `gf2-coding`; without it they process the
same items on the calling thread.
`BatchExtField` batches are eligible to fan out when they contain at least two
full `soa_batch.parallel_chunk_len` chunks, which
`gf2_core::compute::field::soa_parallel_route` reports. The dispatcher also
requires more than one rayon worker; a one-worker pool runs the batch on the
calling thread.
Results do not depend on the thread count
([parallelism](../concepts/acceleration-architecture.md#parallelism)).

Library calls use the rayon pool of the calling context: the global pool,
sized by `RAYON_NUM_THREADS`, or a pool the caller installs.

### Choose row strips for one bit-matrix product

For tests and comparisons, use
[`Routes::with_m4rm_split`](../../crates/gf2-core/src/reference.rs)
to set the minimum estimated output traffic per strip. Pass
`M4rmSplit::AtLeastWorkerBytes(bytes)` with a `NonZeroUsize` and multiply
with `routes.on(&a) * &b`. With `parallel`, the product takes the most strips
that meet the minimum, up to one per Rayon worker. It runs serially if
fewer than two qualify or skinny parity applies.

### Decode LDPC frames in parallel

`PooledBatchDecoder` implements `BatchSoftDecoder` over one inner decoder per
worker of the rayon pool current at construction and returns decoded words and
`DecodeIntoResult`s in input order. With `LdpcBatchDecoder` as the inner decoder, each worker decodes its waves
on the routes of [Route LDPC batch decoding](#route-ldpc-batch-decoding).
`parallel` spreads the waves over the workers; without it the pool decodes on
the calling thread.

Construct the pool and decode inside the installed rayon pool
([`ldpc_parallel_batch.rs`](../../crates/gf2-coding/examples/ldpc_parallel_batch.rs)
builds the code and frames and runs this under `cargo run -p gf2-coding
--features parallel --example ldpc_parallel_batch`):

```rust
let rayon_pool = rayon::ThreadPoolBuilder::new().num_threads(8).build()?;
let mut decoder = rayon_pool.install(|| {
    PooledBatchDecoder::new(|| {
        LdpcBatchDecoder::new(code.clone()).with_decoded_word(DecodedWord::Message)
    })
});

let views: Vec<&[Llr]> = frames.iter().map(Vec::as_slice).collect();
let mut decoded = vec![BitVec::new(); views.len()];
let mut outcomes = vec![DecodeIntoResult::default(); views.len()];
rayon_pool.install(|| decoder.decode_batch(&views, &mut decoded, &mut outcomes));
```

The repository's `.cargo/config.toml` sets `RAYON_NUM_THREADS` for every
process Cargo launches unless the environment sets it; a binary run directly
from `target/` uses rayon's default of one thread per available CPU.

For simulations, `sim_runner --parallel` simulates SNR points concurrently
([run a simulation campaign](run-simulation-campaigns.md)). A `gf2-sim`
pipeline builds its own pool of `parallelism` workers, set through the
preset builder's `parallelism`; `dvb_t2_awgn_campaign` sets it to
`std::thread::available_parallelism`, which follows the process's CPU
affinity.

## GPU offload

GPU paths run only where the caller selects them:

| Workload | Selection |
|---|---|
| BCH syndromes and decoding | `BinaryBchDecoder::compute_syndromes_batch_gpu` or `correct_batch_gpu` in place of the CPU batch calls |
| Max-log soft demapping of Gray-QAM presets | `GpuGrayQamSoftDemapper::new(spec, max_batch)` as the `BatchSoftDemapper<f32>` |
| Product-code SISO decoding | `ComponentEngine::GpuBcjr` as `TurboDecoderConfig::engine`, or `engine = "gpu_bcjr"` in the `turbo` table of a `sim_runner` curve |
| DVB-T2 (`@/citation/Etsi2015`) LDPC belief-propagation decoding in `gf2-sim`; demapping and BCH decoding stay on the CPU | `with_gpu(true)` on the `gf2_sim::presets::dvb_t2` builder, or `dvb_t2_awgn_campaign --gpu` from `experiments/dvb-t2-awgn` |

The consumers handle HIP failures differently
([HIP backend](../concepts/acceleration-architecture.md#hip-backend)).
`GpuGrayQamSoftDemapper::new` returns the `HipError` of a failed allocation or
upload as `GpuDemapperError::Device`, and a failed demap launch panics. In `gf2-sim`, `strict_gpu` on the
pipeline configuration, or `--strict-gpu`, makes device memory exhaustion
fatal.

`ComponentEngine::GpuBcjr` falls back to `ComponentEngine::Bcjr` only when the
decoder is built: in a build without the `hip` feature, with one `tracing`
warning, and after a recoverable HIP failure. `TurboDecoder::engine` names the
engine that decodes every frame of the decoder. A device failure during a
decode is an error of `TurboDecoder::try_decode`.

The two engines agree within bounds, and their results can differ. On the
inputs of the device test, the a posteriori and extrinsic LLRs of a component
decode differ by less than 0.01 for Hamming (7,4) and 0.2 for dRM (32,21), and
the turbo decisions on its noisy frames are equal. Other frames can decode
differently, so error counts depend on the engine
([contract](../../crates/gf2-coding/src/product/mod.rs) at
`ComponentEngine::GpuBcjr`). A `sim_runner` sweep therefore uses one engine and
records it: see
[run a simulation campaign](run-simulation-campaigns.md).

`gf2_kernels_hip::host::device_mem_info` returns `Ok` when a device is
visible. Check the device paths against the CPU on the target device:

```bash
cargo nextest run -p gf2-coding --features hip \
    --cargo-profile ci-test --profile ci -E 'test(/::gpu::/)'
cargo nextest run -p gf2-coding --features hip \
    --cargo-profile ci-test --profile ci --test gpu_cpu_crosscheck
cargo run -p gf2-sim --release --features hip --example gpu_hybrid
```

The first command compares BCH device decoding with the CPU path; its tests that
need a device return early without one. The second compares GPU with CPU BCJR
and fails without a device. `gpu_hybrid` runs one DVB-T2 SNR point on the CPU and the
hybrid path and asserts equal `frames`, `errors` and `fer`.

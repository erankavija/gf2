# Supported configurations

## Toolchain

| Component | Requirement | Source |
|---|---|---|
| Rust | 1.95 or newer, edition 2021 | the workspace toolchain contract in [`AGENTS.md`](../../AGENTS.md); `rust-version` in every crate manifest except `gf2-kernels-simd`, which declares none |
| CI compilers | stable Rust for the build, test, lint and doc battery; Rust 1.95.0 for the `gf2-sim` compile-fail guard | [`ci.yml`](../../.github/workflows/ci.yml) |
| Lean proofs | the toolchain pinned in [`lean-toolchain`](../../proofs/lean-toolchain), installed through elan | [formal verification how-to](../how-to/formal-verification.md) |
| Lean regeneration | the toolchain documented in the how-to | [formal verification how-to](../how-to/formal-verification.md#install-the-toolchain) |
| GPU build | ROCm `hipcc`, located through `ROCM_PATH` (default `/opt/rocm`) with a fallback to `PATH`; relative paths resolve from the HIP crate root; the tested ROCm version is stated in the crate documentation | [ROCm compiler resolver](../../crates/gf2-kernels-hip/find-rocm.sh), [`gf2-kernels-hip` crate documentation](../../crates/gf2-kernels-hip/src/lib.rs) |

## Operating systems

CI builds and tests on GitHub's `ubuntu-latest` runner, so Linux on x86_64 is
the tested platform. The library sources of `gf2-core`, `gf2-coding`,
`gf2-algebra`, `gf2-stats` and `gf2-kernels-simd` contain no
operating-system-specific code. `gf2-sim` uses
`std::os::fd` and builds only on Unix targets. Off Linux, its campaign
filesystem layer opens paths with `O_NOFOLLOW` in place of `openat2`
no-symlink resolution, and permanent-campaign provenance emission refuses with
`EmissionRefusal::UnknownBinaryDigest` because it hashes the running binary
through `/proc/self/exe`. The HIP build script assumes a Linux ROCm layout and
links `libamdhip64`.

## CPU

Every SIMD kernel bundle has a scalar fallback. The first call probes the CPU
and binds a kernel bundle for the life of the process;
[Select the instruction set](../how-to/select-acceleration.md#select-the-instruction-set)
states which detection the `simd` feature gates:

- On x86 and x86_64, a bundle binds when the host reports the extensions it
  requires, drawn from AVX2, FMA, BMI2, PCLMULQDQ, VPCLMULQDQ, SSE4.1 and
  POPCNT, and otherwise falls back to scalar code.
- AVX-512 hosts run the AVX2 kernels; no AVX-512 kernel is dispatched.
- AArch64 and other architectures run the scalar path.

## GPU

GPU acceleration targets AMD GPUs through HIP. The statically linked kernels
are compiled for gfx1030 only. `../../crates/gf2-kernels-hip/build.rs` also compiles per-architecture code
objects for the targets listed in its `GFX_TARGETS`; gfx1030 is mandatory and
the others are best-effort. `gf2_kernels_hip::host::GfxTarget::detect` returns
`HipError::UnsupportedArch` for a device without a compiled object, and the
`gf2-sim` dispatcher falls back to the CPU stage; a host without a visible
device yields `HipError::NoDevice`, which that dispatcher reports as
`FatalError::DeviceUnavailable`. The kernel set is listed in the
[`gf2-kernels-hip` crate documentation](../../crates/gf2-kernels-hip/src/lib.rs).

## Batch decoding

`gf2_coding::traits::BatchSoftDecoder` decodes a batch of whole frames of
`f32` LLRs (`gf2_coding::llr::Llr`) into caller-provided words and per-frame
`DecodeOutcome`s in input order. Its scope is soft-decision whole-frame block
decoding; hard-decision and streaming decoding have their own entry points.

By category, the implementers include:

- every `SoftDecoder`, through the blanket implementation in
  `gf2_coding::traits`, and `gf2_coding::traits::IterativeBatchDecoder` over an
  `IterativeSoftDecoder`;
- the LDPC batch decoder `gf2_coding::ldpc::LdpcBatchDecoder`, the only
  implementer with a lane route;
- decoders that wrap a batch decoder and delegate to it: the rate-matched NR
  decoder in `gf2_coding::ldpc::nr_5g`, the DVB-T2 concatenation in
  `gf2_coding::ldpc::dvb_t2::concat`, and `gf2_coding::pooled::PooledBatchDecoder`.

The Implementors section of the rustdoc of the
[`BatchSoftDecoder`](../../crates/gf2-coding/src/traits.rs) trait lists the
complete set.

`LdpcBatchDecoder` routes each wave by the algorithm and the decode selectors
of the coding tuning section
([route selection](../how-to/select-acceleration.md#route-ldpc-batch-decoding)):

- The min-sum family (`MinSum`, `NormalizedMinSum`, `OffsetMinSum`) takes the
  lane route when the wave, code and configured decode concurrency satisfy
  `lane_min_frames`, `lane_max_edges` and `lane_max_workers`.
- The min-sum family takes the QC route instead on a code that retains
  quasi-cyclic structure, unless a `QcRouteBounds` bound on lifting size,
  configured concurrency or occupied lanes moves the wave to the route without
  it; by default an eligible lane route claims a full wave at lifting sizes up
  to three vectors of the QC backend's kernels.
- `SumProduct` takes the single-frame route.
- The lane route runs AVX2 kernels when `gf2-coding` is built with `simd` and
  the host reports AVX2. On a host without AVX2, or in a build without `simd`,
  it runs the portable kernels, which write the same bits; the selectors
  decide the route on every host. The QC route selects its backend the same way.

Each frame's word and outcome equal the single-frame decoder's under the
[numerical contract](ldpc-decoder-numerical-contract.md).
The committed coding envelope under `crates/gf2-coding/data/tuning-profiles/`
records the lane selectors of the calibration campaign and states no QC route
bound.

## Cargo features

Each crate's `[features]` table, linked below, defines and documents its
features. This table records the defaults and the features that enable
features in other crates.

| Crate | Default | Enables in other crates |
|---|---|---|
| [`gf2-core`](../../crates/gf2-core/Cargo.toml) | `rand`, `io`, `simd` | none |
| [`gf2-coding`](../../crates/gf2-coding/Cargo.toml) | `simd`, `sim-observability` | `simd`, `parallel`, `visualization`, `tuning-profile` enable the same `gf2-core` feature; `bench-csv` enables `gf2-core/test-support`; `hip` enables `gf2-kernels-hip/hip` |
| [`gf2-algebra`](../../crates/gf2-algebra/Cargo.toml) | `simd`, `parallel`, `f5`, `f7` | `simd`, `parallel`, `tuning-profile` enable the same `gf2-core` feature; `hip` enables `gf2-kernels-hip/hip` |
| [`gf2-sim`](../../crates/gf2-sim/Cargo.toml) | none | `hip` enables `gf2-coding/hip` and `gf2-algebra/hip` |
| [`gf2-kernels-simd`](../../crates/gf2-kernels-simd/Cargo.toml) | none | none; `avx2` and `avx512` gate no code |
| [`gf2-kernels-hip`](../../crates/gf2-kernels-hip/Cargo.toml) | none | none |
| [`gf2-stats`](../../crates/gf2-stats/Cargo.toml) | no features | none |

List the resolved set with
`cargo metadata --format-version 1 --no-deps`.

## Installation

The crates are not on crates.io. Depend on them through Git or a local path;
Cargo resolves the workspace members from either source:

```toml
[dependencies]
gf2-core = { git = "https://github.com/erankavija/gf2" }
gf2-coding = { git = "https://github.com/erankavija/gf2", features = ["parallel"] }
# or, from a checkout:
# gf2-core = { path = "/path/to/gf2/crates/gf2-core" }
```

Pin a `rev` for reproducible builds.

## Workspace exclusion

`gf2-kernels-hip` is excluded from the default workspace because its build
script requires `hipcc`. Build it directly with
`cargo build --manifest-path crates/gf2-kernels-hip/Cargo.toml`.
The `hip` features of `gf2-coding`, `gf2-algebra` and `gf2-sim` depend on it
by path, so `cargo build --workspace --all-features`
also requires ROCm.
[`scripts/cargo-features.sh`](../../scripts/cargo-features.sh) prints the
host's workspace feature flags, `--all-features` with ROCm and a set without
the `hip` features otherwise; its `doc` argument prints the host-independent
set that the doc and doctest steps of both CI entry points use.

## Limitations

- CI exercises Linux on x86_64 only, and Windows cannot build `gf2-sim`.
- SIMD kernels exist for x86 and x86_64 only.
- GPU support is limited to AMD HIP, and gfx1030 is the only exercised
  device architecture.
- `gf2_algebra::gpu` exists only with the `hip` feature and panics on a HIP
  runtime failure; callers without a device use the CPU permanents directly.
- Lean proofs cover the functions `scripts/verify-lean.sh` extracts; see
  [Run and extend the Lean 4 proofs](../how-to/formal-verification.md).

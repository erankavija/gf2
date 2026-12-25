# gf2

[![CI](https://github.com/erankavija/gf2/actions/workflows/ci.yml/badge.svg)](https://github.com/erankavija/gf2/actions/workflows/ci.yml)
[![Slow tests (nightly)](https://github.com/erankavija/gf2/actions/workflows/ci-slow.yml/badge.svg)](https://github.com/erankavija/gf2/actions/workflows/ci-slow.yml)
[![gf2-core coverage](https://raw.githubusercontent.com/erankavija/gf2/badges/gf2-core.svg)](https://github.com/erankavija/gf2/actions)
[![gf2-coding coverage](https://raw.githubusercontent.com/erankavija/gf2/badges/gf2-coding.svg)](https://github.com/erankavija/gf2/actions)
[![gf2-algebra coverage](https://raw.githubusercontent.com/erankavija/gf2/badges/gf2-algebra.svg)](https://github.com/erankavija/gf2/actions)
[![gf2-sim coverage](https://raw.githubusercontent.com/erankavija/gf2/badges/gf2-sim.svg)](https://github.com/erankavija/gf2/actions)
[![gf2-kernels-simd coverage](https://raw.githubusercontent.com/erankavija/gf2/badges/gf2-kernels-simd.svg)](https://github.com/erankavija/gf2/actions)
[![gf2-stats coverage](https://raw.githubusercontent.com/erankavija/gf2/badges/gf2-stats.svg)](https://github.com/erankavija/gf2/actions)
[![workspace coverage](https://raw.githubusercontent.com/erankavija/gf2/badges/workspace.svg)](https://github.com/erankavija/gf2/actions)
[![MSRV](https://img.shields.io/badge/dynamic/toml?url=https%3A%2F%2Fraw.githubusercontent.com%2Ferankavija%2Fgf2%2Fmain%2Fcrates%2Fgf2-core%2FCargo.toml&query=%24.package%5B%27rust-version%27%5D&label=MSRV)](crates/gf2-core/Cargo.toml)
[![License](https://img.shields.io/github/license/erankavija/gf2)](LICENSE-MIT)

gf2 is a Rust workspace for research in finite-field computing and coding
theory. It aims to pair composable APIs with correctness evidence from
standards test vectors and Lean 4 proofs, seeded and resumable simulation
campaigns, and SIMD and GPU backends whose results match their scalar and CPU
equivalents within a declared numerical contract.

## From a ternary code to a Steiner system

The extended ternary Golay code has 264 minimum-weight words, paired as
$c$ and $-c$. Their 132 supports form the Steiner system $S(5,6,12)$.
Every five coordinates lie in exactly one block.

Rank six and $GG^T=0$ establish self-duality in length 12. The MacWilliams
transform checks the spectrum, and the support incidence check verifies the
design.

<!-- Ternary Golay design -->

```rust
let g = golay_generator();
assert_eq!(g.rank(), 6);
assert_eq!(gemm(&g, &g.transpose()), FieldMatrix::<F3>::zeros(6, 6));
let counts = weight_distribution_over(&g)?;
assert_eq!(counts, [1, 0, 0, 0, 0, 0, 264, 0, 0, 440, 0, 0, 24]);
assert_eq!(macwilliams_over(&F3::new(0).field_id(), &counts)?, counts);
let blocks = minimum_supports(&g);
assert_eq!(blocks.len(), 132);
assert!(five_subset_multiplicities(&blocks).all(|count| count == 1));
```

The [runnable example](crates/gf2-coding/examples/ternary_golay_design.rs)
includes the [SageMath generator](https://doc.sagemath.org/html/en/reference/coding/sage/coding/golay_code.html)
and the support incidence check.

## Crates

| Crate | Choose it for |
|---|---|
| [`gf2-core`](crates/gf2-core/README.md) | Bit-packed vectors and dense or sparse matrices over $\mathrm{GF}(2)$; arithmetic and linear algebra over $\mathrm{GF}(2^m)$, $\mathrm{GF}(p)$ and $\mathrm{GF}(p^m)$ behind the `FiniteField` trait ([field families](docs/concepts/finite-field-arithmetic.md)) |
| [`gf2-coding`](crates/gf2-coding/README.md) | Code constructions, decoders, modems and channel models, including the DVB-T2 (`@/citation/Etsi2015`) and 5G NR (`@/citation/ThreeGpp2017`) codes ([standards conformance](docs/reference/standards-conformance.md)) |
| [`gf2-algebra`](crates/gf2-algebra/README.md) | Packed arithmetic over $\mathbb{F}_3$, $\mathbb{F}_5$ and $\mathbb{F}_7$ and matrix permanents over those fields |
| [`gf2-sim`](crates/gf2-sim/README.md) | Seeded, checkpointed error-rate sweeps and campaigns over pipelines of `gf2-coding` stages, on CPU workers and, with the `hip` feature, a HIP device |
| [`gf2-stats`](crates/gf2-stats/README.md) | Binomial tests, confidence intervals and exact weighted-run reduction |

`gf2-coding`, `gf2-algebra` and `gf2-sim` depend on `gf2-core`, and `gf2-sim`
also depends on `gf2-coding`.

The [eBCH OSD](experiments/osd-ebch/README.md) and
[DVB-T2 AWGN](experiments/dvb-t2-awgn/README.md) experiment crates consume
`gf2-sim` checkpoints and pipelines and `gf2-coding` APIs. Shared experiment
identity types live in [`experiments/common`](experiments/common/).

Two backend crates hold the workspace's production `unsafe` code and are
reached through the library crates' Cargo features
([acceleration architecture](docs/concepts/acceleration-architecture.md)):

- [`gf2-kernels-simd`](crates/gf2-kernels-simd/README.md) holds SIMD kernels
  for x86_64, selected by run-time CPU detection; a host lacking the
  extensions a kernel requires runs scalar code. The `simd` feature of
  `gf2-core`, `gf2-coding` and `gf2-algebra`, a default of the latter two,
  [gates most of that detection](docs/how-to/select-acceleration.md#select-the-instruction-set).
- `gf2-kernels-hip` holds HIP kernels for AMD GPUs, enabled by the `hip`
  feature, a default of no crate: BCH syndrome evaluation, BCJR decoding and
  Gray-QAM demapping in `gf2-coding`, batch permanents in `gf2-algebra`, and
  LDPC belief propagation, AWGN generation and demapping in `gf2-sim`
  pipelines.

[`proofs/`](proofs/README.md) holds Lean 4 translations of selected `gf2-core`
and `gf2-algebra` functions and the proofs over them; see
[Run and extend the Lean 4 proofs](docs/how-to/formal-verification.md).

## Installation

The crates are Git or path dependencies;
[installation](docs/reference/supported-configurations.md#installation) gives
the manifest form and
[Cargo features](docs/reference/supported-configurations.md#cargo-features)
the defaults. Constraints, each detailed in
[supported configurations](docs/reference/supported-configurations.md):

- Rust at or above the MSRV, `rust-version` in the crate manifests.
- `gf2-sim` builds on Unix targets only.
- The `hip` features require ROCm `hipcc`, and the linked GPU kernels are
  compiled for gfx1030. `gf2-kernels-hip` is outside the default Cargo
  workspace, and a build with `--workspace --all-features` requires ROCm.
- A test run with a `hip` feature needs a gfx1030 device: its device tests open
  it and fail when they cannot.

Run a short DVB-T2 Es/N0 sweep and read the first point's frame error rate.
The [runnable example](crates/gf2-sim/examples/dvb_t2_quickstart.rs) includes
the imports and uses `Result<(), Box<dyn std::error::Error>>` for error propagation.

<!-- DVB-T2 quickstart -->

```rust
let sim = Pipeline::dvb_t2()
    .modcod(Modcod::normal(CodeRate::Rate1_2, DvbT2Modulation::Qam16))
    .channel(Channel::awgn(EsN0Db(8.0)))
    .es_n0_points_db([EsN0Db(8.0), EsN0Db(9.0)])
    .build()?;
println!("FER at 8 dB = {}", sim.run()?.per_point[0].fer);
```

## Documentation

The [documentation index](docs/index.md) lists the tutorials, how-to guides,
concept pages and reference pages, including the performance evidence. Two
tutorials run research workflows end to end:

- [Finite-field linear algebra at scale](docs/tutorials/field-linear-algebra-at-scale.md)
- [Coded-modulation link simulation](docs/tutorials/coded-modulation-link-simulation.md)

The crate READMEs linked above give the command that builds their Rustdoc.

## License

MIT, see [LICENSE-MIT](LICENSE-MIT).

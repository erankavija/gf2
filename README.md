# gf2

[![CI](https://github.com/erankavija/gf2/actions/workflows/ci.yml/badge.svg)](https://github.com/erankavija/gf2/actions/workflows/ci.yml)
[![workspace coverage](https://raw.githubusercontent.com/erankavija/gf2/badges/workspace.svg)](https://github.com/erankavija/gf2/actions)
[![MSRV](https://img.shields.io/badge/dynamic/toml?url=https%3A%2F%2Fraw.githubusercontent.com%2Ferankavija%2Fgf2%2Fmain%2Fcrates%2Fgf2-core%2FCargo.toml&query=%24.package%5B%27rust-version%27%5D&label=MSRV)](crates/gf2-core/Cargo.toml)
[![License](https://img.shields.io/github/license/erankavija/gf2)](LICENSE-MIT)

gf2 is a high-performance Rust toolkit for finite-field arithmetic, linear
algebra and coding theory. It brings together mathematical primitives,
error-correcting codes and reproducible communication-system simulations
through composable APIs, with SIMD and GPU acceleration.

## From code construction to exact weight distribution

Given an extension degree and a designed distance, gf2 constructs a primitive
binary BCH code, selects the underlying finite field and derives the generator
and parity-check matrices. We can then compute the exact weight distribution
and determine whether the code attains its designed distance.

<!-- BCH weight distribution -->

```rust
use gf2_coding::bch::{BinaryBchCode, DesignedDistance};
use gf2_coding::traits::block::ParityCheckMatrixAccess;
use gf2_coding::weight::{macwilliams, weight_distribution};

let distance = DesignedDistance::try_from(7)?;
let code = BinaryBchCode::<u64>::primitive_narrow_sense_auto(6, distance)?;
let dual = weight_distribution(&code.parity_check_matrix()?);
let counts = macwilliams(&dual)?;
let d_min = (1..=code.n()).find(|&w| counts[w] > 0);
assert_eq!(d_min, Some(7));
```

The [runnable example](crates/gf2-coding/examples/bch_weight_distribution.rs)
confirms that the $\mathrm{BCH}(63,45)$ code has minimum distance
$d_{\min}=7$. Its parity-check matrix generates the dual code, so gf2 can
enumerate the dual’s $2^{18}$ words and use the MacWilliams identity to
recover the weight distribution of all $2^{45}$ codewords.

## Simulate a DVB-T2 link

Choose a code rate and modulation, and gf2 assembles the DVB-T2 coding,
interleaving and modulation stages with their matching receiver. Here we
estimate the frame error rate of 16-QAM with code rate $R=1/2$ over an
additive white Gaussian noise channel at several values of $E_s/N_0$.

<!-- DVB-T2 quickstart -->

```rust
use gf2_coding::ldpc::dvb_t2::bit_interleaver::DvbT2Modulation;
use gf2_coding::CodeRate;
use gf2_sim::presets::{dvb_t2::Modcod, Channel};
use gf2_sim::{EsN0Db, Pipeline};

let points = [EsN0Db(5.5), EsN0Db(6.0), EsN0Db(6.5)];
let sim = Pipeline::dvb_t2()
    .modcod(Modcod::normal(CodeRate::Rate1_2, DvbT2Modulation::Qam16))
    .channel(Channel::awgn(points[0]))
    .es_n0_points_db(points)
    .target_errors(10)
    .max_frames(100)
    .seed(42)
    .build()?;

for point in sim.run()?.per_point {
    println!("{} dB: FER = {}", point.es_n0_db, point.fer);
}
```

At each $E_s/N_0$, the [runnable example](crates/gf2-sim/examples/dvb_t2_quickstart.rs)
checks for at least $10$ frame errors after every $10$ frames and stops after
at most $100$ frames. With the same seed and configuration, gf2 reproduces
the frame error counts across CPU worker counts.

## Capabilities

| Area | Capabilities |
|---|---|
| [Finite fields](docs/concepts/finite-field-arithmetic.md) | Arithmetic over $\mathrm{GF}(2)$, $\mathrm{GF}(2^m)$, $\mathrm{GF}(p)$ and $\mathrm{GF}(p^m)$ |
| [Linear algebra](docs/tutorials/field-linear-algebra-at-scale.md) | Dense and sparse binary matrices, field-generic matrix operations, decomposition, solving and inversion |
| [Polynomials](docs/reference/polynomial-factorization.md) | Arithmetic, factorization and irreducibility testing over finite fields |
| [Coding theory](crates/gf2-coding/README.md) | BCH, LDPC, convolutional and product codes, weight distributions and duality |
| [Communication systems](docs/reference/standards-conformance.md) | Modulation, soft demapping, channel models, DVB-T2 and 5G NR presets |
| [Simulation](docs/how-to/run-simulation-campaigns.md) | Seeded Monte Carlo experiments, parallel execution, checkpointing and resume |

## Performance and correctness

gf2 uses bit-packed representations, SIMD instructions, multicore parallelism
and optional GPU acceleration. Its performance is benchmarked against
established implementations including FLINT, NTL, M4RIE, gf2x and AFF3CT.
The [performance documentation](docs/reference/performance-evidence.md)
describes the workloads, reference configurations and reproduction commands.

Optional [conformance tests](docs/reference/standards-conformance.md) compare
DVB-T2 processing against DVB Project reference streams and 5G NR LDPC encoding
against vectors generated with NVIDIA Sionna. Shared tests check agreement
between scalar and accelerated implementations. [Lean 4 proofs](proofs/README.md)
cover selected finite-field operations, systematic BCH encoding and the BCH
minimum-distance bound.

## Getting started

Add the required crates to your `Cargo.toml` directly from Git.

```toml
[dependencies]
gf2-core = { git = "https://github.com/erankavija/gf2" }
gf2-coding = { git = "https://github.com/erankavija/gf2" }
gf2-sim = { git = "https://github.com/erankavija/gf2" }
```

Pin a Git revision for reproducible builds. See
[supported configurations](docs/reference/supported-configurations.md) for
toolchain requirements, platform support and optional acceleration features.

Run the examples above from the repository root.

```bash
cargo run --release -p gf2-coding --example bch_weight_distribution
cargo run --release -p gf2-sim --example dvb_t2_quickstart
```

The [examples in gf2-coding](crates/gf2-coding/examples/) and
[gf2-sim](crates/gf2-sim/examples/) demonstrate more advanced workflows,
including custom code constructions and simulation pipelines.

## Crates

| Crate | Purpose |
|---|---|
| [`gf2-core`](crates/gf2-core/README.md) | Finite fields, polynomials and linear algebra |
| [`gf2-coding`](crates/gf2-coding/README.md) | Error-correcting codes, modems and channels |
| [`gf2-sim`](crates/gf2-sim/README.md) | Simulation pipelines and reproducible experiments |
| [`gf2-algebra`](crates/gf2-algebra/README.md) | Packed arithmetic over small prime fields and matrix permanents |
| [`gf2-stats`](crates/gf2-stats/README.md) | Statistical inference and confidence intervals |

SIMD and GPU kernels are available through the library crates. See
[acceleration options](docs/how-to/select-acceleration.md) for configuration
and hardware requirements.

## Documentation

The [documentation](docs/index.md) includes tutorials, how-to guides,
mathematical background and technical reference material.

Start with an end-to-end research workflow:

- [Finite-field linear algebra at scale](docs/tutorials/field-linear-algebra-at-scale.md)
- [Coded-modulation link simulation](docs/tutorials/coded-modulation-link-simulation.md)

## License

MIT, see [LICENSE-MIT](LICENSE-MIT).

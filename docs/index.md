# gf2 documentation

## Tutorials

Reproducible research workflows, placed per `@/inv/document-placement`.

| Page | Workflow |
|---|---|
| [Finite-field linear algebra at scale](tutorials/field-linear-algebra-at-scale.md) | Dense multiplication, PLE solving, inversion and characteristic polynomials over a prime field and its extension, with identity checks |
| [Coded-modulation link simulation](tutorials/coded-modulation-link-simulation.md) | Checkpointed DVB-T2 (`@/citation/Etsi2015`) BICM error-rate sweep through the `gf2-sim` preset, with frame-error-rate confidence intervals |

## How-to guides

Focused adoption tasks, placed per `@/inv/document-placement`.

| Page | Task |
|---|---|
| [Run and extend the Lean 4 proofs](how-to/formal-verification.md) | Build the proofs, regenerate the Charon/Aeneas extraction, and prove a property of an extracted function |
| [Run a simulation campaign](how-to/run-simulation-campaigns.md) | Configure, run, stop and resume error-rate sweeps, and locate their output |
| [Reproduce a performance claim](how-to/reproduce-performance-evidence.md) | Build a comparison's harness, run it on a quiet host and compute the comparison from its raw output |
| [Select SIMD, GPU and parallel execution](how-to/select-acceleration.md) | Enable, check and tune the SIMD, HIP and rayon paths for `gf2-core` and `gf2-coding` workloads |

## Concepts

Current architecture and algorithmic choices, placed per `@/inv/document-placement`.

| Page | Topic |
|---|---|
| [Finite-field arithmetic](concepts/finite-field-arithmetic.md) | Field families, representations, multiplication strategy and defining-polynomial choice |
| [Acceleration architecture](concepts/acceleration-architecture.md) | SIMD dispatch, HIP backend, hybrid executor and parallelism model |

## Reference

Supported configurations, limits, evidence methods and stable contracts, placed per `@/inv/document-placement`.

| Page | Contents |
|---|---|
| [Supported configurations](reference/supported-configurations.md) | Toolchain, platforms, CPU and GPU requirements, Cargo features, installation and limitations |
| [Standards conformance](reference/standards-conformance.md) | Supported DVB-T2 and 5G NR (`@/citation/ThreeGpp2017`) code configurations, bit order and conformance evidence |
| [Performance evidence](reference/performance-evidence.md) | Measurement methodology, harness, configuration and reproduction command for each performance comparison |
| [Polynomial factorization protocol](reference/polynomial-factorization.md) | Matched-work comparison with FLINT over prime and binary extension fields |
| [LDPC decoder numerical contract](reference/ldpc-decoder-numerical-contract.md) | Floating-point rules of the flooding min-sum LDPC decoder and the clauses binding a multi-frame decoder |

## Crates

| Crate | Entry page |
|---|---|
| `gf2-core` | [README](../crates/gf2-core/README.md) |
| `gf2-coding` | [README](../crates/gf2-coding/README.md) |
| `gf2-algebra` | [README](../crates/gf2-algebra/README.md) |
| `gf2-sim` | [README](../crates/gf2-sim/README.md) |

#![deny(unsafe_code)]
#![warn(missing_docs)]
#![cfg_attr(
    not(test),
    deny(clippy::print_stdout, clippy::print_stderr, clippy::dbg_macro)
)]
//! Packed finite-field abstractions and permanent algorithms: the
//! `PackedField<F>` trait, the per-prime packed types (`Bipedal3` for F_3,
//! `Packed5` for F_5, `Packed7` for F_7), and the `permanent_*` algorithm
//! family. The crate sits on top of [`gf2_core`] (for `FiniteField`, `Fp<P>`,
//! `BitVec`); its SIMD and GPU paths dispatch into `gf2-kernels-simd` and
//! `gf2-kernels-hip` (`@/inv/unsafe-kernel-isolation`).
//!
//! The [packed matrix types](packed) share the same layout API across fields.
//! `row` returns an owned packed row, `from_row_major` and `to_row_major`
//! convert between packed matrices and scalar row-major data, and `transpose`
//! returns a packed matrix with the axes swapped.

pub mod gray;
pub mod packed;
pub mod permanent;
pub mod tuning;

#[cfg(feature = "parallel")]
pub mod parallel;

#[cfg(feature = "hip")]
pub mod gpu;

/// Test-only helpers exposed for integration tests, benchmarks, and downstream
/// crates via the `test-support` feature.
#[cfg(any(test, feature = "test-support"))]
pub mod testutil;

#[cfg(test)]
mod tests {
    #[test]
    fn test_skeleton_compiles_smoke() {}
}

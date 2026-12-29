//! GF(2^m) - Binary Extension Field Arithmetic

pub mod barrett;
pub mod batch;
pub(crate) mod byte_table;
#[cfg(any(test, feature = "bench-seed"))]
mod dvb_t2;
#[cfg(not(verify_lean))]
pub(crate) mod elimination;
mod field;
pub mod generation;
mod gf256;
mod gf256_bytes;
mod gf256_karatsuba;
/// Monomorphized u64 GF(2^m) multiplication for formal verification via
/// Charon/Aeneas (`@/citation/AeneasVerif2026`).
pub mod mul_raw;
pub(crate) mod newton_john;
pub mod poly_helpers;
mod presets;
mod sliced;
mod thread_safety_tests;
pub mod uint_ext;
pub mod wide;
pub mod wide_config;
mod word_basis;

#[cfg(feature = "test-support")]
pub use byte_table::with_gf256_classical_for_test;
pub use byte_table::Gf256GemmBlocking;
#[cfg(any(test, feature = "test-support"))]
pub use byte_table::{
    gf256_gemm_strip, last_gf256_table_lane, take_last_gf256_gemm_route, Gf256GemmRoute,
    Gf256TableLane,
};
#[cfg(any(test, feature = "bench-seed"))]
pub use dvb_t2::DvbT2Degree16;
pub use field::*;
pub use gf256::{Gf256, Gf2mByte};
#[cfg(feature = "test-support")]
pub use gf256_karatsuba::product as gf256_karatsuba_for_test;
#[cfg(any(test, feature = "test-support"))]
pub(crate) use gf256_karatsuba::product_dispatch as gf256_karatsuba_dispatch;
#[cfg(any(test, feature = "test-support"))]
pub use newton_john::{take_small_degree_gemm_route, SmallDegreeGemmRoute};
#[cfg(test)]
pub(crate) use presets::POLY_11B;
pub use presets::{Poly11b, Poly11d};
pub(crate) use presets::{POLY_11D, POLY_DVB_T2_16};
pub use uint_ext::UintExt;
pub use wide::Gf2mWide;
pub use wide_config::Gf2mWideConfig;
#[cfg(any(test, feature = "test-support"))]
pub use wide_config::ScalarDispatch;

/// Delayed-reduction product sums over a one-word modulus. Scalar dispatch
/// and builds without `simd` keep to the portable lane.
pub(crate) fn word_dot(
    modulus: gf2_kernels_simd::gf2m::WordModulus,
    scalar_only: bool,
) -> gf2_kernels_simd::gf2m::WordDot {
    let fns = crate::simd::maybe_gf2m().filter(|_| !scalar_only);
    let dot = gf2_kernels_simd::gf2m::WordDot::new(modulus, fns);
    #[cfg(any(test, feature = "test-support"))]
    LAST_WORD_DOT_LANE.set(Some(if dot.is_clmul() {
        WordDotLane::Clmul
    } else {
        WordDotLane::Portable
    }));
    #[cfg(test)]
    WORD_DOT_RUNS.set(WORD_DOT_RUNS.get() + 1);
    dot
}

#[cfg(test)]
std::thread_local! {
    /// Number of one-word product sums requested on this thread.
    // Restored by field::matrix::observation_cells.
    pub(crate) static WORD_DOT_RUNS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The lane of a one-word delayed-reduction product sum.
#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WordDotLane {
    /// Portable carry-less products.
    Portable,
    /// PCLMULQDQ carry-less products.
    Clmul,
}

#[cfg(any(test, feature = "test-support"))]
std::thread_local! {
    /// Lane of the most recent one-word delayed-reduction product sum on this
    /// thread.
    // Restored by field::matrix::observation_cells.
    pub(crate) static LAST_WORD_DOT_LANE: std::cell::Cell<Option<WordDotLane>> =
        const { std::cell::Cell::new(None) };
}

/// Reads and clears the lane of this thread's last one-word delayed-reduction
/// product sum; `None` means no one-word lane ran on this thread since the last
/// read.
#[cfg(any(test, feature = "test-support"))]
pub fn take_last_word_dot_lane() -> Option<WordDotLane> {
    LAST_WORD_DOT_LANE.replace(None)
}

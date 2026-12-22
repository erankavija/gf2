//! Route observation for the prime-field GEMM dispatchers in the default
//! build. Whether a cascade kernel is registered is a host property, so each
//! boundary test reads the arm at a reference cell above the bound and
//! asserts against that arm.
#![cfg(feature = "simd")]

use gf2_core::gfp::simd_ops::PrimeGemmRoute;
use gf2_core::gfp::Fp;
use gf2_core::reference::{self, Routes};

/// The fixed medium output width from which ordinary GEMM takes the f64 cascade.
const MEDIUM_F64_WIDTH: usize = 512;

/// Operand shape held fixed across the boundary walks: the window predicates
/// take `m` and `k` but select on `P` and `n` alone.
const M: usize = 64;
const K: usize = 64;

#[test]
fn byte_primes_report_byte_lanes_at_wide_outputs() {
    let baseline = if gf2_kernels_simd::fp_small::detect().is_some() {
        PrimeGemmRoute::ByteLaneBaseline
    } else {
        PrimeGemmRoute::ScalarByte
    };
    for n in [511, 512, 513, 2048] {
        for route in [
            reference::prime_gemm_route::<Fp<7>>(Routes::AUTOMATIC, M, K, n),
            reference::prime_gemm_route::<Fp<31>>(Routes::AUTOMATIC, M, K, n),
            reference::prime_gemm_route::<Fp<127>>(Routes::AUTOMATIC, M, K, n),
            reference::prime_gemm_route::<Fp<241>>(Routes::AUTOMATIC, M, K, n),
            reference::prime_gemm_route::<Fp<251>>(Routes::AUTOMATIC, M, K, n),
        ] {
            assert_eq!(route, baseline, "{n} columns");
        }
    }
}

#[test]
fn medium_primes_take_the_f64_cascade_from_the_conservative_column_bound() {
    let cols = MEDIUM_F64_WIDTH;
    let below = cols
        .checked_sub(1)
        .expect("the bound admits a cell below it");

    match reference::prime_gemm_route::<Fp<65521>>(Routes::AUTOMATIC, M, K, cols) {
        PrimeGemmRoute::F64Cascade => {
            assert_eq!(
                reference::prime_gemm_route::<Fp<257>>(Routes::AUTOMATIC, M, K, cols),
                PrimeGemmRoute::F64Cascade
            );
            assert_ne!(
                reference::prime_gemm_route::<Fp<65521>>(Routes::AUTOMATIC, M, K, below),
                PrimeGemmRoute::F64Cascade,
                "the column bound must exclude the cell below it"
            );
        }
        arm => assert_eq!(
            reference::prime_gemm_route::<Fp<65521>>(Routes::AUTOMATIC, M, K, below),
            arm,
            "this host registers no f64 cascade kernel, so the dispatcher \
             takes the same arm on both sides of the column bound"
        ),
    }
}

#[test]
fn a_single_row_outside_the_packed_prime_windows_defers() {
    let wide = MEDIUM_F64_WIDTH + 512;

    assert_eq!(
        reference::prime_gemm_route::<Fp<65537>>(Routes::AUTOMATIC, 1, K, wide),
        PrimeGemmRoute::Deferred
    );
    assert_eq!(
        reference::prime_gemm_route::<Fp<2>>(Routes::AUTOMATIC, M, K, wide),
        PrimeGemmRoute::Deferred
    );
}

#[test]
fn a_degenerate_shape_reaches_no_dispatcher_arm() {
    let cols = 512;

    // Both dispatchers reject `m == 0 || k == 0 || n == 0` before selecting.
    assert_eq!(
        reference::prime_gemm_route::<Fp<251>>(Routes::AUTOMATIC, 0, K, cols),
        PrimeGemmRoute::Deferred
    );
    assert_eq!(
        reference::prime_gemm_route::<Fp<251>>(Routes::AUTOMATIC, M, 0, cols),
        PrimeGemmRoute::Deferred
    );
    assert_eq!(
        reference::prime_gemm_route::<Fp<251>>(Routes::AUTOMATIC, M, K, 0),
        PrimeGemmRoute::Deferred
    );
}

#[test]
fn wide_montgomery_dispatch_obeys_l2_and_exactness() {
    fn check<const P: u64>(k: usize, digits: usize) {
        let (mr, nr) = gf2_core::tuning::MontgomeryGemm::default().tile.shape();
        let rows = gf2_core::tuning::host_caches().l2.div_ceil(8 * k).max(mr);
        let cols = rows.max(nr);
        let route = reference::prime_gemm_route::<Fp<P>>(Routes::AUTOMATIC, rows, k, cols);
        assert_eq!(
            route,
            if gf2_kernels_simd::fp_medium_f64::detect().is_some() {
                PrimeGemmRoute::Digits(digits)
            } else {
                PrimeGemmRoute::Deferred
            },
            "Fp<{P}> at {rows}×{k}×{cols}"
        );
        assert_eq!(
            reference::prime_gemm_route::<Fp<P>>(Routes::AUTOMATIC, rows - 1, k, cols),
            PrimeGemmRoute::Deferred
        );
        assert_eq!(
            reference::prime_gemm_route::<Fp<P>>(Routes::AUTOMATIC, rows, k, cols - 1),
            PrimeGemmRoute::Deferred
        );
    }

    check::<65_537>(256, 1);
    check::<16_777_213>(256, 1);
    check::<2_147_483_629>(1024, 2);
    check::<4_294_967_291>(1024, 2);
    check::<{ (1 << 62) - 57 }>(2048, 3);
    check::<{ (1 << 63) - 25 }>(2049, 4);
}

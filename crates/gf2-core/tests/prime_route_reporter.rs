//! Route observation for the prime-field GEMM dispatchers in the default
//! build, where the baked `prime_route` family holds the conservative
//! boundaries. Whether a cascade kernel is registered is a host property, so
//! each boundary test reads the arm at a reference cell above the bound and
//! asserts against that arm.
#![cfg(all(feature = "simd", not(gf2_tuning_baked)))]

use gf2_core::gfp::simd_ops::{prime_gemm_route, PrimeGemmRoute};
use gf2_core::tuning::CoreTuning;

/// Operand shape held fixed across the boundary walks: the window predicates
/// take `m` and `k` but select on `P` and `n` alone.
const M: usize = 64;
const K: usize = 64;

#[test]
fn gf251_takes_the_f32_cascade_from_the_conservative_column_bound() {
    let cols = CoreTuning::CONSERVATIVE.prime_route().f32_min_cols();
    let below = cols
        .checked_sub(1)
        .expect("the bound admits a cell below it");

    let at_bound = prime_gemm_route::<251>(M, K, cols);
    if at_bound.is_f32_cascade() {
        assert!(prime_gemm_route::<251>(M, K, cols + 1).is_f32_cascade());
        assert!(
            !prime_gemm_route::<251>(M, K, below).is_f32_cascade(),
            "the column bound must exclude the cell below it"
        );
    } else {
        assert_eq!(
            prime_gemm_route::<251>(M, K, below),
            at_bound,
            "this host registers no f32 cascade kernel, so the dispatcher \
             takes the same arm on both sides of the column bound"
        );
    }
}

#[test]
fn small_primes_below_the_conservative_prime_bound_never_take_the_cascade() {
    let conservative = CoreTuning::CONSERVATIVE;
    let prime_route = conservative.prime_route();
    assert!(
        (242..=251).contains(&prime_route.f32_min_prime()),
        "the conservative prime_route.f32_min_prime is {}, outside the \
         (241, 251] window this test brackets; re-pin it against the \
         in-scope primes adjacent to the new bound",
        prime_route.f32_min_prime()
    );
    let wide = prime_route.f32_min_cols() + 512;

    for route in [
        prime_gemm_route::<7>(M, K, wide),
        prime_gemm_route::<31>(M, K, wide),
        prime_gemm_route::<127>(M, K, wide),
        prime_gemm_route::<241>(M, K, wide),
    ] {
        assert!(!route.is_f32_cascade());
    }
}

#[test]
fn medium_primes_take_the_f64_cascade_from_the_conservative_column_bound() {
    let cols = CoreTuning::CONSERVATIVE.prime_route().f64_min_cols();
    let below = cols
        .checked_sub(1)
        .expect("the bound admits a cell below it");

    match prime_gemm_route::<65521>(M, K, cols) {
        PrimeGemmRoute::F64Cascade => {
            assert_eq!(
                prime_gemm_route::<257>(M, K, cols),
                PrimeGemmRoute::F64Cascade
            );
            assert_ne!(
                prime_gemm_route::<65521>(M, K, below),
                PrimeGemmRoute::F64Cascade,
                "the column bound must exclude the cell below it"
            );
        }
        arm => assert_eq!(
            prime_gemm_route::<65521>(M, K, below),
            arm,
            "this host registers no f64 cascade kernel, so the dispatcher \
             takes the same arm on both sides of the column bound"
        ),
    }
}

#[test]
fn a_single_row_outside_the_packed_prime_windows_defers() {
    let wide = CoreTuning::CONSERVATIVE.prime_route().f64_min_cols() + 512;

    assert_eq!(
        prime_gemm_route::<65537>(1, K, wide),
        PrimeGemmRoute::Deferred
    );
    assert_eq!(prime_gemm_route::<2>(M, K, wide), PrimeGemmRoute::Deferred);
}

#[test]
fn a_degenerate_shape_reaches_no_dispatcher_arm() {
    let cols = CoreTuning::CONSERVATIVE.prime_route().f32_min_cols();

    // Both dispatchers reject `m == 0 || k == 0 || n == 0` before selecting.
    assert_eq!(
        prime_gemm_route::<251>(0, K, cols),
        PrimeGemmRoute::Deferred
    );
    assert_eq!(
        prime_gemm_route::<251>(M, 0, cols),
        PrimeGemmRoute::Deferred
    );
    assert_eq!(prime_gemm_route::<251>(M, K, 0), PrimeGemmRoute::Deferred);
}

#[test]
fn wide_montgomery_dispatch_obeys_l2_and_exactness() {
    fn check<const P: u64>(k: usize, digits: usize) {
        let (mr, nr) = gf2_core::tuning::MontgomeryGemm::default().tile.shape();
        let rows = gf2_core::tuning::host_caches().l2.div_ceil(8 * k).max(mr);
        let cols = rows.max(nr);
        let route = prime_gemm_route::<P>(rows, k, cols);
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
            prime_gemm_route::<P>(rows - 1, k, cols),
            PrimeGemmRoute::Deferred
        );
        assert_eq!(
            prime_gemm_route::<P>(rows, k, cols - 1),
            PrimeGemmRoute::Deferred
        );
    }

    check::<65_537>(256, 1);
    check::<16_777_213>(256, 2);
    check::<2_147_483_629>(1024, 2);
    check::<4_294_967_291>(1024, 2);
    check::<{ (1 << 62) - 57 }>(2048, 3);
    check::<{ (1 << 63) - 25 }>(2049, 4);
}

//! Production-dispatch witness: runs the public `gemm` entry point, reads
//! back the arm the dispatcher recorded at its kernel-invocation site, and
//! compares it with the route `reference::prime_gemm_route` reports for the
//! same cell.
#![cfg(feature = "simd")]

use gf2_core::bench_seed::fp_matrix_from_seed;
use gf2_core::field::matrix::{gemm, observe_gemm, FieldMatrix};
use gf2_core::field::resources::{Ordinary, Prepare, Prohibit, ResourceMarker};
use gf2_core::field::FiniteField;
use gf2_core::gfp::simd_ops::PrimeGemmRoute;
use gf2_core::gfp::Fp;
use gf2_core::reference::{self, Routes};
use gf2_core::tuning::CoreTuning;

/// The fixed medium output width from which ordinary GEMM takes the f64 cascade.
const MEDIUM_F64_WIDTH: usize = 512;

fn byte_baseline() -> PrimeGemmRoute {
    if gf2_kernels_simd::fp_small::detect().is_some() {
        PrimeGemmRoute::ByteLaneBaseline
    } else {
        PrimeGemmRoute::ScalarByte
    }
}

fn executed_route<const Q: u64>(m: usize, k: usize, n: usize) -> PrimeGemmRoute {
    let a = fp_matrix_from_seed::<Q>(m, k, 0x5eed_0001);
    let b = fp_matrix_from_seed::<Q>(k, n, 0x5eed_0002);

    let (_product, observation) = observe_gemm(|| gemm(&a, &b));
    observation.prime_route().expect(
        "the public gemm entry point did not reach a prime-field GEMM dispatcher for this shape",
    )
}

#[test]
fn gf251_ordinary_products_execute_byte_lanes_at_every_width() {
    for (m, k, n) in [(4, 64, 511), (4, 64, 512), (4, 64, 1024), (64, 256, 2048)] {
        assert_eq!(
            reference::prime_gemm_route::<Fp<251>>(Routes::AUTOMATIC, m, k, n),
            byte_baseline(),
            "{m}×{k}×{n}"
        );
        assert_eq!(
            executed_route::<251>(m, k, n),
            byte_baseline(),
            "{m}×{k}×{n}"
        );
    }
}

#[test]
fn gf251_rectangles_execute_the_integer_panel_when_it_fits() {
    let caches = gf2_core::tuning::host_caches();
    for n in [8, 32] {
        let expected = if gf2_kernels_simd::fp_small_panel::detect().is_some()
            && 2 * n <= caches.line
            && 1024 * n <= caches.l2 / 2
        {
            PrimeGemmRoute::U8Panel
        } else {
            byte_baseline()
        };
        assert_eq!(
            reference::prime_gemm_route::<Fp<251>>(Routes::AUTOMATIC, 1024, 1024, n),
            expected
        );
        assert_eq!(executed_route::<251>(1024, 1024, n), expected);
    }
}

#[test]
fn gf251_reports_the_lane_width_of_the_executed_baseline() {
    let (m, k, n) = (4, 64, 511);

    let reported = reference::prime_gemm_route::<Fp<251>>(Routes::AUTOMATIC, m, k, n);
    assert_eq!(executed_route::<251>(m, k, n), reported);
    assert_eq!(reported, byte_baseline());
    assert_eq!(
        Fp::<251>::gemm_capability(gf2_core::reference::Routes::AUTOMATIC, m, k, n).lane_width,
        reported.lane_width()
    );
}

#[test]
fn a_neighbouring_small_prime_executes_the_reported_baseline() {
    let (m, k, n) = (4, 64, 512);

    let reported = reference::prime_gemm_route::<Fp<241>>(Routes::AUTOMATIC, m, k, n);
    assert_eq!(executed_route::<241>(m, k, n), reported);
    assert_eq!(reported, byte_baseline());
}

#[test]
fn a_medium_prime_above_the_column_bound_executes_the_reported_cascade() {
    let cols = MEDIUM_F64_WIDTH;
    let (m, k, n) = (4, 64, cols);

    let reported = reference::prime_gemm_route::<Fp<65521>>(Routes::AUTOMATIC, m, k, n);
    assert_eq!(executed_route::<65521>(m, k, n), reported);
    assert_eq!(reported, PrimeGemmRoute::F64Cascade);
}

#[test]
fn a_medium_prime_below_the_column_bound_executes_the_reported_baseline() {
    let cols = MEDIUM_F64_WIDTH;
    let (m, k, n) = (4, 64, cols - 1);

    let reported = reference::prime_gemm_route::<Fp<65521>>(Routes::AUTOMATIC, m, k, n);
    assert_eq!(executed_route::<65521>(m, k, n), reported);
    assert_eq!(reported, PrimeGemmRoute::U16Panel);
}

#[path = "support/core_tuning.rs"]
mod support;

support::fresh_tuning_test!(gf251_skinny_baseline_executes_byte_dots, {
    use gf2_core::tuning::{self, CoreSelectors, SkinnyOutputGemm, SkinnyOutputRoute};
    let mut selectors = CoreSelectors::CONSERVATIVE;
    selectors.gemm = selectors.gemm.with_skinny_output(SkinnyOutputGemm {
        route: SkinnyOutputRoute::Baseline,
        ..Default::default()
    });
    tuning::install(support::prepared_core(CoreTuning::from_selectors(
        selectors,
    )))
    .unwrap();
    assert_eq!(executed_route::<251>(8, 64, 8), byte_baseline());
});

/// The reported route, after checking that a product over `Fp<Q, M>` runs it.
fn confirmed_route<const Q: u64, M: ResourceMarker>(
    m: usize,
    k: usize,
    n: usize,
) -> PrimeGemmRoute {
    let reported = reference::prime_gemm_route::<Fp<Q, M>>(Routes::AUTOMATIC, m, k, n);
    let a = FieldMatrix::new(m, k, Fp::<Q, M>::new(3));
    let b = FieldMatrix::new(k, n, Fp::<Q, M>::new(5));
    let (product, observation) = observe_gemm(|| gemm(&a, &b));
    assert_eq!(
        product,
        FieldMatrix::new(m, n, Fp::<Q, M>::new(15 * k as u64))
    );
    assert_eq!(
        observation.prime_route(),
        (reported != PrimeGemmRoute::Deferred).then_some(reported),
        "{:?}, Fp<{Q}>, {m}×{k}×{n}",
        M::POLICY
    );
    reported
}

#[test]
fn route_and_product_agree_across_resource_markers() {
    fn check<const Q: u64>(m: usize, k: usize, n: usize) {
        let route = confirmed_route::<Q, Ordinary>(m, k, n);
        assert_eq!(route == PrimeGemmRoute::Deferred, Q == 2);
        assert_eq!(confirmed_route::<Q, Prepare>(m, k, n), route);
        assert_eq!(confirmed_route::<Q, Prohibit>(m, k, n), route);
    }
    check::<2>(4, 65, 8);
    check::<3>(4, 65, 8);
    check::<7>(4, 65, 8);
    check::<251>(17, 129, 19);
    for (m, k, n) in [(4, 64, 8), (4, 64, MEDIUM_F64_WIDTH)] {
        check::<251>(m, k, n);
        // Medium-prime products read no optional table.
        let medium = confirmed_route::<65521, Ordinary>(m, k, n);
        assert_eq!(confirmed_route::<65521, Prepare>(m, k, n), medium);
        assert_eq!(confirmed_route::<65521, Prohibit>(m, k, n), medium);
    }
}

//! Word and resident elimination share the same prime-field contract.
use gf2_core::bench_seed::{fp_matrix_from_seed, fp_vec_from_seed};
use gf2_core::field::ple::{
    last_effective_ple_base_route, max_effective_panel_dispatch_cols,
    reset_last_effective_ple_base_route, reset_max_effective_panel_dispatch_cols,
};
use gf2_core::field::triangular::{
    last_effective_triangular_route, reset_last_effective_triangular_route, TriangularRoute,
};
use gf2_core::field::{
    matrix::{gemm, observe_gemm, FieldMatrix},
    test_random_matrix::direct_rref_oracle_fp,
};
use gf2_core::gfp::Fp;
use gf2_core::reference::{DenseInverse, Routes, TriangularLeaf};
use gf2_core::tuning::{
    self, CoreSelectors, CoreTuning, PleSelectors, PrimeRouteSelectors, TriangularSelectors,
};

#[path = "support/core_tuning.rs"]
mod support;

fn check<const P: u64>(routes: Routes, a: FieldMatrix<Fp<P>>) {
    let on = routes.on(&a);
    let held = on.ple_quiet_for_test();
    assert_eq!(on.ple(), held);
    let (p, l, e) = held.clone().into_factors();
    let rank = e.rows();
    assert_eq!(p.apply(&gemm(&l, &e)), a);
    let (m, n) = a.shape();
    let mut echelon = FieldMatrix::new(m, n, Fp::new(0));
    for i in 0..rank {
        echelon.row_mut(i).clone_from_slice(e.row(i));
    }
    assert_eq!(on.echelon_form(), (echelon, rank));
    assert_eq!(on.rref(), (direct_rref_oracle_fp(&a), rank));
    if m == n {
        let b = fp_vec_from_seed(n, 31);
        let x = on.solve(&b);
        assert_eq!(x.is_some(), rank == n);
        if let Some(x) = x {
            assert_eq!(a.matvec(&x), b);
        }
        let identity = FieldMatrix::identity(n);
        let inverse = on.inv();
        assert_eq!(inverse, on.solve_batch(&identity));
        assert_eq!(inverse, routes.on(&held).inv());
        let factors = routes.with_dense_inverse(DenseInverse::TriangularFactors);
        assert_eq!(inverse, factors.on(&a).inv());
        if let Some(inverse) = inverse {
            assert_eq!(gemm(&a, &inverse), identity);
        }
    }
}

const NARROW_LEAF: usize = 5;

fn narrow_leaf() -> Routes {
    let leaf = std::num::NonZeroUsize::new(NARROW_LEAF).unwrap();
    Routes::AUTOMATIC.with_triangular_leaf(TriangularLeaf::MaxDim(leaf))
}

fn cases<const P: u64>(routes: Routes) {
    for n in [0, 1, 63, 64, 65] {
        let mut a = fp_matrix_from_seed::<P>(n, n, 0xc0ffee);
        check(routes, a.clone());
        for i in 0..n {
            a.row_mut(i)[..n - 1 - i].fill(Fp::new(0));
            a.set(i, n - 1 - i, Fp::new(1));
        }
        if n > 2 {
            // Compose the reversal with a transposition to distinguish P from its inverse.
            a.swap_rows(0, 1);
        }
        check(routes, a.clone());
        if n > 0 {
            a.row_mut(n / 2).fill(Fp::new(0));
            check(routes, a);
        }
    }
    for (m, n) in [(0, 65), (65, 0), (65, 259), (259, 65)] {
        let mut a = fp_matrix_from_seed::<P>(m, n, 42);
        for i in 0..m {
            for j in 0..n {
                if j % 3 == 0 || i % 11 == 0 {
                    a.set(i, j, Fp::new(0));
                }
            }
        }
        check(routes, a);
    }
}

fn with_min_order(mut selectors: CoreSelectors, min_order: usize) -> CoreSelectors {
    let p = &selectors.prime_route;
    selectors.prime_route = PrimeRouteSelectors::try_new(min_order, p.f64_k_chunk_cap()).unwrap();
    selectors
}

fn check_route(selectors: CoreSelectors, routes: Routes) {
    tuning::install(support::prepared_core(CoreTuning::from_selectors(
        selectors,
    )))
    .unwrap();
    cases::<7>(routes);
    cases::<31>(routes);
    cases::<251>(routes);
    cases::<257>(routes);
    cases::<65521>(routes);
    cases::<1000003>(routes);
    // Exact to order 520 (`(p-1)+520(p-1)^2 < 2^53`), above every case.
    cases::<4161881>(routes);
    cases::<4294967291>(routes);
}

/// Resident windows over this order span whole 12-column strips, so a panel
/// base narrower than a strip is reached only through the word driver.
const SELECTOR_ORDER: usize = 192;

/// Installs PLE and panel-row overrides, forces a narrow leaf, and checks that
/// RREF, solve and inversion observe the routes word PLE takes under them,
/// with correct results.
fn check_selectors(min_order: usize, panel_base_max_cols: usize, scalar_base_max_cols: usize) {
    let mut selectors = with_min_order(CoreSelectors::CONSERVATIVE, min_order);
    let ple = &selectors.ple;
    selectors.ple = PleSelectors::try_new(
        Some(panel_base_max_cols),
        scalar_base_max_cols,
        ple.panel_byte_lane_max_cols(),
        ple.panel_u16_lane_max_cols(),
    )
    .unwrap();
    let tri = &selectors.triangular;
    selectors.triangular = TriangularSelectors::try_new(
        tri.trsm_blocked_min_dim(),
        13, // Panels end inside a four-row register tile.
    )
    .unwrap();
    tuning::install(support::prepared_core(CoreTuning::from_selectors(
        selectors,
    )))
    .unwrap();

    let n = SELECTOR_ORDER;
    let a = fp_matrix_from_seed::<65521>(n, n, 7);
    let b = fp_vec_from_seed(n, 31);
    let reset = || {
        reset_max_effective_panel_dispatch_cols();
        reset_last_effective_ple_base_route();
        reset_last_effective_triangular_route();
    };
    let routes = narrow_leaf();
    let on = routes.on(&a);
    reset();
    let _ = on.ple();
    let panel = max_effective_panel_dispatch_cols();
    let base = last_effective_ple_base_route();
    assert!(base.is_some_and(|(cols, _)| cols == scalar_base_max_cols));
    // With the u16 panel kernel present, the panel checks below see it run:
    // directly at 32 columns, and at 8 columns only from the word driver the
    // resident route falls back to. A scalar base over the whole order runs
    // that driver's direct elimination.
    if cfg!(feature = "simd") && gf2_kernels_simd::fp_medium_ple::detect().is_some() {
        assert_eq!(panel.is_some(), scalar_base_max_cols < n);
    }
    let check_ple = |op: &str| {
        let cols = max_effective_panel_dispatch_cols();
        assert_eq!(cols.is_some(), panel.is_some(), "{op}: panel base");
        assert!(
            cols.is_none_or(|c| c <= panel_base_max_cols),
            "{op}: {cols:?}"
        );
        assert_eq!(last_effective_ple_base_route(), base, "{op}");
    };
    let triangular = Some((NARROW_LEAF, TriangularRoute::Recursive));

    reset();
    assert_eq!(on.rref(), (direct_rref_oracle_fp(&a), n));
    check_ple("rref");
    reset();
    let x = on.solve(&b).expect("full rank");
    check_ple("solve");
    assert_eq!(last_effective_triangular_route(), triangular, "solve");
    assert_eq!(a.matvec(&x), b);
    reset();
    let inverse = on.inv().expect("full rank");
    check_ple("inv");
    assert_eq!(last_effective_triangular_route(), triangular, "inv");
    let identity = FieldMatrix::identity(n);
    assert_eq!(gemm(&a, &inverse), identity);
    assert_eq!(Some(inverse), on.solve_batch(&identity));

    cases::<7>(routes);
    cases::<251>(routes);
    cases::<65521>(routes);
    cases::<1000003>(routes);
}

/// Installs a zero byte panel width, which leaves byte primes without their
/// panel lane. Below `min_order` they keep word elimination, whose Schur
/// updates are GEMMs; at or above it they take the resident route, which runs
/// none. Either way the results equal the word route's.
fn check_without_byte_lane(min_order: usize) {
    let mut selectors = with_min_order(CoreSelectors::CONSERVATIVE, min_order);
    let ple = &selectors.ple;
    selectors.ple = PleSelectors::try_new(
        None,
        ple.scalar_base_max_cols(),
        0,
        ple.panel_u16_lane_max_cols(),
    )
    .unwrap();
    tuning::install(support::prepared_core(CoreTuning::from_selectors(
        selectors,
    )))
    .unwrap();
    assert_eq!(tuning::active().ple().panel_byte_lane_max_cols(), 0);

    fn routes<const P: u64>(resident: bool) {
        let n = SELECTOR_ORDER;
        let a = fp_matrix_from_seed::<P>(n, n, 7);
        let b = fp_vec_from_seed(n, 31);
        let identity = FieldMatrix::identity(n);
        let ((rref, x, inverse, echelon), observed) =
            observe_gemm(|| (a.rref(), a.solve(&b), a.inv(), a.echelon_form()));
        let products = !observed.tiles().is_empty();
        #[cfg(feature = "simd")]
        let products = products || observed.prime_route().is_some();
        assert_eq!(products, !resident, "GF({P})");
        assert_eq!(rref, (direct_rref_oracle_fp(&a), n));
        assert_eq!(a.matvec(&x.expect("full rank")), b);
        assert_eq!(gemm(&a, &inverse.expect("full rank")), identity);
        assert_eq!(echelon.1, n);
    }
    #[cfg(feature = "simd")]
    let resident = min_order == 0 && {
        let a = fp_matrix_from_seed::<1000003>(SELECTOR_ORDER, SELECTOR_ORDER, 7);
        observe_gemm(|| a.rref()).1.prime_route().is_none()
    };
    #[cfg(not(feature = "simd"))]
    let resident = false;
    routes::<7>(resident);
    routes::<31>(resident);
    routes::<251>(resident);
    cases::<7>(Routes::AUTOMATIC);
    cases::<31>(Routes::AUTOMATIC);
    cases::<251>(Routes::AUTOMATIC);
}

support::fresh_tuning_test!(
    word,
    {
        let mut selectors = with_min_order(CoreSelectors::CONSERVATIVE, usize::MAX);
        let tri = &selectors.triangular;
        selectors.triangular =
            TriangularSelectors::try_new(tri.trsm_blocked_min_dim(), 13).unwrap();
        check_route(selectors, narrow_leaf());
    },
    resident_when_available,
    {
        check_route(
            with_min_order(CoreSelectors::CONSERVATIVE, 0),
            Routes::AUTOMATIC,
        );
    },
    word_panel_selectors,
    {
        check_selectors(usize::MAX, 32, 1);
    },
    resident_panel_selectors,
    {
        check_selectors(0, 32, 1);
    },
    word_sub_strip_panel_selector,
    {
        check_selectors(usize::MAX, 8, 1);
    },
    resident_sub_strip_panel_selector,
    {
        check_selectors(0, 8, 1);
    },
    word_scalar_base_selector,
    {
        check_selectors(usize::MAX, 32, 256);
    },
    resident_scalar_base_selector,
    {
        check_selectors(0, 32, 256);
    },
    word_without_byte_lane,
    {
        check_without_byte_lane(usize::MAX);
    },
    resident_without_byte_lane,
    {
        check_without_byte_lane(0);
    },
    gf251_forced_integer_panel,
    {
        #[cfg(feature = "simd")]
        gf2_core::gfp::simd_ops::force_gf251_gemm_route(Some(
            gf2_core::gfp::simd_ops::PrimeGemmRoute::U8Panel,
        ));
        byte_neighbour_cases();
    },
    gf251_forced_byte_lanes,
    {
        #[cfg(feature = "simd")]
        gf2_core::gfp::simd_ops::force_gf251_gemm_route(Some(
            gf2_core::gfp::simd_ops::PrimeGemmRoute::ByteLaneBaseline,
        ));
        byte_neighbour_cases();
    },
    forced_f32_depth,
    {
        #[cfg(feature = "simd")]
        {
            let a = fp_matrix_from_seed::<251>(259, 259, 0xc0ffee);
            let fixed = observe_gemm(|| a.clone().ple()).1.prime_depth();
            let available = gf2_kernels_simd::fp_small_f32::detect().is_some();
            assert_eq!(fixed.is_some_and(|depth| depth > 7), available);
            gf2_core::gfp::simd_ops::force_f32_depth(std::num::NonZeroUsize::new(7));
            let (_, observed) = observe_gemm(|| a.ple());
            assert_eq!(observed.prime_depth(), available.then_some(7));
        }
        byte_neighbour_cases();
    }
);

/// Word elimination over GF(251), its byte neighbour GF(241) and the first
/// medium prime, whose Schur updates take the routes in force.
fn byte_neighbour_cases() {
    cases::<241>(Routes::AUTOMATIC);
    cases::<251>(Routes::AUTOMATIC);
    cases::<257>(Routes::AUTOMATIC);
}

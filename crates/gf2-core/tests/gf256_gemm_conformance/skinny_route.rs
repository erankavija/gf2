use std::num::NonZeroUsize;

use gf2_core::field::FiniteField;
use gf2_core::gf2m::{
    take_small_degree_gemm_route, Gf2mWide, Gf2mWideConfig, SmallDegreeGemmRoute,
};
use gf2_core::reference::{Extent, Routes, SkinnyBytes, SkinnyLimits, SkinnyOutput};
use gf2_core::tuning;

use super::small_degree::{check_product, check_products, Config, Shape};
use super::{reaches_the_hook, seeded_bytes, DvbT2Degree16, Gf2m256Cfg};

type Quartic = Config<4, 0x13>;

fn assert_route(shape: Shape, route: SmallDegreeGemmRoute) {
    assert_eq!(
        take_small_degree_gemm_route(),
        reaches_the_hook(shape).then_some(route),
        "product shape {shape:?}"
    );
}

#[test]
fn automatic_route_observes_reuse_and_packed_row_width() {
    let caches = tuning::host_caches();
    for (m, n, words) in [(19, 8, 1), (20, 8, 1), (20, 32, 2)] {
        let expected = if m == 20 && caches.line >= 8 * words && caches.l1d / 2 >= 128 * words {
            SmallDegreeGemmRoute::NewtonJohn
        } else {
            SmallDegreeGemmRoute::Baseline
        };
        let a = vec![2; m];
        let b: Vec<_> = seeded_bytes(0x9eed_0014, n)
            .into_iter()
            .map(|value| value & 0xf)
            .collect();
        check_product::<Quartic>(Routes::AUTOMATIC, (m, 1, n), &a, &b, || {
            assert_route((m, 1, n), expected)
        });
    }

    let n = caches.line / 8 * 16 + 1;
    check_product::<Quartic>(Routes::AUTOMATIC, (20, 1, n), &[2; 20], &vec![3; n], || {
        assert_route((20, 1, n), SmallDegreeGemmRoute::Baseline)
    });
}

#[test]
fn one_word_small_degree_products_match_schoolbook() {
    let caches = tuning::host_caches();
    check_products(Routes::AUTOMATIC, |degree, shape @ (m, _, n)| {
        let order = 1 << degree;
        let slots = 64 / degree.next_power_of_two();
        let row_bytes = 8 * n.div_ceil(slots);
        let route = if m >= order + degree
            && row_bytes <= caches.line
            && order * row_bytes <= caches.l1d / 2
        {
            SmallDegreeGemmRoute::NewtonJohn
        } else {
            SmallDegreeGemmRoute::Baseline
        };
        assert_route(shape, route);
    });
}

fn assert_decline_leaves_output<const N: usize, Cfg: Gf2mWideConfig<N>>(
    routes: Routes,
    value: Gf2mWide<N, Cfg>,
    (m, k, n): Shape,
) {
    let mut part = Default::default();
    for lend in [false, true] {
        let mut out = [value];
        assert!(!Gf2mWide::try_simd_gemm_row_major(
            routes,
            &[value],
            &[value],
            m,
            k,
            n,
            &mut out,
            lend.then_some(&mut part)
        ));
        assert_eq!(out, [value]);
        assert_eq!(
            take_small_degree_gemm_route(),
            (N == 1 && (2..=7).contains(&Cfg::M)).then_some(SmallDegreeGemmRoute::Baseline)
        );
    }
}

#[test]
fn baseline_matches_schoolbook() {
    let routes = Routes::AUTOMATIC.with_skinny_output(SkinnyOutput::Baseline);
    check_products(routes, |_, shape| {
        assert_route(shape, SmallDegreeGemmRoute::Baseline)
    });
}

#[test]
fn quartic_rows_match_schoolbook_across_partial_table_groups() {
    let routes = super::with_byte_cap(256);
    let residues = |seed, len| {
        seeded_bytes(seed, len)
            .into_iter()
            .map(|byte| byte & 15)
            .collect::<Vec<_>>()
    };
    let (m, k) = (21, 65);
    let a = residues(0x9eed_0044, m * k);
    for n in [1, 7, 8, 9] {
        let shape = (m, k, n);
        let b = residues(0x9eed_0045, k * n);
        check_product::<Quartic>(routes, shape, &a, &b, || {
            assert_route(shape, SmallDegreeGemmRoute::NewtonJohn)
        });
        check_product::<Config<4, 0x19>>(routes, shape, &a, &b, || {
            assert_route(shape, SmallDegreeGemmRoute::NewtonJohn)
        });
    }
}

#[test]
fn forced_newton_john_matches_schoolbook() {
    let routes = super::with_byte_cap(1).with_skinny_output(super::FORCE);
    check_products(routes, |_, shape| {
        assert_route(shape, SmallDegreeGemmRoute::NewtonJohn)
    });
    let n = tuning::host_caches().line / 8 * 16 + 1;
    check_product::<Quartic>(routes, (1, 1, n), &[2], &vec![3; n], || {
        assert_route((1, 1, n), SmallDegreeGemmRoute::NewtonJohn)
    });
    assert_decline_leaves_output(routes, Gf2mWide::<1, DvbT2Degree16>::from_u64(7), (1, 1, 1));
    assert_decline_leaves_output(routes, Gf2mWide::<4, Gf2m256Cfg>::from_u64(7), (1, 1, 1));
    assert_decline_leaves_output(routes, Gf2mWide::<1, Quartic>::from_u64(7), (1, 1, 2));
    assert_decline_leaves_output(routes, Gf2mWide::<1, Quartic>::from_u64(7), (1, 0, 1));
    assert_decline_leaves_output(
        routes,
        Gf2mWide::<1, Quartic>::from_u64(7),
        (usize::MAX, 2, 1),
    );
}

#[test]
fn impossible_budget_declines_before_writing() {
    let routes = super::with_byte_cap(127).with_skinny_output(SkinnyOutput::Admit(
        SkinnyLimits::AUTOMATIC.with_min_rows(Extent::Exactly(NonZeroUsize::new(1).unwrap())),
    ));
    check_product::<Quartic>(routes, (20, 1, 8), &[2; 20], &[3; 8], || {
        assert_route((20, 1, 8), SmallDegreeGemmRoute::Baseline)
    });
    assert_decline_leaves_output(routes, Gf2mWide::<1, Quartic>::from_u64(7), (1, 1, 1));
}

#[test]
fn automatic_limits_are_overridable() {
    let routes = super::with_byte_cap(128).with_skinny_output(SkinnyOutput::Admit(
        SkinnyLimits::AUTOMATIC
            .with_min_rows(Extent::Exactly(NonZeroUsize::new(1).unwrap()))
            .with_min_inner(Extent::Exactly(NonZeroUsize::new(2).unwrap()))
            .with_min_cols(Extent::Exactly(NonZeroUsize::new(3).unwrap()))
            .with_max_cols(Extent::Exactly(NonZeroUsize::new(3).unwrap())),
    ));
    // A quartic table takes 16 packed words. Vary only the byte limit
    // and reuse the original routes at the exact fit below.
    let tight = routes.with_skinny_bytes(SkinnyBytes::AtMost(NonZeroUsize::new(127).unwrap()));
    check_product::<Quartic>(tight, (1, 2, 3), &[2; 2], &[3; 6], || {
        assert_route((1, 2, 3), SmallDegreeGemmRoute::Baseline)
    });
    for (k, n, route) in [
        (1, 3, SmallDegreeGemmRoute::Baseline),
        (2, 2, SmallDegreeGemmRoute::Baseline),
        (2, 3, SmallDegreeGemmRoute::NewtonJohn),
        (2, 4, SmallDegreeGemmRoute::Baseline),
    ] {
        check_product::<Quartic>(routes, (1, k, n), &vec![2; k], &vec![3; k * n], || {
            assert_route((1, k, n), route)
        });
    }
}

use std::num::NonZeroUsize;

use gf2_core::field::FiniteField;
use gf2_core::gf2m::{take_small_degree_gemm_route, Gf2mWide, SmallDegreeGemmRoute};
use gf2_core::tuning::{self, CoreSelectors, CoreTuning, SkinnyOutputGemm, SkinnyOutputRoute};

use super::small_degree::{check_product, check_products, Config, Shape};
use super::{reaches_the_hook, seeded_bytes, support, Gf2m16Cfg, Gf2m256Cfg};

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
        check_product::<Quartic>((m, 1, n), &a, &b);
        assert_route((m, 1, n), expected);
    }

    let n = caches.line / 8 * 16 + 1;
    check_product::<Quartic>((20, 1, n), &[2; 20], &vec![3; n]);
    assert_route((20, 1, n), SmallDegreeGemmRoute::Baseline);
}

fn install(options: SkinnyOutputGemm) {
    let mut selectors = CoreSelectors::CONSERVATIVE;
    selectors.gemm = selectors.gemm.with_skinny_output(options);
    tuning::install(support::prepared_core(CoreTuning::from_selectors(
        selectors,
    )))
    .unwrap();
}

fn assert_decline_leaves_output<F: FiniteField + Copy>(value: F, (m, k, n): Shape) {
    let mut out = [value];
    assert!(!F::try_simd_gemm_row_major(
        &[value],
        &[value],
        m,
        k,
        n,
        &mut out
    ));
    assert_eq!(out, [value]);
    assert_eq!(
        take_small_degree_gemm_route(),
        Some(SmallDegreeGemmRoute::Baseline)
    );
}

support::fresh_tuning_test!(
    baseline_matches_schoolbook,
    {
        install(SkinnyOutputGemm {
            route: SkinnyOutputRoute::Baseline,
            ..SkinnyOutputGemm::default()
        });
        check_products(|shape| assert_route(shape, SmallDegreeGemmRoute::Baseline));
    },
    forced_newton_john_matches_schoolbook,
    {
        install(SkinnyOutputGemm {
            route: SkinnyOutputRoute::ForceSkinny,
            max_bytes: NonZeroUsize::new(1024),
            ..SkinnyOutputGemm::default()
        });
        check_products(|shape| assert_route(shape, SmallDegreeGemmRoute::NewtonJohn));
        assert_decline_leaves_output(Gf2mWide::<1, Gf2m16Cfg>::from_u64(7), (1, 1, 1));
        assert_decline_leaves_output(Gf2mWide::<4, Gf2m256Cfg>::from_u64(7), (1, 1, 1));
        assert_decline_leaves_output(Gf2mWide::<1, Quartic>::from_u64(7), (1, 1, 2));
        assert_decline_leaves_output(Gf2mWide::<1, Quartic>::from_u64(7), (1, 0, 1));
        assert_decline_leaves_output(Gf2mWide::<1, Quartic>::from_u64(7), (usize::MAX, 2, 1));
    },
    impossible_budget_declines_before_writing,
    {
        install(SkinnyOutputGemm {
            route: SkinnyOutputRoute::ForceSkinny,
            max_bytes: NonZeroUsize::new(127),
            ..SkinnyOutputGemm::default()
        });
        check_product::<Quartic>((20, 1, 8), &[2; 20], &[3; 8]);
        assert_route((20, 1, 8), SmallDegreeGemmRoute::Baseline);
        assert_decline_leaves_output(Gf2mWide::<1, Quartic>::from_u64(7), (1, 1, 1));
    },
    automatic_limits_are_overridable,
    {
        install(SkinnyOutputGemm {
            min_rows: NonZeroUsize::new(1),
            min_inner: NonZeroUsize::new(2),
            min_cols: NonZeroUsize::new(3),
            max_cols: NonZeroUsize::new(3),
            max_bytes: NonZeroUsize::new(128),
            ..SkinnyOutputGemm::default()
        });
        for (k, n, route) in [
            (1, 3, SmallDegreeGemmRoute::Baseline),
            (2, 2, SmallDegreeGemmRoute::Baseline),
            (2, 3, SmallDegreeGemmRoute::NewtonJohn),
            (2, 4, SmallDegreeGemmRoute::Baseline),
        ] {
            check_product::<Quartic>((1, k, n), &vec![2; k], &vec![3; k * n]);
            assert_route((1, k, n), route);
        }
    }
);

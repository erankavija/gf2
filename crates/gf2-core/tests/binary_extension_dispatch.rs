use gf2_core::bench_seed::{field_matrix_with_rank_from_seed, gf2m_wide_1_matrix_from_seed};
use gf2_core::field::axiom_tests::test_const_field_axioms;
use gf2_core::field::matrix::{
    gemm, gemm_axpy_into_view_with_panel_threshold, gemm_axpy_route, last_gemm_axpy_dispatch_route,
    FieldMatrix, GemmAxpyRoute,
};
use gf2_core::field::panel_gemm::PanelThreshold;
use gf2_core::field::FiniteField;
use gf2_core::gf2m::{
    Gf2mElement_, Gf2mField_, Gf2mWide, Gf2mWideConfig, Poly11b, Poly11d, ScalarDispatch,
};
use gf2_core::tuning::{self, CoreSelectors, CoreTuning, SkinnyOutputGemm, SkinnyOutputRoute};
use proptest::prelude::*;

#[path = "support/core_tuning.rs"]
mod support;

struct BinaryModulus<const DEGREE: usize, const LOW: u64>;

impl<const DEGREE: usize, const LOW: u64> Gf2mWideConfig<1> for BinaryModulus<DEGREE, LOW> {
    const M: usize = DEGREE;
    const MODULUS: [u64; 1] = [LOW];
}

type Degree4 = BinaryModulus<4, 0x3>;
type Degree16 = BinaryModulus<16, 0x2d>;
type Degree32 = BinaryModulus<32, 0x8299>;
type Scalar = Gf2mElement_<u128>;

// The u128 runtime carrier uses schoolbook arithmetic and has no whole-GEMM hook here.
fn scalar_field<C: Gf2mWideConfig<1>>() -> Gf2mField_<u128> {
    Gf2mField_::new(C::M, (1 << C::M) | u128::from(C::MODULUS[0]))
}

#[test]
fn field_laws_and_products_match_scalar() {
    fn check<C: Gf2mWideConfig<1>>() {
        let order = 1u64 << C::M;
        test_const_field_axioms((0..order).prop_map(Gf2mWide::<1, C>::from_u64).boxed(), 2);
        let field = scalar_field::<C>();
        let values: Vec<_> = if C::M == 4 {
            (0..order).collect()
        } else {
            [0, order - 1]
                .into_iter()
                .chain((0..C::M).map(|i| 1 << i))
                .collect()
        };
        for &a in &values {
            for &b in &values {
                let expected = field.element(a.into()) * field.element(b.into());
                let product = Gf2mWide::<1, C>::from_u64(a).mul_ref(&Gf2mWide::from_u64(b));
                assert_eq!(
                    u128::from(product.words()[0]),
                    expected.value(),
                    "degree {}, {a:#x} × {b:#x}",
                    C::M
                );
            }
        }
    }

    check::<Degree4>();
    check::<Poly11b>();
    check::<Poly11d>();
    check::<Degree16>();
    check::<Degree32>();
}

fn map_matrix<F: FiniteField, G: FiniteField>(
    a: &FieldMatrix<F>,
    zero: G,
    map: impl Fn(&F) -> G,
) -> FieldMatrix<G> {
    let mut out = FieldMatrix::new(a.rows(), a.cols(), zero);
    for i in 0..a.rows() {
        for (dst, src) in out.row_mut(i).iter_mut().zip(a.row(i)) {
            *dst = map(src);
        }
    }
    out
}

fn check_matrices<C: Gf2mWideConfig<1>>() {
    let field = scalar_field::<C>();
    let to_scalar = |a: &FieldMatrix<Gf2mWide<1, C>>| {
        map_matrix(a, field.element(0), |x| field.element(x.words()[0].into()))
    };
    let to_wide = |a: &FieldMatrix<Scalar>| {
        map_matrix(
            a,
            Gf2mWide::zero(),
            |x| Gf2mWide::from_u64(x.value() as u64),
        )
    };
    let classical = cfg!(feature = "simd")
        && match C::M {
            8 => gf2_kernels_simd::gf256_region::detect().is_some(),
            16 | 32 => gf2_kernels_simd::gf2m_gemm::detect().is_some(),
            _ => false,
        };

    for n in [0usize, 1, 63, 64, 65] {
        let a = gf2m_wide_1_matrix_from_seed::<C>(n, n, 0xc0ffee);
        let b = gf2m_wide_1_matrix_from_seed::<C>(n, n, 0xc0ffee + 1);
        let product = gemm(&to_scalar(&a), &to_scalar(&b));
        assert_eq!(
            to_scalar(&gemm(&a, &b)),
            product,
            "degree {}, order {n}",
            C::M
        );

        let one = Gf2mWide::one();
        let mut trailing = b.clone();
        gemm_axpy_into_view_with_panel_threshold(
            one,
            &a.submat(.., ..),
            &b.submat(.., ..),
            one,
            trailing.submat_mut(.., ..),
            PanelThreshold::Structural,
        );
        let route = if classical && gemm_axpy_route(n, n, n) == GemmAxpyRoute::WholeGemm {
            GemmAxpyRoute::WholeGemm
        } else {
            GemmAxpyRoute::PerCell
        };
        assert_eq!(
            last_gemm_axpy_dispatch_route(),
            Some(route),
            "degree {}, order {n}",
            C::M
        );
        let expected = product + to_scalar(&b);
        assert_eq!(to_scalar(&trailing), expected);

        if (2..=7).contains(&C::M) {
            let mut schur = b.clone();
            let used = Gf2mWide::try_simd_schur_update(
                &a.submat(.., ..),
                &b.submat(.., ..),
                &mut schur.submat_mut(.., ..),
            );
            let enabled = n != 0
                && tuning::active().gemm().skinny_output().route != SkinnyOutputRoute::Baseline
                && gemm_axpy_route(n, n, n) == GemmAxpyRoute::WholeGemm;
            assert_eq!(
                used,
                enabled,
                "Schur update over degree {}, order {n}",
                C::M
            );
            if used {
                assert_eq!(to_scalar(&schur), expected);
            } else {
                assert_eq!(schur, b);
            }
        }

        for rank in [n, n.saturating_sub(1)] {
            let scalar = field_matrix_with_rank_from_seed(&field.element(0), n, n, rank, 0xbeef);
            let wide = to_wide(&scalar);
            let (p, l, e, r) = scalar.ple();
            let (wp, wl, we, wr) = wide.ple();
            assert_eq!(r, rank);
            assert_eq!((wp, to_scalar(&wl), to_scalar(&we), wr), (p, l, e, r));
            let (reduced, r) = wide.rref();
            assert_eq!((to_scalar(&reduced), r), scalar.rref());
            assert_eq!(wide.inv().as_ref().map(to_scalar), scalar.inv());
        }
    }
}

fn check_small_degree_matrices() {
    check_matrices::<BinaryModulus<2, 0x3>>();
    check_matrices::<BinaryModulus<3, 0x3>>();
    check_matrices::<Degree4>();
    check_matrices::<BinaryModulus<5, 0x5>>();
    check_matrices::<BinaryModulus<6, 0x3>>();
    check_matrices::<BinaryModulus<7, 0x3>>();
}

#[test]
fn scalar_dispatch_declines_the_small_degree_hooks() {
    fn check<C: Gf2mWideConfig<1>>() {
        let n = 32;
        let word = |index: usize| ((index * 7 + 3) as u64) & ((1 << C::M) - 1);
        let a = FieldMatrix::<Gf2mWide<1, C>>::from_row_major(
            n,
            n,
            (0..n * n).map(|i| Gf2mWide::from_u64(word(i))).collect(),
        );
        let forced_words: Vec<Gf2mWide<1, ScalarDispatch<C>>> =
            (0..n * n).map(|i| Gf2mWide::from_u64(word(i))).collect();
        let forced = FieldMatrix::from_row_major(n, n, forced_words.iter().copied().collect());
        let enabled = tuning::active().gemm().skinny_output().route != SkinnyOutputRoute::Baseline
            && gemm_axpy_route(n, n, n) == GemmAxpyRoute::WholeGemm;
        let mut out = a.clone();
        let used = Gf2mWide::try_simd_schur_update(
            &a.submat(.., ..),
            &a.submat(.., ..),
            &mut out.submat_mut(.., ..),
        );
        assert_eq!(used, enabled, "admitted Schur, degree {}", C::M);

        let mut forced_out = forced.clone();
        assert!(
            !Gf2mWide::try_simd_schur_update(
                &forced.submat(.., ..),
                &forced.submat(.., ..),
                &mut forced_out.submat_mut(.., ..),
            ),
            "forced Schur, degree {}",
            C::M
        );
        assert_eq!(forced_out, forced);

        let mut product = vec![Gf2mWide::zero(); n * n];
        assert!(
            !Gf2mWide::<1, ScalarDispatch<C>>::try_simd_gemm_row_major(
                &forced_words,
                &forced_words,
                n,
                n,
                n,
                &mut product,
            ),
            "forced GEMM, degree {}",
            C::M
        );
    }
    check::<BinaryModulus<2, 0x3>>();
    check::<BinaryModulus<3, 0x3>>();
    check::<Degree4>();
    check::<BinaryModulus<5, 0x5>>();
    check::<BinaryModulus<6, 0x3>>();
    check::<BinaryModulus<7, 0x3>>();
}

#[test]
fn scalar_dispatch_declines_the_word_gemm_kernels() {
    fn check<C: Gf2mWideConfig<1>>() {
        let n = 8;
        let words: Vec<Gf2mWide<1, ScalarDispatch<C>>> = (0..n * n)
            .map(|i| Gf2mWide::from_u64((i as u64 * 0x9e37) & ((1 << C::M) - 1)))
            .collect();
        assert!(
            !Gf2mWide::<1, ScalarDispatch<C>>::gemm_capability(n, n, n).classical,
            "capability, degree {}",
            C::M
        );
        let mut product = vec![Gf2mWide::zero(); n * n];
        assert!(
            !Gf2mWide::<1, ScalarDispatch<C>>::try_simd_gemm_row_major(
                &words,
                &words,
                n,
                n,
                n,
                &mut product,
            ),
            "row-major GEMM, degree {}",
            C::M
        );
    }
    check::<Degree16>();
    check::<Degree32>();
}

#[test]
fn matrix_products_and_elimination_match_scalar_across_worker_counts() {
    let check = || {
        check_small_degree_matrices();
        check_matrices::<Poly11b>();
        check_matrices::<Poly11d>();
        check_matrices::<Degree16>();
        check_matrices::<Degree32>();
    };
    #[cfg(feature = "parallel")]
    for workers in [1, 2] {
        rayon::ThreadPoolBuilder::new()
            .num_threads(workers)
            .build()
            .unwrap()
            .install(check);
    }
    #[cfg(not(feature = "parallel"))]
    check();
}

support::fresh_tuning_test!(small_degree_elimination_per_cell_fallback_matches_scalar, {
    let mut selectors = CoreSelectors::CONSERVATIVE;
    selectors.gemm = selectors.gemm.with_skinny_output(SkinnyOutputGemm {
        route: SkinnyOutputRoute::Baseline,
        ..SkinnyOutputGemm::default()
    });
    tuning::install(support::prepared_core(CoreTuning::from_selectors(
        selectors,
    )))
    .unwrap();
    check_small_degree_matrices();
});

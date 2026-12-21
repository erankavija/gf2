use super::Gf2mWide;
use crate::field::matrix::{FieldMatrix, UnitDiag};
use crate::field::resources::{
    take_table_observations, Ordinary, Prepare, Prohibit, Prohibited, ResourceMarker, TableKind,
};
use crate::field::sparse_matrix::SparseFieldMatrix;
use crate::field::FiniteField;
use crate::gf2m::wide_config::WordConfig;
use crate::gf2m::{Gf2mWideConfig, Poly11b, Poly11d, ScalarDispatch};
use crate::reference::Routes;

fn assert_no_tables() {
    assert_eq!(take_table_observations(), Default::default());
    assert_eq!(crate::gf2m::newton_john::ROW_TABLE_BUILDS.take(), 0);
}

#[test]
fn inverse_binds_each_modulus_once_per_thread() {
    type A = Gf2mWide<1, Poly11b>;
    type B = Gf2mWide<1, Poly11d>;
    std::thread::scope(|scope| {
        for _ in 0..2 {
            scope.spawn(|| {
                assert_eq!(A::zero().inverse(), None);
                assert_eq!(
                    take_table_observations()[TableKind::ByteRegistry].published,
                    0
                );
                assert!(A::from_u64(2).inverse().is_some());
                assert!(B::from_u64(2).inv().is_some());
                assert_eq!(
                    take_table_observations()[TableKind::ByteRegistry].published,
                    2
                );
                for i in 1..=255 {
                    let a = A::from_u64(i);
                    let b = B::from_u64(i);
                    assert_eq!(a * a.inv().unwrap(), A::one());
                    assert_eq!(b * b.inverse().unwrap(), B::one());
                }
                assert_eq!(
                    take_table_observations()[TableKind::ByteRegistry].published,
                    0
                );
            });
        }
    });
}

type DefaultWide<C> = Gf2mWide<1, C>;
type Plain<C> = Prohibited<DefaultWide<C>>;

#[test]
fn preparation_skips_inapplicable_and_forced_scalar_configurations() {
    fn general<C: Gf2mWideConfig<1>, R: ResourceMarker>() {
        let x = Gf2mWide::<1, C, R>::from_u64(3);
        x.prepare_resources();
        assert_eq!(x * x.inv().unwrap(), Gf2mWide::one());
        assert_no_tables();
    }
    general::<WordConfig<1, 1>, Ordinary>();
    general::<WordConfig<9, 0x11>, Ordinary>();
    general::<ScalarDispatch<Poly11d>, Ordinary>();
    general::<ScalarDispatch<Poly11d>, Prepare>();
    general::<ScalarDispatch<Poly11d>, Prohibit>();
}

#[test]
#[should_panic(expected = "division by zero in Gf2mWide")]
fn division_preserves_zero_panic() {
    let _ = DefaultWide::<Poly11b>::one() / DefaultWide::zero();
}

#[test]
fn opt_out_winograd_recurses_on_odd_rectangles_without_byte_tables() {
    use crate::field::test_random_matrix::random_gf2m_wide_1;
    use crate::field::winograd::{gemm_winograd_with_threshold, WINOGRAD_SPLITS};

    type F = Plain<Poly11d>;
    let (m, k, n) = (33, 35, 37);
    let random = |rows, cols, seed| {
        let values = random_gf2m_wide_1::<Poly11d>(rows, cols, seed);
        FieldMatrix::from_row_major(
            rows,
            cols,
            values
                .as_data_slice()
                .iter()
                .map(|e| F::from_words(*e.words()))
                .collect(),
        )
    };
    let mut a = random(m, k, 1);
    let mut b = random(k, n, 2);
    a.set(m - 1, k - 1, F::from_u64(0x80));
    b.set(k - 1, n - 1, F::from_u64(0xff));
    let mut expected = FieldMatrix::<F>::zeros(m, n);
    assert!(F::scalar_panelized_gemm_fallback_for_test(
        a.as_data_slice(),
        b.transpose().as_data_slice(),
        m,
        k,
        n,
        expected.as_data_mut_slice(),
    ));

    DefaultWide::<Poly11d>::one().prepare_resources();
    take_table_observations();
    WINOGRAD_SPLITS.take();
    assert_eq!(gemm_winograd_with_threshold(&a, &b, 16), expected);
    assert!(WINOGRAD_SPLITS.take() > 1);
    assert_no_tables();
}

mod support {
    use crate as gf2_core;
    include!("../../../tests/support/core_tuning.rs");
}

support::fresh_tuning_test!(forced_sparse_tables_respect_opt_out, {
    use crate::field::packed_powers::TABLE_REQUESTS;
    use crate::field::ConstField;
    use crate::gfpn::quotient::ConstGf125;
    use crate::reference::SparseProduct;
    use crate::tuning::{self, CoreSelectors, CoreTuning};

    let mut selectors = CoreSelectors::CONSERVATIVE;
    selectors.extension_field = selectors.extension_field.with_log_table_bytes(usize::MAX);
    let routes = Routes::AUTOMATIC.with_sparse_product(SparseProduct::Table);
    tuning::install(support::prepared_core(CoreTuning::from_selectors(
        selectors,
    )))
    .unwrap();

    // One product is below automatic table amortization, even for an eligible field.
    let control = SparseFieldMatrix::from_triplets(1, 1, [(0, 0, ConstGf125::one())]);
    TABLE_REQUESTS.take();
    assert_eq!(routes.on(&control).matmul(&control), control);
    assert!(TABLE_REQUESTS.take() > 0);

    DefaultWide::<Poly11b>::one().prepare_resources();
    take_table_observations();
    let x = Plain::<Poly11b>::from_u64(0x80);
    let a = SparseFieldMatrix::from_triplets(1, 1, [(0, 0, x)]);
    assert_eq!(routes.on(&a).matmul(&a).get(0, 0), x * x);
    assert_eq!(TABLE_REQUESTS.take(), 0);
    assert_no_tables();
});

#[test]
fn declined_byte_hooks_leave_output_untouched() {
    fn check<C: Gf2mWideConfig<1>>() {
        let n = 64;
        let a = FieldMatrix::<Plain<C>>::identity(n);
        let mut out = a.clone();
        let data = a.as_data_slice();
        take_table_observations();
        assert_eq!(Plain::<C>::simd_ple_panel_lane(None), None);
        assert!(!Plain::<C>::try_simd_axpy(
            Routes::AUTOMATIC,
            out.as_data_mut_slice(),
            &Plain::<C>::one(),
            data
        ));
        assert!(!Plain::<C>::try_simd_gemm_row_major(
            Routes::AUTOMATIC,
            data,
            &data[..n],
            n,
            n,
            1,
            &mut out.as_data_mut_slice()[..n],
            None
        ));
        assert!(!Plain::<C>::try_simd_schur_update(
            Routes::AUTOMATIC,
            &a.submat(.., ..),
            &a.submat(.., ..),
            &mut out.submat_mut(.., ..),
            None
        ));
        assert!(!Plain::<C>::try_triangular_leaf::<true>(
            &a.submat(.., ..),
            &mut out.submat_mut(.., ..),
            None,
            UnitDiag::Stored
        ));
        assert_eq!(out, a);
        let used = Plain::<C>::try_simd_gemm_classical(
            Routes::AUTOMATIC,
            data,
            data,
            n,
            n,
            n,
            out.as_data_mut_slice(),
            None,
        );
        assert_eq!(used, C::M == 8);
        assert_eq!(out, a);
        assert_no_tables();
    }
    crate::gf2m::with_gf256_classical_for_test(true, || {
        check::<WordConfig<4, 3>>();
        check::<Poly11d>();
    });
}

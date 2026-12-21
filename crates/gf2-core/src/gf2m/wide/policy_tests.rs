use super::Gf2mWide;
use crate::field::matrix::{gemm, FieldMatrix, UnitDiag};
use crate::field::sparse_matrix::SparseFieldMatrix;
use crate::field::{FieldIdentity, FieldPoly, FiniteField};
use crate::gf2m::{
    byte_table, Gf2mByte, Gf2mWideConfig, Poly11b, Poly11d, ScalarDispatch, WithoutTables,
};

#[test]
fn inverse_binds_each_modulus_once_per_thread() {
    type A = Gf2mWide<1, Poly11b>;
    type B = Gf2mWide<1, Poly11d>;
    std::thread::scope(|scope| {
        for _ in 0..2 {
            scope.spawn(|| {
                assert_eq!(A::zero().inverse(), None);
                assert_eq!(byte_table::REGISTRY_REQUESTS.replace(0), 0);
                assert!(A::from_u64(2).inverse().is_some());
                assert!(B::from_u64(2).inv().is_some());
                assert_eq!(byte_table::REGISTRY_REQUESTS.replace(0), 2);
                for i in 1..=255 {
                    let a = A::from_u64(i);
                    let b = B::from_u64(i);
                    assert_eq!(a * a.inv().unwrap(), A::one());
                    assert_eq!(b * b.inverse().unwrap(), B::one());
                }
                assert_eq!(byte_table::REGISTRY_REQUESTS.replace(0), 0);
            });
        }
    });
}

struct Config<const M: usize, const TAIL: u64>;
impl<const M: usize, const TAIL: u64> Gf2mWideConfig<1> for Config<M, TAIL> {
    const M: usize = M;
    const MODULUS: [u64; 1] = [TAIL];
}

type Plain<C> = Gf2mWide<1, WithoutTables<C>>;
type DefaultWide<C> = Gf2mWide<1, C>;

fn take_accesses() -> [usize; 4] {
    [
        byte_table::INVERSE_REQUESTS.replace(0),
        byte_table::REGISTRY_REQUESTS.replace(0),
        byte_table::RECORD_BUILDS.replace(0),
        byte_table::LOCAL_TABLE_BUILDS.replace(0),
    ]
}

#[test]
#[allow(clippy::op_ref)] // Exercise all four division impls.
fn all_divisors_match_general_inversion() {
    fn check<C: Gf2mWideConfig<1>>() {
        assert_eq!(size_of::<Plain<C>>(), size_of::<u64>());
        assert_eq!(
            Plain::<C>::zero().field_id(),
            DefaultWide::<C>::zero().field_id()
        );
        take_accesses();
        assert_eq!(DefaultWide::<C>::zero().inverse(), None);
        assert_eq!(Plain::<C>::zero().inv(), None);
        assert_eq!(take_accesses(), [0; 4]);
        for i in 1..1 << C::M {
            let b = DefaultWide::<C>::from_u64(i);
            let a = DefaultWide::<C>::from_u64(i + 1);
            let inverse = b.inverse().unwrap();
            assert_eq!(b.inv(), Some(inverse));
            let expected = a * inverse;
            assert_eq!(a / b, expected);
            assert_eq!(&a / b, expected);
            assert_eq!(a / &b, expected);
            assert_eq!(&a / &b, expected);
            assert_eq!(expected * b, a);
            assert_eq!(take_accesses()[0], 6);
            let general = Plain::<C>::from_u64(i);
            assert_eq!(inverse.words(), general.inverse().unwrap().words());
            let numerator = Plain::<C>::from_u64(i + 1);
            let quotient = numerator / general;
            assert_eq!(quotient.words(), expected.words());
            assert_eq!(&numerator / general, quotient);
            assert_eq!(numerator / &general, quotient);
            assert_eq!(&numerator / &general, quotient);
            assert_eq!(take_accesses(), [0; 4]);
        }
    }
    check::<Config<2, 3>>();
    check::<Config<3, 3>>();
    check::<Config<4, 3>>();
    check::<Config<5, 5>>();
    check::<Config<6, 3>>();
    check::<Config<7, 3>>();
    check::<Poly11b>();
    check::<Poly11d>();
}

#[test]
fn preparation_respects_configuration_and_destination() {
    fn general<C: Gf2mWideConfig<1>>() {
        take_accesses();
        DefaultWide::<C>::prepare_tables();
        let x = DefaultWide::<C>::from_u64(3);
        assert_eq!(x * x.inv().unwrap(), DefaultWide::<C>::one());
        assert_eq!(take_accesses(), [0; 4]);
    }
    general::<Config<1, 1>>();
    general::<Config<9, 0x11>>();
    general::<ScalarDispatch<Poly11d>>();
    general::<WithoutTables<ScalarDispatch<Poly11d>>>();
    general::<ScalarDispatch<WithoutTables<Poly11d>>>();
    let on_fresh_thread = || {
        std::thread::spawn(general::<WithoutTables<Poly11d>>)
            .join()
            .unwrap()
    };
    on_fresh_thread();
    DefaultWide::<Poly11d>::prepare_tables();
    assert_eq!(take_accesses()[..2], [1, 1]);
    on_fresh_thread();
    let x = DefaultWide::<Poly11d>::from_u64(3);
    assert_eq!(x * x.inv().unwrap(), DefaultWide::<Poly11d>::one());
    assert_eq!(take_accesses(), [1, 0, 0, 0]);
    general::<WithoutTables<Poly11d>>();
    let x = Plain::<Poly11d>::from_u64(3);
    let inverse = Gf2mByte::from(x).inverse().unwrap();
    assert_eq!(take_accesses(), [0, 1, 0, 0]);
    assert_eq!(Plain::<Poly11d>::from(inverse), x.inv().unwrap());
    assert_eq!(take_accesses(), [0; 4]);
}

#[test]
#[should_panic(expected = "division by zero in Gf2mWide")]
fn division_preserves_zero_panic() {
    let _ = DefaultWide::<Poly11b>::one() / DefaultWide::zero();
}

#[test]
fn generic_operations_respect_opt_out_before_and_after_preparation() {
    fn check<C: Gf2mWideConfig<1>>() {
        let v = Plain::<C>::from_u64;
        let x = FieldPoly::new(vec![v(2), v(3)]);
        let y = FieldPoly::new(vec![v(1), v(0), v(2)]);
        let n = 33;
        let mut a = FieldMatrix::identity(n);
        for i in 0..n {
            a.set(i, i, v(2));
            if i + 1 < n {
                a.set(i, i + 1, v(3));
            }
        }
        let mut singular = a.clone();
        singular.set(n - 1, n - 1, v(0));
        let exercise = || {
            take_accesses();
            Plain::<C>::prepare_tables();
            let (q, r) = (&x * &y).div_rem(&x);
            assert_eq!(q, y);
            assert!(r.is_zero());
            let mut basis = Plain::<C>::try_make_basis_reducer(2).unwrap();
            basis.push_col_with_pivot_row(&[v(3), v(1)], 0);
            let (residual, coeffs) = basis.reduce(&[v(3), v(2)], &[0]);
            assert_eq!(residual, [v(0), v(3)]);
            assert_eq!(coeffs, [v(1)]);
            let mut rhs = gemm(&a, &a);
            let sparse = SparseFieldMatrix::from_dense(&a);
            assert_eq!(sparse.matmat(&a), rhs);
            assert_eq!(sparse.rref().to_dense(), FieldMatrix::identity(n));
            crate::field::triangular::trsm_upper(a.submat(.., ..), rhs.submat_mut(.., ..));
            assert_eq!(rhs, a);
            let (transform, reduced) = singular.rref_with_transform();
            assert_eq!(gemm(&transform, &singular), reduced);
            assert_eq!(singular.rank(), n - 1);
            assert_eq!(take_accesses(), [0; 4]);
        };
        exercise();
        DefaultWide::<C>::prepare_tables();
        exercise();
        std::thread::scope(|scope| scope.spawn(exercise).join().unwrap());
    }
    check::<Config<4, 3>>();
    check::<Poly11b>();
}

#[test]
fn opt_out_winograd_recurses_on_odd_rectangles_without_byte_tables() {
    use crate::field::test_random_matrix::random_gf2m_wide_1;
    use crate::field::winograd::{gemm_winograd_with_threshold, WINOGRAD_SPLITS};

    type F = Plain<Poly11d>;
    let (m, k, n) = (33, 35, 37);
    let mut a = random_gf2m_wide_1::<WithoutTables<Poly11d>>(m, k, 1);
    let mut b = random_gf2m_wide_1::<WithoutTables<Poly11d>>(k, n, 2);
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

    DefaultWide::<Poly11d>::prepare_tables();
    take_accesses();
    WINOGRAD_SPLITS.take();
    assert_eq!(gemm_winograd_with_threshold(&a, &b, 16), expected);
    assert!(WINOGRAD_SPLITS.take() > 1);
    assert_eq!(take_accesses(), [0; 4]);
}

mod support {
    use crate as gf2_core;
    include!("../../../tests/support/core_tuning.rs");
}

support::fresh_tuning_test!(forced_sparse_tables_respect_opt_out, {
    use crate::field::packed_powers::TABLE_REQUESTS;
    use crate::field::ConstField;
    use crate::gfpn::quotient::ConstGf125;
    use crate::reference::{Routes, SparseProduct};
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

    DefaultWide::<Poly11b>::prepare_tables();
    take_accesses();
    let x = Plain::<Poly11b>::from_u64(0x80);
    let a = SparseFieldMatrix::from_triplets(1, 1, [(0, 0, x)]);
    assert_eq!(routes.on(&a).matmul(&a).get(0, 0), x * x);
    assert_eq!(TABLE_REQUESTS.take(), 0);
    assert_eq!(take_accesses(), [0; 4]);
});

#[test]
fn declined_byte_hooks_leave_output_untouched() {
    fn check<C: Gf2mWideConfig<1>>() {
        let n = 64;
        let a = FieldMatrix::<Plain<C>>::identity(n);
        let mut out = a.clone();
        let data = a.as_data_slice();
        take_accesses();
        assert_eq!(Plain::<C>::simd_ple_panel_lane(None), None);
        assert!(!Plain::<C>::try_simd_axpy(
            out.as_data_mut_slice(),
            &Plain::<C>::one(),
            data
        ));
        assert!(!Plain::<C>::try_simd_gemm_row_major(
            data,
            &data[..n],
            n,
            n,
            1,
            &mut out.as_data_mut_slice()[..n],
            None
        ));
        assert!(!Plain::<C>::try_simd_schur_update(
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
        let used =
            Plain::<C>::try_simd_gemm_classical(data, data, n, n, n, out.as_data_mut_slice(), None);
        assert_eq!(used, C::M == 8);
        assert_eq!(out, a);
        assert_eq!(take_accesses(), [0; 4]);
    }
    crate::gf2m::with_gf256_classical_for_test(true, || {
        check::<Config<4, 3>>();
        check::<Poly11d>();
    });
}

#[test]
fn both_table_policies_obey_field_laws() {
    use crate::field::axiom_tests::{gf2m_wide_strategy, test_const_field_axioms};
    test_const_field_axioms(gf2m_wide_strategy::<1, Poly11b>(), 2);
    test_const_field_axioms(gf2m_wide_strategy::<1, WithoutTables<Poly11b>>(), 2);
}

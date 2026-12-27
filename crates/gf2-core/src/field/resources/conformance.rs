//! Shared resource-policy contract over compile-time and runtime carriers.
//!
//! A table is built under a lock that the first requests for it may wait on.
//! The cases observe that lock at construction and none in steady state, where
//! a lookup reads a published pointer with an atomic load and writes no shared
//! state. A sparse matrix can outlive a runtime handle, so it clones the
//! handle's reference to packed powers once, with the logarithms it builds.
//! [`TableCounts::clones`] counts that. Cells that hold no table are not
//! counted, because each is set once and no resource policy governs it: a
//! field's identity, the installed tuning, and `one_handle` of a sparse
//! matrix. The first product of a runtime matrix fills `one_handle` with a
//! scan of the stored entries, under every policy, and concurrent first
//! products wait for that scan.

mod byte;
mod extension;
mod extension_matrix;
mod forced_routes;
mod operations;
mod prime;
mod runtime;

use super::byte::byte_table_bound;
use super::observation::{take_table_observations, TableCounts, TableKind, TableObservations};
use super::{
    Ordinary, Prepare, Prepared, Prohibit, Prohibited, Rebound, ResourceMarker, ResourcePolicy,
};
use crate::field::axiom_tests::{gf2m_wide_strategy, test_const_field_axioms};
use crate::field::matrix::FieldMatrix;
use crate::field::panel_gemm::release_thread_scratch;
use crate::field::triangular::trsm_upper;
use crate::field::{convert_element, FieldIdentity, FieldPoly, FiniteField};
use crate::gf2m::wide_config::WordConfig;
use crate::gf2m::{
    elimination::retained_byte_decode_bytes, gf256_gemm_strip, take_last_gf256_gemm_route,
    with_gf256_classical_for_test, Gf256GemmRoute, Gf2mByte, Gf2mField_, Gf2mWide, Gf2mWideConfig,
    Poly11b, Poly11d, ScalarDispatch,
};
use crate::reference::Routes;
use crate::{carrier_families, core_tuning as support};
use operations::{Check, Family, Operations};
use proptest::strategy::Strategy;
use rayon::ThreadPoolBuilder;
use TableKind::{ByteBinding, ByteDecode, ByteRegistry, QuarticSplit};

type Wide<C, R = Ordinary> = Gf2mWide<1, C, R>;

fn case<C: Gf2mWideConfig<1>, R: ResourceMarker>(check: &impl Check) {
    check.run(
        R::POLICY,
        [2, 3].map(Wide::<C, R>::from_u64),
        |x| x.words()[0],
        Some(ByteBinding),
    );
}

impl<C: Gf2mWideConfig<1>> Family for Wide<C> {
    fn visit(&self, check: &impl Check) {
        case::<C, Prohibit>(check);
        case::<C, Ordinary>(check);
        case::<C, Prepare>(check);
    }
}

#[test]
fn preparation_respects_configuration_and_destination() {
    type F = Wide<Poly11d>;
    let a: Prepared<F> = <F as Rebound<Prepare>>::rebound(F::from_u64(2));
    assert_eq!(a.resource_policy(), ResourcePolicy::Prepare);
    assert_eq!(take_table_observations(), Default::default());
    a.prepare_resources();
    assert_eq!(take_table_observations()[ByteRegistry].published, 1);
    let b: Prohibited<Prepared<F>> = <Prepared<F> as Rebound<Prohibit>>::rebound(a);
    assert_eq!(b.resource_policy(), ResourcePolicy::Prohibit);
    b.prepare_resources();
    assert_eq!(b * b.inv().unwrap(), Prohibited::<F>::one());
    assert_eq!(take_table_observations(), Default::default());

    let byte: Prohibited<Gf2mByte<Poly11d>> = b.into();
    assert_eq!(byte.resource_policy(), ResourcePolicy::Prohibit);
    assert_eq!(Wide::from(byte), b);
    assert_eq!(byte * byte.inv().unwrap(), Gf2mByte::one());
    assert_eq!(take_table_observations(), Default::default());
    let ordinary: F = convert_element(&a, &F::zero()).unwrap();
    let plain = Gf2mByte::from(ordinary);
    let prepared = Gf2mByte::from(a);
    assert_eq!(
        <Gf2mByte<Poly11d> as Rebound<Prepare>>::rebound(plain),
        prepared
    );
    assert_eq!(convert_element(&byte, &prepared).unwrap(), prepared);
    assert_eq!(convert_element(&prepared, &byte).unwrap(), byte);
    let inverse = plain.inv().unwrap();
    let counts = take_table_observations();
    assert_eq!(counts[ByteRegistry], TableCounts::default());
    assert_eq!(counts[ByteBinding].local, 1);
    assert_eq!(F::from(inverse), ordinary.inv().unwrap());
    assert_eq!(convert_element(&ordinary, &a).unwrap(), a);
    divisors::<Poly11d, Ordinary>();
    divisors::<Poly11d, Prepare>();
    divisors::<Poly11d, Prohibit>();
}

#[allow(clippy::op_ref)] // Exercise all four division impls.
fn divisors<C: Gf2mWideConfig<1>, R: ResourceMarker>() {
    type Portable<C> = Wide<ScalarDispatch<C>>;
    let v = Wide::<C, R>::from_u64;
    let zero = v(0);
    assert_eq!(size_of_val(&zero), size_of::<u64>());
    assert_eq!(zero.field_id(), Wide::<C>::zero().field_id());
    assert_eq!(
        Wide::<C, R>::zero_hint().unwrap().resource_policy(),
        R::POLICY
    );
    take_table_observations();
    assert_eq!(zero.inv(), None);
    assert_eq!(take_table_observations(), TableObservations::default());
    for i in 1..1 << C::M {
        let b = v(i);
        let a = v(i + 1);
        assert_eq!(a.rebind_like(&b), a);
        let inverse = b.inv().unwrap();
        // A repeated inversion reads the bound table; the counts below include it.
        assert_eq!(b.inv(), Some(inverse));
        let quotient = a * inverse;
        assert_eq!(a / b, quotient);
        assert_eq!(&a / b, quotient);
        assert_eq!(a / &b, quotient);
        assert_eq!(&a / &b, quotient);
        assert_eq!(quotient * b, a);
        let reference = Portable::<C>::from_u64(i).inv().unwrap();
        assert_eq!(inverse.words(), reference.words());
        assert_eq!(
            quotient.words(),
            (Portable::<C>::from_u64(i + 1) * reference).words()
        );
        let ordinary = Wide::<C>::from_u64(i);
        assert_eq!(convert_element(&b, &ordinary).unwrap(), ordinary);
        assert_eq!(convert_element(&ordinary, &zero).unwrap(), b);
        let counts = take_table_observations();
        if R::POLICY == ResourcePolicy::Prohibit {
            assert_eq!(counts, TableObservations::default());
        } else {
            assert_eq!(counts[ByteBinding].local, 6);
        }
    }
}

fn laws<C: Gf2mWideConfig<1>, R: ResourceMarker>() {
    take_table_observations();
    let strategy = gf2m_wide_strategy::<1, C>().prop_map(<Wide<C> as Rebound<R>>::rebound);
    test_const_field_axioms(strategy.clone().boxed(), 2);
    test_const_field_axioms(strategy.prop_map(Gf2mByte::from).boxed(), 2);
    if R::POLICY == ResourcePolicy::Prohibit {
        assert_eq!(take_table_observations(), TableObservations::default());
    }
}

fn triangular<F: FiniteField>(x: F) {
    // Eight rows fit the triangular leaf, 64 columns reach whole-GEMM volume.
    let a = carrier_families::diagonal(8, &x.zero_like(), |_| x.clone());
    let mut rhs = FieldMatrix::new(8, 64, x.clone());
    trsm_upper(a.submat(.., ..), rhs.submat_mut(.., ..));
    assert_eq!(rhs, FieldMatrix::new(8, 64, x.one_like()));
}

fn assert_registry_access(used: bool) {
    let counts = take_table_observations();
    if used {
        assert_eq!(
            counts[ByteRegistry],
            TableCounts {
                published: 1,
                ..Default::default()
            }
        );
    } else {
        assert_eq!(counts, TableObservations::default());
    }
}

fn degree_eight_products<F: FiniteField>(v: fn(u64) -> F, allowed: bool, byte: bool) {
    // At twice the strip width the padded right and output exactly fit
    // the left operand's byte budget. The scalar strip has no shorter row.
    let strip = gf256_gemm_strip();
    let m = 2 * strip;
    let a = carrier_families::diagonal(m, &v(0), |_| v(2)).into_row_major();
    let mut out = vec![v(1); m];
    take_last_gf256_gemm_route();
    let used = F::try_simd_gemm_row_major(
        Routes::AUTOMATIC,
        a.as_slice(),
        &vec![v(3); m],
        m,
        m,
        1,
        &mut out,
        None,
    );
    assert_eq!(used, allowed && (byte || strip > 1));
    assert_eq!(
        take_last_gf256_gemm_route(),
        used.then_some(if byte {
            Gf256GemmRoute::Scalar
        } else {
            Gf256GemmRoute::PaddedVector
        })
    );
    assert_eq!(out, vec![if used { v(2) * v(3) } else { v(1) }; m]);
    assert_registry_access(used);

    let a = carrier_families::diagonal(64, &v(0), |_| v(2));
    let b = FieldMatrix::new(64, 64, v(3));
    let mut out = FieldMatrix::new(64, 64, v(1));
    let used = F::try_simd_schur_update(
        Routes::AUTOMATIC,
        &a.submat(.., ..),
        &b.submat(.., ..),
        &mut out.submat_mut(.., ..),
        None,
    );
    assert_eq!(used, allowed);
    assert_eq!(
        out,
        FieldMatrix::new(64, 64, if used { v(1) + v(2) * v(3) } else { v(1) })
    );
    assert_registry_access(used);
}

fn matrix_tables<F: FiniteField>(v: fn(u64) -> F, byte: bool) {
    let degree = v(0).extension_degree();
    let allowed = v(0).resource_policy() != ResourcePolicy::Prohibit;
    take_table_observations();
    with_gf256_classical_for_test(true, || {
        let mut out = [v(0)];
        let used = F::try_simd_gemm_classical(
            Routes::AUTOMATIC,
            &[v(2)],
            &[v(3)],
            1,
            1,
            1,
            &mut out,
            None,
        );
        assert_eq!(used, allowed || (!byte && degree == 8));
        assert_eq!(out[0], if used { v(2) * v(3) } else { v(0) });
        assert_registry_access(allowed);
        let mut y = [v(1)];
        let axpy = F::try_simd_axpy(Routes::AUTOMATIC, &mut y, &v(2), &[v(3)]);
        assert_eq!(axpy, (byte || degree == 8) && allowed);
        assert_eq!(y[0], if axpy { v(1) + v(2) * v(3) } else { v(1) });
        assert_registry_access(axpy);
        if degree == 8 {
            degree_eight_products(v, allowed, byte);
        }
        if !matches!(degree, 4 | 8) {
            return;
        }
        let mut panel = [v(2), v(1)];
        let rank =
            F::try_simd_ple_panel_base(&mut panel, 1, 2, 0, 1, &mut [0, 1], &mut Vec::new(), None);
        let counts = take_table_observations();
        if allowed {
            assert_eq!(rank, Some(1));
            assert_eq!(panel[1].clone() * v(2), v(1));
            assert_eq!(counts[QuarticSplit].build, usize::from(degree == 4));
            assert_eq!(counts[ByteRegistry].published, usize::from(degree == 8));
        } else {
            assert_eq!(rank, None);
            assert_eq!(panel, [v(2), v(1)]);
            assert_eq!(counts, TableObservations::default());
        }
        let bytes = 256 * size_of::<F>();
        for cold in [true, false] {
            triangular(v(2));
            let counts = take_table_observations();
            let retained = retained_byte_decode_bytes::<F>();
            if allowed {
                assert_eq!(counts[QuarticSplit].build, usize::from(degree == 4));
                assert_eq!(counts[ByteRegistry].published, usize::from(degree == 8));
                assert_eq!(counts[ByteDecode].local, 1);
                assert_eq!(counts[ByteDecode].build, usize::from(cold));
                assert_eq!(retained, bytes);
            } else {
                assert_eq!(counts, TableObservations::default());
                assert_eq!(retained, 0);
            }
        }
    });
}

fn basis_and_polynomial<C: Gf2mWideConfig<1>, R: ResourceMarker>() {
    let v = Wide::<C, R>::from_u64;
    let mut basis = Wide::<C, R>::try_make_basis_reducer(Routes::AUTOMATIC, 2).unwrap();
    basis.push_col_with_pivot_row(&[v(3), v(1)], 0);
    let (residual, coeffs) = basis.reduce(&[v(3), v(2)], &[0]);
    assert_eq!(residual, [v(0), v(3)]);
    assert_eq!(coeffs, [v(1)]);
    let x = FieldPoly::new(vec![v(2), v(3)]);
    let y = FieldPoly::new(vec![v(1), v(0), v(2)]);
    let (q, r) = (&x * &y).div_rem(&x);
    assert_eq!(q, y);
    assert!(r.is_zero());
    let counts = take_table_observations();
    if R::POLICY == ResourcePolicy::Prohibit {
        assert_eq!(counts, TableObservations::default());
    } else {
        assert!(counts[ByteBinding].local > 0);
    }
}

fn worker<C: Gf2mWideConfig<1>, R: ResourceMarker>(fresh: bool) {
    let enabled = R::POLICY != ResourcePolicy::Prohibit;
    let x = Wide::<C, R>::from_u64(2);
    take_table_observations();
    assert_eq!(x * x.inv().unwrap(), x.one_like());
    let first = take_table_observations();
    assert_eq!(
        first[ByteRegistry],
        TableCounts {
            published: usize::from(enabled && fresh),
            ..Default::default()
        }
    );
    if enabled {
        assert_eq!(first[ByteBinding].local, 1);
        assert!(byte_table_bound::<C>());
    } else {
        assert_eq!(first, TableObservations::default());
    }
    for _ in 0..3 {
        x.prepare_resources();
        assert!(x.inv().is_some());
    }
    let warm = take_table_observations();
    if enabled {
        assert_eq!(warm[ByteRegistry], TableCounts::default());
        assert_eq!(warm[ByteBinding].local, 6);
    } else {
        assert_eq!(warm, TableObservations::default());
    }
    basis_and_polynomial::<C, R>();
    matrix_tables(Wide::<C, R>::from_u64, false);
    byte::worker::<C, R>();
}

fn shared<C: Gf2mWideConfig<1>>() {
    let pool = ThreadPoolBuilder::new().num_threads(2).build().unwrap();
    let field = Gf2mField_::<u128>::new(C::M, (1 << C::M) | u128::from(C::MODULUS[0]))
        .with_scalar_dispatch(true);
    let expected = pool.install(|| {
        operations::exercise([field.element(2), field.element(3)], |v| v.value() as u64)
    });
    let operations = Operations {
        pool: &pool,
        orders: &operations::DEFAULT_ORDERS,
        expected: &expected,
    };
    let prohibited = || {
        case::<C, Prohibit>(&operations);
        byte::case::<C, Prohibit>(&operations);
        pool.broadcast(|_| {
            worker::<C, Prohibit>(true);
            assert!(!byte_table_bound::<C>());
        });
    };
    prohibited();
    let _owner = std::thread::spawn(|| {
        let a = Wide::<C, Prepare>::one();
        assert_eq!(take_table_observations(), TableObservations::default());
        a.prepare_resources();
        let counts = take_table_observations();
        assert_eq!(
            counts[ByteRegistry],
            TableCounts {
                published: 1,
                slow: 1,
                build: 1,
                lock: 1,
                ..Default::default()
            }
        );
        assert_eq!(counts[ByteBinding].local, 1);
        a
    })
    .join()
    .unwrap();
    prohibited();

    pool.broadcast(|_| {
        worker::<C, Ordinary>(true);
        worker::<C, Prepare>(false);
        worker::<C, Prohibit>(false);
        assert!(byte_table_bound::<C>());
        release_thread_scratch();
        assert_eq!(retained_byte_decode_bytes::<Wide<C>>(), 0);
        assert_eq!(retained_byte_decode_bytes::<Wide<C, Prepare>>(), 0);
        assert_eq!(retained_byte_decode_bytes::<Gf2mByte<C>>(), 0);
        assert_eq!(retained_byte_decode_bytes::<Gf2mByte<C, Prepare>>(), 0);
        matrix_tables(Wide::<C>::from_u64, false);
        byte::worker::<C, Ordinary>();
    });

    divisors::<C, Ordinary>();
    divisors::<C, Prepare>();
    divisors::<C, Prohibit>();
    laws::<C, Ordinary>();
    laws::<C, Prepare>();
    laws::<C, Prohibit>();

    let family = Wide::<C>::one();
    family.visit(&operations);
    Gf2mByte::<C>::one().visit(&operations);
    drop(pool);
    let serial = ThreadPoolBuilder::new().num_threads(1).build().unwrap();
    let operations = Operations {
        pool: &serial,
        orders: &operations::DEFAULT_ORDERS,
        expected: &expected,
    };
    family.visit(&operations);
    Gf2mByte::<C>::one().visit(&operations);
}

// Every case asserts the first publication in a process-wide registry.
support::fresh_tuning_test!(
    wide_degree_two,
    { shared::<WordConfig<2, 3>>() },
    wide_degree_three,
    { shared::<WordConfig<3, 3>>() },
    wide_degree_four,
    { shared::<WordConfig<4, 3>>() },
    wide_degree_five,
    { shared::<WordConfig<5, 5>>() },
    wide_degree_six,
    { shared::<WordConfig<6, 3>>() },
    wide_degree_seven,
    { shared::<WordConfig<7, 3>>() },
    wide_degree_eight,
    { shared::<Poly11b>() }
);

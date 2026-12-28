//! Handle-owned logarithms, runtime byte operations and heterogeneous inputs.

use super::carrier_families::{mix, ORDERS};
use super::*;
use crate::field::axiom_tests::test_field_axioms;
use crate::gf2m::{mul_raw::gf2m_mul_raw, Gf256GemmBlocking, Gf2mElement_, Gf2mField, UintExt};
use crate::primitive_polys::PrimitivePolynomialDatabase;
use ResourcePolicy::{Ordinary, Prepare, Prohibit};
use TableKind::BinaryLogs;

fn encode<V: UintExt>(x: &Gf2mElement_<V>) -> u64 {
    x.value().as_u64_truncated()
}

impl<V: UintExt> Family for Gf2mField_<V> {
    fn visit(&self, check: &impl Check) {
        for policy in [Prohibit, Ordinary, Prepare] {
            let field = self.clone().with_resources(policy);
            let inputs = [2, 3].map(|v| field.element(V::from_u64(v)));
            let witness = if policy == Prepare && field.extension_degree() <= 16 {
                Some(BinaryLogs)
            } else {
                (V::IS_U64 && field.extension_degree() == 8 && !field.scalar_dispatch())
                    .then_some(ByteRegistry)
            };
            check.run(policy, inputs, encode, witness);
        }
    }
}

fn runtime<V: UintExt>() {
    for degree in [2, 8, 16, 17] {
        if degree > Gf2mField_::<V>::MAX_DEGREE {
            continue;
        }
        let modulus = if degree == 17 {
            0x2_0009
        } else {
            PrimitivePolynomialDatabase::standard(degree).unwrap()
        };
        let portable = Gf2mField::new(degree, modulus).with_scalar_dispatch(true);
        let pool = ThreadPoolBuilder::new().num_threads(2).build().unwrap();
        let reference = pool
            .install(|| operations::exercise([portable.element(2), portable.element(3)], encode));
        let field = Gf2mField_::<V>::new(degree, V::from_u64(modulus));
        let prepared = std::thread::spawn({
            let field = field.clone();
            move || {
                let owner = field.with_resources(Prepare);
                assert_eq!(
                    take_table_observations()[BinaryLogs],
                    TableCounts {
                        build: usize::from(degree <= 16),
                        ..Default::default()
                    }
                );
                owner.one().prepare_resources();
                owner
            }
        })
        .join()
        .unwrap();

        for policy in [Prohibit, Ordinary, Prepare] {
            take_table_observations();
            let current = prepared.clone().with_resources(policy);
            let logs = policy == Prepare && degree <= 16;
            assert_eq!(current.resource_policy(), policy);
            assert_eq!(current, field);
            assert_eq!(
                current.log_table().map(<[_]>::len),
                logs.then_some(1 << degree)
            );
            assert_eq!(
                current.exp_table().map(<[_]>::len),
                logs.then_some((1 << degree) - 1)
            );
            assert_eq!(current.primitive_element().is_some(), logs);
            if !logs {
                assert_eq!(take_table_observations(), Default::default());
            }
            pool.broadcast(|_| {
                let x = current.element(V::from_u64(2));
                take_table_observations();
                x.prepare_resources();
                assert_registry_access(policy != Prohibit && degree == 8 && V::IS_U64);
                for _ in 0..2 {
                    assert_eq!(&x * &x.inv().unwrap(), current.one());
                    let counts = take_table_observations();
                    assert_eq!(
                        counts[BinaryLogs],
                        TableCounts {
                            local: 2 * usize::from(logs),
                            ..Default::default()
                        }
                    );
                    if !logs {
                        assert_eq!(counts, TableObservations::default());
                    }
                }
            });
            for n in ORDERS {
                for i in 0..n {
                    let source = portable.element(mix(i as u64) & ((1 << degree) - 1));
                    let value = convert_element(&source, &current.zero()).unwrap();
                    assert_eq!(value.resource_policy(), policy);
                    assert_eq!(convert_element(&value, &source).unwrap(), source);
                }
            }
            let strategy = (0..1u64 << degree)
                .prop_map(move |v| current.element(V::from_u64(v)))
                .boxed();
            test_field_axioms(strategy, 2);
            if policy == Prohibit {
                assert_eq!(take_table_observations(), Default::default());
            }
        }
        let parallel = Operations {
            pool: &pool,
            orders: &operations::DEFAULT_ORDERS,
            expected: &reference,
        };
        prepared.visit(&parallel);
        pool.broadcast(|_| release_thread_scratch());
        prepared.clone().with_scalar_dispatch(true).visit(&parallel);
        drop(pool);
        let serial = ThreadPoolBuilder::new().num_threads(1).build().unwrap();
        let single = Operations {
            pool: &serial,
            orders: &operations::DEFAULT_ORDERS,
            expected: &reference,
        };
        prepared.visit(&single);
        prepared.with_scalar_dispatch(true).visit(&single);
    }
}

#[test]
fn runtime_u8() {
    runtime::<u8>();
}

#[test]
fn runtime_u16() {
    runtime::<u16>();
}

#[test]
fn runtime_u32() {
    runtime::<u32>();
}

#[test]
fn runtime_u64() {
    runtime::<u64>();
}

#[test]
fn runtime_u128() {
    runtime::<u128>();
}

fn regions(field: &Gf2mField, allowed: bool) {
    let product = |a: u8, b: u8| gf2m_mul_raw(a.into(), b.into(), 8, field.modulus_repr()) as u8;
    let blocking = Gf256GemmBlocking::structural();
    take_table_observations();
    let axpy = field.resolve_gf256_axpy();
    assert_registry_access(allowed);
    for n in ORDERS {
        let bytes = |length| (0..length).map(|i| mix(i as u64) as u8).collect::<Vec<_>>();
        let x = bytes(n);
        let mut y = vec![0x5a; n];
        let c = 0xbd;
        let scaled = x.iter().map(|&v| product(c, v)).collect::<Vec<_>>();
        field.gf256_axpy(c, &x, &mut y);
        assert_registry_access(allowed);
        assert!(y.iter().zip(&scaled).all(|(&v, &s)| v == 0x5a ^ s));
        axpy(c, &x, &mut y);
        assert_eq!(y, vec![0x5a; n]);
        assert_registry_access(false);
        let mut y = x;
        field.gf256_scale(c, &mut y);
        assert_registry_access(allowed);
        assert_eq!(y, scaled);

        let (m, k) = (2, 3);
        let a = bytes(m * k);
        let b = bytes(k * n);
        let b_t = (0..n * k).map(|i| b[i % k * n + i / k]).collect::<Vec<_>>();
        let expected = (0..m * n)
            .map(|i| {
                (0..k).fold(0, |sum, t| {
                    sum ^ product(a[i / n * k + t], b[t * n + i % n])
                })
            })
            .collect::<Vec<_>>();
        for transposed in [false, true] {
            for custom in [false, true] {
                let mut out = vec![0xaa; m * n];
                match (transposed, custom) {
                    (false, false) => field.gf256_gemm(m, k, n, &a, &b, &mut out),
                    (false, true) => field.gf256_gemm_with(m, k, n, &a, &b, &mut out, blocking),
                    (true, false) => field.gf256_gemm_transposed(m, k, n, &a, &b_t, &mut out),
                    (true, true) => {
                        field.gf256_gemm_transposed_with(m, k, n, &a, &b_t, &mut out, blocking)
                    }
                }
                assert_eq!(out, expected);
                assert_registry_access(allowed);
            }
        }
    }
}

support::fresh_tuning_test!(standalone_regions, {
    let pool = ThreadPoolBuilder::new().num_threads(2).build().unwrap();
    let prohibited = Gf2mField::gf256().with_resources(Prohibit);
    pool.broadcast(|_| regions(&prohibited, false));
    let prepared = std::thread::spawn(|| {
        let field = Gf2mField::gf256().with_resources(Prepare);
        assert_eq!(take_table_observations()[BinaryLogs].build, 1);
        field.one().prepare_resources();
        assert_eq!(
            take_table_observations()[ByteRegistry],
            TableCounts {
                published: 1,
                slow: 1,
                build: 1,
                lock: 1,
                ..Default::default()
            }
        );
        field
    })
    .join()
    .unwrap();
    pool.broadcast(|_| {
        for policy in [Ordinary, Prepare, Prohibit] {
            let current = prepared.clone().with_resources(policy);
            regions(&current, policy != Prohibit);
            let scalar = current.with_scalar_dispatch(true);
            assert_eq!(scalar.resource_policy(), policy);
            regions(&scalar, false);
            let scalar = prepared
                .clone()
                .with_scalar_dispatch(true)
                .with_resources(policy);
            take_table_observations();
            scalar.one().prepare_resources();
            assert_registry_access(false);
            regions(&scalar, false);
            regions(&scalar.with_scalar_dispatch(false), policy != Prohibit);
        }
    });
});

#[test]
fn mixed_operations_resolve_before_prefixes_and_pivots() {
    // Outside a pool, matrix products open the default one.
    let serial = ThreadPoolBuilder::new().num_threads(1).build().unwrap();
    serial.install(mixed_operations);
}

fn mixed_operations() {
    use crate::field::matrix::{
        gemm, gemm_axpy_into_view_diag_with_panel_threshold,
        gemm_axpy_into_view_with_panel_threshold, gemm_into_view_with_panel_threshold, UnitDiag,
    };
    use crate::field::panel_gemm::PanelThreshold;
    use crate::field::{
        batch_inverse, batch_inverse_in_place, batch_inverse_skip_zeros,
        batch_inverse_with_scratch, FieldVec,
    };
    use crate::gf2m::Gf2mElement;
    let prepared = Gf2mField::gf256().with_resources(Prepare);
    prepared.one().prepare_resources();
    let x = prepared.element(3);
    for policy in [Ordinary, Prohibit] {
        let other = prepared.clone().with_resources(policy);
        let y = other.element(5);
        let check = |values: &[Gf2mElement]| {
            assert!(values.iter().all(|v| v.resource_policy() == policy));
        };
        let mut batch = [x.clone(), x.clone(), y.clone(), x.clone()];
        take_table_observations();
        let inverses = batch_inverse(&batch).unwrap();
        check(&inverses);
        let mut scratch = batch.clone();
        let mut out = batch.clone();
        batch_inverse_with_scratch(&batch, &mut out, &mut scratch).unwrap();
        assert_eq!(out.as_slice(), inverses);
        check(&out);
        batch_inverse_in_place(&mut batch).unwrap();
        assert_eq!(batch.as_slice(), inverses);
        check(&batch);
        check(&batch_inverse_skip_zeros(&[
            x.clone(),
            x.clone(),
            other.zero(),
        ]));
        let mut acc = y.clone();
        acc.mul_add_assign(&x, &x, &mut prepared.zero());
        check(&[acc]);
        assert_eq!(take_table_observations(), Default::default());
        let a = carrier_families::diagonal(3, &prepared.zero(), |_| x.clone());
        let mut b = a.clone();
        b.set(2, 2, y.clone());
        let mut vector = FieldVec::from(vec![x.clone(), x.clone(), y.clone()]);
        let plain = FieldVec::from(vec![x.clone(); 3]);
        check(&[plain.dot(&vector), plain.simd_dot(&vector)]);
        check(vector.scale(&x).as_slice());
        check(vector.mul_vec(&plain).as_slice());
        check(vector.add_vec(&plain).as_slice());
        check(vector.sub_vec(&plain).as_slice());
        vector.axpy(&x, &plain);
        check(vector.as_slice());
        check(b.matvec(&plain).as_slice());
        check(b.matvec_transpose(&plain).as_slice());
        let mut rows = b.clone();
        rows.axpy_row(0, 2, x.clone());
        rows.scale_row(2, x.clone());
        check(rows.row(0));
        check(rows.row(2));
        if policy == Prohibit {
            assert_eq!(take_table_observations(), Default::default());
        }
        let expected = carrier_families::diagonal(3, &other.zero(), |i| {
            other.element(3) * if i == 2 { y.clone() } else { other.element(3) }
        });
        take_table_observations();
        for (lhs, rhs) in [(&a, &b), (&b, &a)] {
            let product = gemm(lhs, rhs);
            assert_eq!(product, expected);
            check(product.as_data_slice());
            let mut view = a.clone();
            gemm_into_view_with_panel_threshold(
                lhs,
                rhs,
                view.submat_mut(.., ..),
                PanelThreshold::Generic,
            );
            assert_eq!(view, expected);
            check(view.as_data_slice());
            gemm_axpy_into_view_with_panel_threshold(
                prepared.one(),
                &lhs.submat(.., ..),
                &rhs.submat(.., ..),
                prepared.zero(),
                view.submat_mut(.., ..),
                PanelThreshold::Generic,
            );
            assert_eq!(view, expected);
            check(view.as_data_slice());
            gemm_axpy_into_view_diag_with_panel_threshold(
                UnitDiag::Stored,
                prepared.one(),
                lhs,
                UnitDiag::Stored,
                rhs,
                prepared.zero(),
                view.submat_mut(.., ..),
                PanelThreshold::Generic,
            );
            assert_eq!(view, expected);
            check(view.as_data_slice());
        }
        let mut updated = b.clone();
        gemm_axpy_into_view_with_panel_threshold(
            prepared.one(),
            &a.submat(.., ..),
            &a.submat(.., ..),
            prepared.one(),
            updated.submat_mut(.., ..),
            PanelThreshold::Generic,
        );
        check(updated.as_data_slice());
        // Only a scalar factor carries the winning handle.
        for (alpha, beta) in [(y.clone(), x.clone()), (x.clone(), y.clone())] {
            let mut scaled = a.clone();
            gemm_axpy_into_view_with_panel_threshold(
                alpha.clone(),
                &a.submat(.., ..),
                &a.submat(.., ..),
                beta.clone(),
                scaled.submat_mut(.., ..),
                PanelThreshold::Generic,
            );
            assert_eq!(take_table_observations()[BinaryLogs], Default::default());
            check(scaled.as_data_slice());
            let [alpha, beta, v] = [&alpha, &beta, &x].map(|v| other.element(v.value()));
            let cell = alpha * &v * &v + beta * &v;
            let expected = carrier_families::diagonal(3, &other.zero(), |_| cell.clone());
            assert_eq!(scaled, expected);
            take_table_observations();
        }
        let empty_lhs = FieldMatrix::new(3, 0, x.clone());
        let empty_rhs = FieldMatrix::new(0, 3, x.clone());
        let mut scaled = b.clone();
        gemm_axpy_into_view_with_panel_threshold(
            prepared.one(),
            &empty_lhs.submat(.., ..),
            &empty_rhs.submat(.., ..),
            x.clone(),
            scaled.submat_mut(.., ..),
            PanelThreshold::Generic,
        );
        check(scaled.as_data_slice());
        assert_eq!(scaled, expected);
        let (transform, reduced) = b.rref_with_transform();
        check(transform.as_data_slice());
        check(reduced.as_data_slice());
        check(b.echelon_form().0.as_data_slice());
        check(b.rref().0.as_data_slice());
        let one_row = FieldMatrix::from_row_major(1, 2, FieldVec::from(vec![x.clone(), y.clone()]));
        let (transform, reduced) = one_row.rref_with_transform();
        check(transform.as_data_slice());
        check(reduced.as_data_slice());
        for v in one_row.nullspace() {
            check(v.as_slice());
        }
        let counts = take_table_observations();
        assert_eq!(counts[BinaryLogs], Default::default());
        if policy == Prohibit {
            assert_eq!(counts, Default::default());
        }

        // An implicit entry never participates, even if it carries Prohibit.
        let mut out = a.clone();
        gemm_axpy_into_view_diag_with_panel_threshold(
            UnitDiag::Implicit,
            prepared.one(),
            &b,
            UnitDiag::Stored,
            &a,
            prepared.zero(),
            out.submat_mut(.., ..),
            PanelThreshold::Generic,
        );
        assert_eq!(out, a);
        assert!(out
            .as_data_slice()
            .iter()
            .all(|v| v.resource_policy() == Prepare));
        assert!(take_table_observations()[BinaryLogs].local > 0);
    }
}

#[test]
fn extension_witness_participates_before_frobenius() {
    use crate::field::extension::{
        conjugates, minimal_polynomial, relative_norm, relative_trace, BinaryPrimeExt,
        FieldExtension,
    };
    let prepared = Gf2mField::gf256().with_resources(Prepare);
    for policy in [Ordinary, Prohibit] {
        let other = prepared.clone().with_resources(policy);
        let reference = BinaryPrimeExt::new(other.clone()).unwrap();
        let value = other.element(3);
        for (field, x) in [
            (prepared.clone(), value.clone()),
            (other.clone(), prepared.element(3)),
        ] {
            let ext = BinaryPrimeExt::new(field).unwrap();
            take_table_observations();
            assert_eq!(ext.relative_frobenius(&x, 0).resource_policy(), policy);
            assert_eq!(ext.relative_frobenius(&x, 1), &value * &value);
            assert!(!ext.contains(&x));
            let orbit = conjugates(&ext, &x);
            assert!(orbit.iter().all(|v| v.resource_policy() == policy));
            assert_eq!(orbit, conjugates(&reference, &value));
            assert_eq!(relative_norm(&ext, &x), relative_norm(&reference, &value));
            assert_eq!(relative_trace(&ext, &x), relative_trace(&reference, &value));
            assert_eq!(
                minimal_polynomial(&ext, &x),
                minimal_polynomial(&reference, &value)
            );
            assert_eq!(take_table_observations(), Default::default());
        }
    }
}

#[test]
fn byte_hooks_validate_all_handles_before_binding() {
    use crate::field::matrix::UnitDiag;
    use crate::gf2m::Gf2mElement as F;
    let prepared = Gf2mField::gf256().with_resources(Prepare);
    prepared.one().prepare_resources();
    let prohibited = prepared.clone().with_resources(Prohibit);
    for field in [Gf2mField::gf256(), prepared, prohibited.clone()] {
        for (last, allowed) in [
            (
                field.clone().with_scalar_dispatch(false),
                field.resource_policy() != Prohibit,
            ),
            (prohibited.clone(), false),
            (field.clone().with_scalar_dispatch(true), false),
        ] {
            let x = field.element(2);
            let y = last.element(3);
            // The classical GEMM hook requires one shared descriptor.
            let lane = if allowed { field.element(3) } else { y.clone() };
            with_gf256_classical_for_test(true, || {
                let mut out = [field.zero()];
                take_table_observations();
                assert_eq!(
                    F::try_simd_gemm_classical(
                        Routes::AUTOMATIC,
                        &[x.clone(), x.clone()],
                        &[x.clone(), lane.clone()],
                        1,
                        2,
                        1,
                        &mut out,
                        None
                    ),
                    allowed
                );
                assert_registry_access(allowed);
                assert_eq!(
                    F::try_simd_axpy(Routes::AUTOMATIC, &mut out, &x, &[lane]),
                    allowed
                );
                assert_registry_access(allowed);
                assert_eq!(
                    out[0],
                    if allowed {
                        field.element(4)
                    } else {
                        field.zero()
                    }
                );
                let mut panel = [x.clone(), y.clone()];
                let rank = F::try_simd_ple_panel_base(
                    &mut panel,
                    1,
                    2,
                    0,
                    1,
                    &mut [0, 1],
                    &mut Vec::new(),
                    None,
                );
                assert_eq!(rank, allowed.then_some(1));
                assert_registry_access(allowed);
                let a = carrier_families::diagonal(64, &field.zero(), |_| x.clone());
                let mut b = FieldMatrix::new(64, 64, x.clone());
                b.set(63, 63, y.clone());
                let mut out = FieldMatrix::new(64, 64, field.zero());
                assert_eq!(
                    F::try_simd_schur_update(
                        Routes::AUTOMATIC,
                        &a.submat(.., ..),
                        &b.submat(.., ..),
                        &mut out.submat_mut(.., ..),
                        None
                    ),
                    allowed
                );
                assert_registry_access(allowed);
                assert_eq!(
                    F::try_triangular_leaf::<true>(
                        Routes::AUTOMATIC,
                        &a.submat(..8, ..8),
                        &mut b.submat_mut(56.., ..),
                        None,
                        UnitDiag::Stored
                    ),
                    allowed
                );
                assert_registry_access(allowed);
            });
        }
    }
}

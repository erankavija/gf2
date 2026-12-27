//! Runtime binary fields in a fused matrix update.
use gf2_core::field::{
    matrix::{
        gemm_axpy_into_view_with_panel_threshold as update, last_gemm_axpy_dispatch_route,
        FieldMatrix, GemmAxpyRoute,
    },
    panel_gemm::PanelThreshold::Generic,
    resources::ResourcePolicy,
    FieldVec, FiniteField,
};
use gf2_core::gf2m::{with_gf256_classical_for_test, Gf2mElement, Gf2mField};
use ResourcePolicy::{Ordinary, Prepare, Prohibit};

fn check(fields: [&Gf2mField; 5], k: usize, factors: (u64, u64), scalar: bool, eligible: bool) {
    let [x, l, r, y, d] = fields;
    let a = FieldMatrix::new(16, k, l.one());
    let b = FieldMatrix::new(k, 16, r.one());
    let alpha = if factors.0 == 1 {
        -x.one()
    } else {
        x.element(factors.0)
    };
    let beta = y.element(factors.1);
    let old = d.one();
    let expected = if k == 0 {
        beta.clone() * old.clone()
    } else {
        alpha.clone() * (l.element((k % 2) as u64) * r.one()) + beta.clone() * old.clone()
    };
    let inputs = [alpha.clone(), l.one(), r.one(), beta.clone(), old.clone()];
    let handles = &inputs[if k == 0 { 3 } else { 0 }..];
    let policy = handles
        .iter()
        .map(FiniteField::resource_policy)
        .reduce(ResourcePolicy::meet)
        .unwrap();
    let mixed = handles.iter().any(|v| v.resource_policy() != policy);
    let witness = handles
        .iter()
        .find(|v| v.resource_policy() == policy)
        .unwrap();
    let run = |force: Option<bool>| {
        let mut out = FieldMatrix::new(16, 16, old.clone());
        let mut call = || {
            update(
                alpha.clone(),
                &a.submat(.., ..),
                &b.submat(.., ..),
                beta.clone(),
                out.submat_mut(.., ..),
                Generic,
            )
        };
        if let Some(enabled) = force {
            with_gf256_classical_for_test(enabled, call)
        } else {
            call()
        }
        let route = last_gemm_axpy_dispatch_route().unwrap();
        if k == 0 || scalar || policy == Prohibit || force == Some(false) {
            assert_eq!(route, GemmAxpyRoute::PerCell);
        }
        let result = out.into_row_major();
        for v in &result {
            assert_eq!(v, &expected);
            assert_eq!(v.resource_policy(), policy);
            assert!(handles.iter().any(|h| v.shares_handle(h)));
            if mixed {
                assert!(v.shares_handle(witness));
            }
        }
        (route, result)
    };
    let stable = |(route, values): &(GemmAxpyRoute, FieldVec<Gf2mElement>), force| {
        let (again, repeat) = run(force);
        assert_eq!(*route, again);
        assert!(values.iter().zip(repeat).all(|(v, w)| v.shares_handle(&w)));
    };
    let initial = run(None);
    if eligible && policy != Prohibit {
        let vector = cfg!(feature = "simd") && gf2_kernels_simd::gf256_region::detect().is_some();
        assert_eq!(
            initial.0,
            if vector {
                GemmAxpyRoute::WholeGemm
            } else {
                GemmAxpyRoute::PerCell
            }
        );
    }
    for force in [Some(false), Some(true)] {
        let forced = run(force);
        if force == Some(true) && k > 0 && policy != Prohibit && eligible {
            assert_eq!(forced.0, GemmAxpyRoute::WholeGemm);
        }
        stable(&forced, force);
    }
    if policy == Prepare {
        witness.prepare_resources();
    }
    stable(&initial, None);
    #[cfg(feature = "parallel")]
    if k == 16 && policy == Ordinary && !mixed && !scalar && !alpha.shares_handle(&old) {
        for workers in [1, 2] {
            rayon::ThreadPoolBuilder::new()
                .num_threads(workers)
                .build()
                .unwrap()
                .install(|| stable(&initial, None));
        }
    }
}

#[test]
fn runtime_fused_update_handles() {
    for p in [Ordinary, Prepare, Prohibit] {
        for q in [Ordinary, Prepare, Prohibit] {
            for (s, t) in [(false, false), (true, true), (false, true), (true, false)] {
                let a = Gf2mField::gf256().with_resources(p).with_scalar_dispatch(s);
                let b = Gf2mField::gf256().with_resources(q).with_scalar_dispatch(t);
                assert!(!a.one().shares_handle(&b.one()));
                if p == q {
                    assert!((a.one() * b.one()).shares_handle(&a.one()));
                    assert!((b.one() + a.one()).shares_handle(&b.one()));
                }
                for fields in [
                    [&b, &a, &a, &a, &a],
                    [&a, &b, &b, &b, &b],
                    [&a, &a, &a, &a, &b],
                    [&a, &b, &a, &a, &a],
                    [&a, &a, &b, &a, &a],
                    [&a, &a, &a, &b, &a],
                ] {
                    check(
                        fields,
                        16,
                        (1, 1),
                        s && t,
                        !s && !t && p == q && fields[1].one().shares_handle(&fields[2].one()),
                    );
                    check(fields, 17, (3, 5), s && t, false);
                    check(fields, 0, (1, 1), s && t, false);
                }
                if p == q {
                    check([&a; 5], 16, (1, 1), s, !s);
                }
            }
        }
    }
    let field = Gf2mField::gf256();
    let foreign = Gf2mField::new(8, 0x11b);
    check(
        [&foreign, &field, &field, &field, &field],
        0,
        (1, 1),
        false,
        false,
    );
}

#[test]
fn incompatible_participants_panic() {
    let a = Gf2mField::gf256();
    let b = Gf2mField::new(8, 0x11b);
    for force in [None, Some(false), Some(true)] {
        for index in 0..5 {
            let mut fields = [&a; 5];
            fields[index] = &b;
            let [x, l, r, y, d] = fields;
            let run = || {
                let left = FieldMatrix::new(16, 16, l.one());
                let right = FieldMatrix::new(16, 16, r.one());
                let mut out = FieldMatrix::new(16, 16, d.one());
                update(
                    -x.one(),
                    &left.submat(.., ..),
                    &right.submat(.., ..),
                    y.one(),
                    out.submat_mut(.., ..),
                    Generic,
                );
            };
            assert!(
                std::panic::catch_unwind(|| match force {
                    None => run(),
                    Some(enabled) => with_gf256_classical_for_test(enabled, run),
                })
                .is_err(),
                "{index} {force:?}"
            );
        }
    }
}

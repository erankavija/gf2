use super::*;
use gf2_core::field::modulus_select::SelectExtension;
use gf2_core::field::resources::ResourcePolicy;
use gf2_core::field::BinaryPrimeExt;
use gf2_core::gfp::Fp;

fn field<C: Gf2mWideConfig<2>>() -> Gf2mField_<u128> {
    let tail = u128::from(C::MODULUS[0]) | (u128::from(C::MODULUS[1]) << 64);
    Gf2mField_::new(C::M, (1 << C::M) | tail)
}

fn degree128() -> Gf2mField_<u128> {
    let ext = BinaryPrimeExt::<u128>::select(Fp::<2>::new(0), Degree128::M).unwrap();
    let field = ext.field();
    assert_eq!(field.modulus_tail(), u128::from(Degree128::MODULUS[0]));
    field.clone()
}

#[test]
fn runtime_and_scalar_field_laws() {
    test_const_field_axioms_with_cases(
        gf2m_wide_strategy::<2, ScalarDispatch<Degree128>>(),
        2,
        100,
    );
    for field in [field::<Degree65>(), field::<Degree127>(), degree128()] {
        let mask = u128::MAX >> (128 - field.extension_degree());
        for scalar in [false, true] {
            let f = field.clone().with_scalar_dispatch(scalar);
            test_field_axioms_with_cases(
                any::<u128>().prop_map(move |x| f.element(x & mask)).boxed(),
                2,
                100,
            );
        }
    }
}

#[test]
#[should_panic(expected = "Cannot multiply elements from different fields")]
fn runtime_rejects_foreign_zero() {
    let other = field::<Degree127>();
    let _ = degree128().zero() * other.one();
}

/// For h = x^127, 2h reduces to the modulus tail and h needs no reduction.
/// The first two right rows coincide, so their two h products cancel.
fn matrices<F: FiniteField>(left: impl Fn(u128) -> F, right: impl Fn(u128) -> F) {
    let h = 1 << 127;
    let tail = u128::from(Degree128::MODULUS[0]);
    let policy = left(0).resource_policy().meet(right(0).resource_policy());
    for (k, n) in [(0, 1), (3, 2), (4, 1), (65, 2), (2049, 2)] {
        if k == 0 && F::zero_hint().is_none() {
            // A runtime field needs at least one input element as a zero witness.
            continue;
        }
        let a = FieldMatrix::from_row_major(
            4,
            k,
            (0..4 * k)
                .map(|i| {
                    left(match (i / k, i % k) {
                        (1, 0) | (2, 0..=1) | (3, 0) => h,
                        (3, col) if col + 1 == k => 3,
                        _ => 0,
                    })
                })
                .collect(),
        );
        let b = FieldMatrix::from_row_major(
            k,
            n,
            (0..k * n)
                .map(|i| right(if i % n == 0 { 2 } else { 1 }))
                .collect(),
        );
        let x = (0..k).map(|i| b.get(i, 0)).collect();
        let csr = SpFieldMatrix::from_dense(&a);
        let dense = gemm(&a, &b);
        let sparse = csr.matmat(&b);
        let y = a.matvec(&x);
        let sparse_y = csr.matvec(&x);
        let expected = [[0, 0], [tail, h], [0, 0], [tail ^ 6, h ^ 3]];
        for (i, row) in expected.iter().enumerate() {
            for (j, &value) in row.iter().take(n).enumerate() {
                let check = |got: &F| {
                    assert_eq!(got, &left(if k == 0 { 0 } else { value }));
                    assert_eq!(got.resource_policy(), policy);
                };
                check(&dense.get(i, j));
                check(&sparse.get(i, j));
                if j == 0 {
                    check(y.get(i));
                    check(sparse_y.get(i));
                }
            }
        }
    }
}

fn check_matrices() {
    fn wide<C: Gf2mWideConfig<2>>(v: u128) -> Gf2mWide<2, C> {
        Gf2mWide::new([v as u64, (v >> 64) as u64])
    }
    matrices(wide::<Degree128>, wide::<Degree128>);
    matrices(
        wide::<ScalarDispatch<Degree128>>,
        wide::<ScalarDispatch<Degree128>>,
    );
    let f = degree128();
    let policies = [
        ResourcePolicy::Ordinary,
        ResourcePolicy::Prepare,
        ResourcePolicy::Prohibit,
    ];
    for scalar in [false, true] {
        let handle = |p| f.clone().with_resources(p).with_scalar_dispatch(scalar);
        for p in policies {
            let lhs = handle(p);
            for q in policies {
                let rhs = handle(q);
                matrices(|x| lhs.element(x), |x| rhs.element(x));
            }
        }
    }
}

#[test]
fn dense_and_csr_products() {
    #[cfg(feature = "parallel")]
    for workers in [1, 4] {
        rayon::ThreadPoolBuilder::new()
            .num_threads(workers)
            .build()
            .unwrap()
            .install(check_matrices);
    }
    #[cfg(not(feature = "parallel"))]
    check_matrices();
}

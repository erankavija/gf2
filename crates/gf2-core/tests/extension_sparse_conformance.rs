//! CSR products and their transposes over the extension-field carriers.

use gf2_core::field::extension::FieldIdentity;
use gf2_core::field::matrix::FieldMatrix;
use gf2_core::field::sparse_matrix::SparseFieldMatrix;
use gf2_core::field::vec::FieldVec;
use gf2_core::field::{ConstField, FieldPoly, FiniteField};
use gf2_core::gfp::Fp;
use gf2_core::gfpn::{
    ConstQuotient, ConstQuotientConfig, CubicExt, ExtConfig, QuadraticExt, QuotientField,
};
use gf2_core::{gfp, gfpn};

#[path = "support/carrier_families.rs"]
mod carrier_families;
mod common;
#[path = "support/core_tuning.rs"]
mod support;
#[path = "support/quotient_fields.rs"]
#[allow(dead_code)]
mod test_fields;

use carrier_families::{Gf243, ORDERS};

fn element<F: FieldIdentity>(zero: &F, mut index: u64) -> F {
    let p = zero.characteristic();
    let coordinates = (0..zero.extension_degree())
        .map(|_| {
            let digit = index % p;
            index /= p;
            digit
        })
        .collect::<Vec<_>>();
    zero.from_prime_coords(&coordinates).unwrap()
}

fn conformance<F: FieldIdentity>(zero: F) {
    let id = zero.field_id();
    let codec = zero.small_field_coordinates();
    assert_eq!(codec.is_some(), id.order().is_some_and(|q| q <= 1 << 16));
    if let Some((presentation, mut encode, decode)) = codec {
        assert_eq!(presentation, id);
        let mut digits = Vec::new();
        let mut rebuilt = zero.clone();
        for i in 0..id.order().unwrap() as u64 {
            let value = element(&zero, i);
            assert_eq!(encode(&value), Some(i as u16));
            value.write_prime_coords(&mut digits);
            decode(&mut rebuilt, &digits);
            assert_eq!(rebuilt, value);
        }
    }

    // A square CSR with one long row, one singleton and empty trailing rows.
    for order in ORDERS {
        let mut entries: Vec<_> = (0..order)
            .map(|c| (0, c, element(&zero, 1 + (31 * c) as u64)))
            .collect();
        if order > 1 {
            entries.push((1, order - 1, zero.one_like()));
        }
        let matrix = SparseFieldMatrix::from_triplets(order, order, entries);
        for width in ORDERS {
            let mut rhs = FieldMatrix::new(order, width, zero.clone());
            for r in 0..order {
                for (c, cell) in rhs.row_mut(r).iter_mut().enumerate() {
                    *cell = element(&zero, (r * 79 + c * 53) as u64);
                }
            }
            let mut expected = FieldMatrix::new(order, width, zero.clone());
            for r in 0..order {
                for (k, a) in matrix.row_iter(r) {
                    for (sum, b) in expected.row_mut(r).iter_mut().zip(rhs.row(k)) {
                        *sum += a.clone() * b;
                    }
                }
            }
            assert_eq!(
                matrix.matmat(&rhs),
                expected,
                "order {order}, width {width}"
            );
        }
    }

    for rows in ORDERS {
        for cols in ORDERS {
            let mut entries = Vec::new();
            for r in 0..rows {
                let weight = match r % 3 {
                    0 => cols,
                    1 => cols.min(1),
                    _ => 0,
                };
                for c in 0..weight {
                    entries.push((r, c, element(&zero, 1 + (r * 79 + c * 31) as u64)));
                }
            }
            let right: FieldVec<F> = (0..cols)
                .map(|c| element(&zero, (c * 53 + 1) as u64))
                .collect::<Vec<_>>()
                .into();
            let left: FieldVec<F> = (0..rows)
                .map(|r| element(&zero, (r * 47 + 1) as u64))
                .collect::<Vec<_>>()
                .into();
            let mut forward = vec![zero.clone(); rows];
            let mut transpose = vec![zero.clone(); cols];
            for (r, c, a) in &entries {
                forward[*r] += a.clone() * &right[*c];
                transpose[*c] += a.clone() * &left[*r];
            }
            let matrix = SparseFieldMatrix::from_triplets(rows, cols, entries);
            if cols == 0 && rows > 0 && F::zero_hint().is_none() {
                assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    matrix.matvec(&right)
                }))
                .is_err());
            } else {
                assert_eq!(matrix.matvec(&right).as_slice(), forward, "{rows} × {cols}");
            }
            if rows == 0 && cols > 0 && F::zero_hint().is_none() {
                assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    matrix.matvec_transpose(&left)
                }))
                .is_err());
            } else {
                assert_eq!(
                    matrix.matvec_transpose(&left).as_slice(),
                    transpose,
                    "{rows} × {cols}"
                );
            }
            if rows > 0 && cols > 0 {
                let mut changed = matrix.clone();
                // CSR exposes immutable slices. clone_from replaces both its pattern and values.
                let replacement =
                    SparseFieldMatrix::from_triplets(rows, cols, [(0, 0, element(&zero, 2))]);
                changed.clone_from(&replacement);
                assert_eq!(changed, replacement);
                let rhs = FieldMatrix::new(cols, 1, zero.one_like());
                let mut expected = FieldMatrix::new(rows, 1, zero.clone());
                expected.set(0, 0, element(&zero, 2));
                assert_eq!(changed.matmat(&rhs), expected);
                assert_eq!(changed.matvec(&right)[0], element(&zero, 2) * &right[0]);
                assert_eq!(changed, replacement);
                assert_eq!(
                    changed.matvec_transpose(&left),
                    replacement.matvec_transpose(&left)
                );
                assert_eq!(changed, replacement);
            }
        }
    }
}

fn identity_radix_sparse_products(table_budget: usize) {
    use gf2_core::tuning::{self, CoreSelectors, CoreTuning};

    let mut selectors = CoreSelectors::CONSERVATIVE;
    selectors.extension_field = selectors.extension_field.with_log_table_bytes(table_budget);
    let profile = support::prepared_core(CoreTuning::from_selectors(selectors));
    tuning::install(profile).unwrap();

    conformance(test_fields::Gf9::zero());

    // Over GF(25) = GF(5)[u]/(u² − 2), (1 + u)^8 ≠ 1, so 1 + u is a noncube.
    struct Square;
    impl ExtConfig for Square {
        type BaseField = Fp<5>;
        const NON_RESIDUE: Fp<5> = Fp::new(2);
    }
    struct Cube;
    impl ExtConfig for Cube {
        type BaseField = QuadraticExt<Square>;
        const NON_RESIDUE: Self::BaseField = QuadraticExt::new(Fp::new(1), Fp::new(1));
    }
    conformance(CubicExt::<Cube>::zero());

    type F = ConstQuotient<5, Gf243>;
    conformance(F::zero());
    let runtime = QuotientField::new(Fp::zero(), F::modulus()).unwrap();
    conformance(runtime.element(vec![]).unwrap());
}

support::fresh_tuning_test!(
    identity_radix_sparse_products_with_tables,
    {
        identity_radix_sparse_products(usize::MAX);
    },
    identity_radix_sparse_products_with_generic_arithmetic,
    {
        identity_radix_sparse_products(1);
    }
);

#[test]
fn quadratic_sparse_products() {
    conformance(common::Fq2Small::zero());
}

#[test]
fn cubic_sparse_products() {
    conformance(common::Fq3Fp7Beta3::zero());
}

#[test]
fn const_quotient_sparse_products() {
    conformance(ConstQuotient::<3, test_fields::Gf125QuotientConfig>::zero());
    conformance(ConstQuotient::<2, test_fields::Gf81QuotientConfig>::zero());
}

#[test]
fn runtime_quotient_sparse_products() {
    for linear in [1, 6] {
        let modulus = FieldPoly::new(vec![Fp::<7>::new(3), Fp::new(linear), Fp::one()]);
        let field = QuotientField::new(Fp::zero(), modulus).unwrap();
        conformance(field.element(vec![]).unwrap());
    }
}

#[test]
fn large_field_sparse_products() {
    conformance(common::Fq2Large::zero());
}

#[test]
fn degree_one_binary_table_matches_generic_sparse_products() {
    use gf2_core::gf2m::Gf2mField;

    let generic = Gf2mField::new(1, 0b11);
    let tabled = generic.clone().with_tables();
    assert_eq!(tabled.primitive_element(), Some(tabled.one()));
    for field in [&generic, &tabled] {
        let matrix = SparseFieldMatrix::from_triplets(
            2,
            2,
            [
                (0, 0, field.one()),
                (0, 1, field.one()),
                (1, 0, field.one()),
            ],
        );
        let x = FieldVec::from(vec![field.one(), field.one()]);
        let expected = FieldVec::from(vec![field.zero(), field.one()]);
        assert_eq!(matrix.matvec(&x), expected);
        assert_eq!(matrix.matvec_transpose(&x), expected);
    }
}

#[test]
fn sums_cross_packed_lane_boundaries_in_both_directions() {
    struct Binary8;
    impl ConstQuotientConfig<8> for Binary8 {
        type BaseField = Fp<2>;
        const MODULUS: [Fp<2>; 8] = [
            Fp::new(1),
            Fp::new(0),
            Fp::new(1),
            Fp::new(1),
            Fp::new(1),
            Fp::new(0),
            Fp::new(0),
            Fp::new(0),
        ];
    }
    type F = ConstQuotient<8, Binary8>;
    let a = F::new([Fp::one(); 8]);
    let x = FieldVec::from(vec![F::one(); 1025]);
    for transpose in [false, true] {
        let (m, n) = if transpose { (1025, 1) } else { (1, 1025) };
        let matrix = SparseFieldMatrix::from_triplets(m, n, (0..1025).map(|i| (i % m, i % n, a)));
        if !transpose {
            let rhs = FieldMatrix::new(n, 65, F::one());
            assert_eq!(matrix.matmat(&rhs), FieldMatrix::new(m, 65, a));
        }
        let y = if transpose {
            matrix.matvec_transpose(&x)
        } else {
            matrix.matvec(&x)
        };
        assert_eq!(y.as_slice(), &[a]);
    }
}

#[test]
fn runtime_quotient_handles_an_extension_base_and_unused_foreign_input() {
    use gf2_core::gf2m::Gf2mField;
    let base = Gf2mField::new(2, 0b111);
    let field = |constant| {
        let modulus = FieldPoly::new(vec![base.element(constant), base.one(), base.one()]);
        QuotientField::new(base.zero(), modulus).unwrap()
    };
    let a = field(2).element(vec![]).unwrap();
    let b = field(3).element(vec![]).unwrap();
    conformance(a.clone());
    let one = a.one_like();
    let matrix = SparseFieldMatrix::from_triplets(2, 2, [(0, 0, one.clone())]);
    let rhs = FieldMatrix::from_rows(vec![vec![one.clone()].into(), vec![b.clone()].into()]);
    let product = FieldMatrix::from_rows(vec![vec![one.clone()].into(), vec![a.clone()].into()]);
    assert_eq!(matrix.matmat(&rhs), product);
    let x = FieldVec::from(vec![one.clone(), b]);
    let expected = FieldVec::from(vec![one, a]);
    assert_eq!(matrix.matvec(&x), expected);
    assert_eq!(matrix.matvec_transpose(&x), expected);
}

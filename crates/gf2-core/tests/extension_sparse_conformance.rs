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

use carrier_families::{Gf243, Gf343, Gf49A, Gf961, ORDERS};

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

fn coordinate_conformance<F: FieldIdentity>(zero: &F, fixed: bool) {
    let id = zero.field_id();
    let codec = zero.small_field_coordinates();
    assert_eq!(codec.is_some(), id.order().is_some_and(|q| q <= 1 << 16));
    let bits = u64::BITS as usize / id.degree();
    let mask = u64::MAX >> (u64::BITS as usize - bits);
    let fixed_codec = zero.fixed_packed_coordinates(|sum, i| ((sum >> (i * bits)) & mask) as u32);
    assert_eq!(fixed_codec.is_some(), fixed, "{id:?}");
    if let Some((presentation, mut encode, decode)) = codec {
        assert_eq!(presentation, id);
        let mut digits = Vec::new();
        let mut rebuilt = zero.clone();
        for i in 0..id.order().unwrap() as u64 {
            let value = element(zero, i);
            assert_eq!(encode(&value), Some(i as u16));
            value.write_prime_coords(&mut digits);
            decode(&mut rebuilt, &digits);
            assert_eq!(rebuilt, value);
            if let Some((encode_fixed, decode_fixed)) = &fixed_codec {
                assert_eq!(encode_fixed(&value), i as u16);
                let pack = |lift| {
                    digits.iter().enumerate().fold(0, |sum, (i, &digit)| {
                        let lane = if lift {
                            digit + (mask - digit) / id.characteristic() * id.characteristic()
                        } else {
                            digit
                        };
                        sum | (lane << (i * bits))
                    })
                };
                assert_eq!(decode_fixed(pack(false)), rebuilt);
                assert_eq!(decode_fixed(pack(true)), rebuilt);
            }
        }
    }
}

fn conformance<F: FieldIdentity>(zero: F, fixed: bool) {
    coordinate_conformance(&zero, fixed);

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
                assert_forward(&matrix, &right, &forward, &zero);
                let all_zero = FieldVec::from(vec![zero.clone(); cols]);
                assert_forward(&matrix, &all_zero, &vec![zero.clone(); rows], &zero);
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
                let mut forward = vec![zero.clone(); rows];
                forward[0] = element(&zero, 2) * &right[0];
                assert_forward(&changed, &right, &forward, &zero);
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

fn assert_forward<F: FieldIdentity>(
    matrix: &SparseFieldMatrix<F>,
    rhs: &FieldVec<F>,
    expected: &[F],
    zero: &F,
) {
    let actual = matrix.matvec(rhs);
    assert_eq!(actual.as_slice(), expected, "{:?}", matrix.shape());
    let mut actual_digits = Vec::new();
    let mut expected_digits = Vec::new();
    for (a, b) in actual.as_slice().iter().zip(expected) {
        a.write_prime_coords(&mut actual_digits);
        b.write_prime_coords(&mut expected_digits);
        assert_eq!(actual_digits, expected_digits, "{:?}", zero.field_id());
    }
}

fn exact_weights<F: FieldIdentity>(zero: &F) {
    let largest = element(zero, zero.field_id().order().unwrap() as u64 - 1);
    let one = zero.one_like();
    for weight in [8, 32] {
        let matrix = SparseFieldMatrix::from_triplets(
            2,
            65,
            (0..weight).map(|c| {
                (
                    0,
                    c,
                    if c % 2 == 0 {
                        largest.clone()
                    } else {
                        -largest.clone()
                    },
                )
            }),
        );
        assert_eq!(matrix.row_iter(0).count(), weight);
        let rhs = FieldVec::from(vec![one.clone(); 65]);
        assert_forward(&matrix, &rhs, &[zero.clone(), zero.clone()], zero);
        let mut rhs = rhs;
        rhs.set(weight - 1, zero.clone());
        assert_forward(&matrix, &rhs, &[largest.clone(), zero.clone()], zero);
    }
}

fn install_selectors(
    table_budget: usize,
    enable_fixed_matvec: bool,
    enable_fixed_matmat_decode: bool,
) {
    use gf2_core::tuning::{self, CoreSelectors, CoreTuning};

    let mut selectors = CoreSelectors::CONSERVATIVE;
    selectors.extension_field = selectors
        .extension_field
        .with_log_table_bytes(table_budget)
        .with_fixed_sparse_matvec_coordinates(enable_fixed_matvec)
        .with_fixed_sparse_matmat_decode(enable_fixed_matmat_decode);
    let profile = support::prepared_core(CoreTuning::from_selectors(selectors));
    tuning::install(profile).unwrap();
}

fn sparse_product_routes(
    table_budget: usize,
    enable_fixed_matvec: bool,
    enable_fixed_matmat_decode: bool,
    runtime_first: bool,
) {
    install_selectors(
        table_budget,
        enable_fixed_matvec,
        enable_fixed_matmat_decode,
    );

    conformance(test_fields::Gf9::zero(), false);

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
    conformance(CubicExt::<Cube>::zero(), false);

    let static_zero = ConstQuotient::<5, Gf243>::zero();
    let runtime = ConstQuotient::<5, Gf243>::runtime_field().unwrap();
    let runtime_zero = runtime.element(vec![]).unwrap();
    assert_eq!(static_zero.field_id(), runtime_zero.field_id());
    if runtime_first {
        conformance(runtime_zero.clone(), false);
    }
    comparison_field(static_zero);
    if !runtime_first {
        conformance(runtime_zero, false);
    }
    comparison_field(ConstQuotient::<2, Gf49A>::zero());
    comparison_field(ConstQuotient::<3, Gf343>::zero());
    comparison_field(ConstQuotient::<2, Gf961>::zero());
    comparison_field(ConstQuotient::<4, Binary4>::zero());
    comparison_field(ConstQuotient::<8, Binary8>::zero());
}

// x^4 + x + 1.
struct Binary4;
impl ConstQuotientConfig<4> for Binary4 {
    type BaseField = Fp<2>;
    const MODULUS: [Fp<2>; 4] = [Fp::new(1), Fp::new(1), Fp::new(0), Fp::new(0)];
}

// x^8 + x^4 + x^3 + x^2 + 1.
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

fn comparison_field<F: FieldIdentity>(zero: F) {
    exact_weights(&zero);
    conformance(zero, true);
}

support::fresh_tuning_test!(
    sparse_products_with_fixed_coordinates,
    {
        sparse_product_routes(usize::MAX, true, true, false);
    },
    sparse_products_with_fixed_coordinates_runtime_first,
    {
        sparse_product_routes(usize::MAX, true, true, true);
    },
    sparse_products_with_general_coordinates,
    {
        sparse_product_routes(usize::MAX, false, false, false);
    },
    sparse_products_with_generic_arithmetic,
    {
        sparse_product_routes(1, true, true, false);
    },
    sparse_products_at_the_table_order_limit,
    {
        install_selectors(usize::MAX, true, true);
        binary_order_limit();
    }
);

#[test]
fn quadratic_sparse_products() {
    conformance(common::Fq2Small::zero(), false);
}

#[test]
fn cubic_sparse_products() {
    conformance(common::Fq3Fp7Beta3::zero(), false);
}

#[test]
fn const_quotient_sparse_products() {
    conformance(
        ConstQuotient::<3, test_fields::Gf125QuotientConfig>::zero(),
        true,
    );
    conformance(
        ConstQuotient::<2, test_fields::Gf81QuotientConfig>::zero(),
        false,
    );
}

#[test]
fn runtime_quotient_sparse_products() {
    for linear in [1, 6] {
        let modulus = FieldPoly::new(vec![Fp::<7>::new(3), Fp::new(linear), Fp::one()]);
        let field = QuotientField::new(Fp::zero(), modulus).unwrap();
        conformance(field.element(vec![]).unwrap(), false);
    }
}

#[test]
fn large_field_sparse_products() {
    conformance(common::Fq2Large::zero(), false);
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
    type F = ConstQuotient<8, Binary8>;
    let a = F::new([Fp::one(); 8]);
    let chunk = (1usize << (u64::BITS / 8)) - 2;
    for weight in [chunk - 1, chunk, chunk + 1, 1025] {
        let matrix = SparseFieldMatrix::from_triplets(
            3,
            weight,
            (0..weight).map(|i| (0, i, a)).chain([(1, 0, a)]),
        );
        let mut x = FieldVec::from(vec![F::one(); weight]);
        let expected = a * F::new(std::array::from_fn(|i| {
            Fp::new(if i == 0 { weight as u64 } else { 0 })
        }));
        assert_forward(&matrix, &x, &[expected, a, F::zero()], &F::zero());
        x.set(weight - 1, F::zero());
        assert_forward(&matrix, &x, &[expected + a, a, F::zero()], &F::zero());

        if weight == 1025 {
            let rhs = FieldMatrix::new(weight, 3, F::one());
            let y = FieldMatrix::from_rows(vec![
                vec![a; 3].into(),
                vec![a; 3].into(),
                vec![F::zero(); 3].into(),
            ]);
            assert_eq!(matrix.matmat(&rhs), y);
            let transpose =
                SparseFieldMatrix::from_triplets(weight, 1, (0..weight).map(|i| (i, 0, a)));
            let x = FieldVec::from(vec![F::one(); weight]);
            assert_eq!(transpose.matvec_transpose(&x).as_slice(), &[a]);
        }
    }
}

fn binary_order_limit() {
    // x^16 + x^12 + x^3 + x + 1.
    struct Binary16;
    impl ConstQuotientConfig<16> for Binary16 {
        type BaseField = Fp<2>;
        const MODULUS: [Fp<2>; 16] = {
            let mut coefficients = [Fp::new(0); 16];
            coefficients[0] = Fp::new(1);
            coefficients[1] = Fp::new(1);
            coefficients[3] = Fp::new(1);
            coefficients[12] = Fp::new(1);
            coefficients
        };
    }
    type F = ConstQuotient<16, Binary16>;
    F::extension().unwrap();
    let zero = F::zero();
    coordinate_conformance(&zero, true);
    let largest = element(&zero, u64::from(u16::MAX));
    let matrix = SparseFieldMatrix::from_triplets(3, 2, [(0, 0, largest), (1, 1, F::one())]);
    let rhs = FieldVec::from(vec![F::one(), largest]);
    assert_forward(&matrix, &rhs, &[largest, largest, zero], &zero);
    let rhs = FieldVec::from(vec![zero, F::one()]);
    assert_forward(&matrix, &rhs, &[zero, F::one(), zero], &zero);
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
    conformance(a.clone(), false);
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

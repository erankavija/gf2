//! CSR products and their transposes over the extension-field carriers.

use gf2_core::field::extension::FieldIdentity;
use gf2_core::field::matrix::FieldMatrix;
use gf2_core::field::sparse_matrix::{
    force_general_sparse_decode, SpFieldMatrix, SparseProductPacking,
};
use gf2_core::field::vec::FieldVec;
use gf2_core::field::{
    ConstField, CoordinateLayout, FieldPoly, FiniteField, FiniteFieldExt, PresentationCoordinates,
};
use gf2_core::gfp::Fp;
use gf2_core::gfpn::{
    ConstQuotient, ConstQuotientConfig, CubicExt, ExtConfig, QuadraticExt, QuotientField,
};
use gf2_core::reference::{Routes, SparseForward, SparseProduct};
use gf2_core::{gfp, gfpn};

#[path = "support/carrier_families.rs"]
mod carrier_families;
#[path = "support/fresh_case.rs"]
mod support;
#[path = "support/quotient_fields.rs"]
#[allow(dead_code)]
mod test_fields;
#[path = "support/tower_fields.rs"]
mod tower_fields;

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
    let codec = zero.presentation_coordinates().unwrap();
    assert_eq!(codec.field_id(), id);
    assert_eq!(
        codec.admits_packed_powers() && codec.layout() == CoordinateLayout::FixedPrimeQuotient,
        fixed
    );
    let bits = u64::BITS as usize / id.degree();
    let mask = u64::MAX >> (u64::BITS as usize - bits);
    if codec.small_order().is_some() {
        let mut digits = Vec::new();
        let mut rebuilt = zero.clone();
        for i in 0..id.order().unwrap() as u64 {
            let value = element(zero, i);
            assert_eq!(codec.encode_u16_unchecked(&value), Some(i as u16));
            value.write_prime_coords(&mut digits);
            codec.decode(&mut rebuilt, &digits);
            assert_eq!(rebuilt, value);
            if fixed {
                let decode_fixed = |sum| {
                    let mut x = zero.clone();
                    codec.decode_residues(&mut x, |i| (sum >> (i * bits)) & mask);
                    x
                };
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

/// Canonical CSR of `a · b` from every pair product, summed by `from_coo`.
fn matmul_oracle<F: FieldIdentity>(a: &SpFieldMatrix<F>, b: &SpFieldMatrix<F>) -> SpFieldMatrix<F> {
    let mut triplets = Vec::new();
    for r in 0..a.rows() {
        for (k, x) in a.row_iter(r) {
            for (c, y) in b.row_iter(k) {
                triplets.push((r, c, x.clone() * y.clone()));
            }
        }
    }
    SpFieldMatrix::from_coo(a.rows(), b.cols(), triplets)
}

fn assert_matmul<F: FieldIdentity>(routes: Routes, a: &SpFieldMatrix<F>, b: &SpFieldMatrix<F>) {
    let expected = matmul_oracle(a, b);
    let actual = routes.on(a).matmul(b);
    assert_eq!(actual, a.matmul(b));
    assert_eq!(actual.shape(), expected.shape());
    assert_eq!(
        actual.as_raw_parts(),
        expected.as_raw_parts(),
        "{:?} · {:?}",
        a.shape(),
        b.shape()
    );
    let (row_ptr, cols, values) = actual.as_raw_parts();
    for bounds in row_ptr.windows(2) {
        assert!(cols[bounds[0]..bounds[1]].is_sorted_by(|x, y| x < y));
    }
    assert!(values.iter().all(|v| !v.is_zero()));
}

/// Sparse-times-sparse products over every word-boundary shape: full,
/// singleton and empty rows of `A`, and strided, last-column-only and empty
/// rows of `B`, so several products collide in one output cell.
fn matmul_conformance<F: FieldIdentity>(routes: Routes, zero: &F) {
    let left = |rows: usize, inner: usize| {
        let mut entries = Vec::new();
        for r in 0..rows {
            let weight = match r % 3 {
                0 => inner,
                1 => inner.min(1),
                _ => 0,
            };
            for k in 0..weight {
                entries.push((r, k, element(zero, 1 + (r * 79 + k * 31) as u64)));
            }
        }
        SpFieldMatrix::from_coo(rows, inner, entries)
    };
    let right = |inner: usize, cols: usize| {
        let mut entries = Vec::new();
        for k in 0..inner {
            let columns: Vec<_> = match k % 3 {
                0 => (0..cols).filter(|c| (c + k) % 5 == 0).collect(),
                1 => cols.checked_sub(1).into_iter().collect(),
                _ => Vec::new(),
            };
            for c in columns {
                entries.push((k, c, element(zero, 2 + (k * 47 + c * 53) as u64)));
            }
        }
        SpFieldMatrix::from_coo(inner, cols, entries)
    };
    for rows in ORDERS {
        for inner in ORDERS {
            let a = left(rows, inner);
            for cols in ORDERS {
                let b = right(inner, cols);
                assert_matmul(routes, &a, &b);
                // Repeat with any operand caches warm.
                assert_matmul(routes, &a, &b);
            }
            if rows == inner {
                assert_matmul(routes, &a, &a);
                let product = routes.on(&a).matmul(&a);
                assert_matmul(routes, &product, &a);
            }
        }
    }
    // A full cancellation in one cell followed by a later contribution.
    let x = element(zero, 5);
    let a = SpFieldMatrix::from_coo(
        1,
        3,
        [(0, 0, x.clone()), (0, 1, -x.clone()), (0, 2, x.clone())],
    );
    let b = SpFieldMatrix::from_coo(
        3,
        65,
        [
            (0, 64, x.clone()),
            (1, 64, x.clone()),
            (2, 64, x.clone()),
            (1, 0, x.clone()),
            (0, 0, x.clone()),
        ],
    );
    assert_matmul(routes, &a, &b);
    let mut replaced = a.clone();
    replaced.clone_from(&SpFieldMatrix::from_coo(1, 3, [(0, 1, x.clone())]));
    assert_matmul(routes, &replaced, &b);
}

fn conformance<F: FieldIdentity>(zero: F, fixed: bool) {
    conformance_with(Routes::AUTOMATIC, zero, fixed);
}

fn csr_conformance<F: FieldIdentity>(routes: Routes, zero: &F) {
    let one = zero.one_like();
    assert_eq!(
        SpFieldMatrix::<F>::from_csr(1, 1, vec![0, 0], vec![], vec![]),
        SpFieldMatrix::zeros(1, 1)
    );
    for rows in ORDERS {
        for cols in ORDERS {
            // Separate two populated rows with empty rows on both sides and between them.
            let entries = (0..rows)
                .filter(|&r| rows == 1 || r == 1 || r + 2 == rows)
                .flat_map(|r| {
                    (0..cols)
                        .filter(|&c| c == 0 || c + 1 == cols)
                        .map(move |c| (r, c))
                })
                .map(|(r, c)| (r, c, if c == 0 { one.clone() } else { -one.clone() }));
            let coo = SpFieldMatrix::from_coo(rows, cols, entries);
            let (row_ptr, col_idx, values) = coo.as_raw_parts();
            let (row_ptr, col_idx, values) = (row_ptr.to_vec(), col_idx.to_vec(), values.to_vec());
            let storage = (row_ptr.as_ptr(), col_idx.as_ptr(), values.as_ptr());
            let csr = SpFieldMatrix::from_csr(rows, cols, row_ptr, col_idx, values);
            assert_eq!(csr, coo);
            let (row_ptr, col_idx, values) = csr.as_raw_parts();
            assert_eq!(
                storage,
                (row_ptr.as_ptr(), col_idx.as_ptr(), values.as_ptr())
            );

            let sparse_rhs =
                SpFieldMatrix::from_coo(cols, 2, (0..cols).map(|r| (r, r % 2, one.clone())));
            assert_eq!(
                routes.on(&csr).matmul(&sparse_rhs),
                routes.on(&coo).matmul(&sparse_rhs)
            );
            if csr.nnz() > 0 {
                let rhs = FieldMatrix::new(cols, 2, one.clone());
                let right = FieldVec::from(vec![one.clone(); cols]);
                let left = FieldVec::from(vec![one.clone(); rows]);
                assert_eq!(routes.on(&csr).matmat(&rhs), routes.on(&coo).matmat(&rhs));
                assert_eq!(
                    routes.on(&csr).matvec(&right),
                    routes.on(&coo).matvec(&right)
                );
                assert_eq!(
                    routes.on(&csr).matvec_transpose(&left),
                    routes.on(&coo).matvec_transpose(&left)
                );
            }
        }
    }
}

fn conformance_with<F: FieldIdentity>(routes: Routes, zero: F, fixed: bool) {
    coordinate_conformance(&zero, fixed);
    csr_conformance(routes, &zero);
    matmul_conformance(routes, &zero);

    // A square CSR with one long row, one singleton and empty trailing rows.
    for order in ORDERS {
        let mut entries: Vec<_> = (0..order)
            .map(|c| (0, c, element(&zero, 1 + (31 * c) as u64)))
            .collect();
        if order > 1 {
            entries.push((1, order - 1, zero.one_like()));
        }
        let matrix = SpFieldMatrix::from_coo(order, order, entries);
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
                routes.on(&matrix).matmat(&rhs),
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
            let matrix = SpFieldMatrix::from_coo(rows, cols, entries);
            if cols == 0 && rows > 0 && F::zero_hint().is_none() {
                assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    routes.on(&matrix).matvec(&right)
                }))
                .is_err());
            } else {
                assert_forward(routes, &matrix, &right, &forward, &zero);
                let all_zero = FieldVec::from(vec![zero.clone(); cols]);
                assert_forward(routes, &matrix, &all_zero, &vec![zero.clone(); rows], &zero);
            }
            if rows == 0 && cols > 0 && F::zero_hint().is_none() {
                assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    routes.on(&matrix).matvec_transpose(&left)
                }))
                .is_err());
            } else {
                assert_eq!(
                    routes.on(&matrix).matvec_transpose(&left).as_slice(),
                    transpose,
                    "{rows} × {cols}"
                );
            }
            if rows > 0 && cols > 0 {
                let mut changed = matrix.clone();
                // CSR exposes immutable slices. clone_from replaces both its pattern and values.
                let replacement = SpFieldMatrix::from_coo(rows, cols, [(0, 0, element(&zero, 2))]);
                changed.clone_from(&replacement);
                assert_eq!(changed, replacement);
                let rhs = FieldMatrix::new(cols, 1, zero.one_like());
                let mut expected = FieldMatrix::new(rows, 1, zero.clone());
                expected.set(0, 0, element(&zero, 2));
                assert_eq!(routes.on(&changed).matmat(&rhs), expected);
                let mut forward = vec![zero.clone(); rows];
                forward[0] = element(&zero, 2) * &right[0];
                assert_forward(routes, &changed, &right, &forward, &zero);
                assert_eq!(changed, replacement);
                assert_eq!(
                    routes.on(&changed).matvec_transpose(&left),
                    replacement.matvec_transpose(&left)
                );
                assert_eq!(changed, replacement);
            }
        }
    }
}

fn assert_forward<F: FieldIdentity>(
    routes: Routes,
    matrix: &SpFieldMatrix<F>,
    rhs: &FieldVec<F>,
    expected: &[F],
    zero: &F,
) {
    let actual = routes.on(matrix).matvec(rhs);
    assert_eq!(actual.as_slice(), expected, "{:?}", matrix.shape());
    let mut actual_digits = Vec::new();
    let mut expected_digits = Vec::new();
    for (a, b) in actual.as_slice().iter().zip(expected) {
        a.write_prime_coords(&mut actual_digits);
        b.write_prime_coords(&mut expected_digits);
        assert_eq!(actual_digits, expected_digits, "{:?}", zero.field_id());
    }
}

fn exact_weights<F: FieldIdentity>(routes: Routes, zero: &F) {
    let largest = element(zero, zero.field_id().order().unwrap() as u64 - 1);
    let one = zero.one_like();
    for weight in [8, 32] {
        let matrix = SpFieldMatrix::from_coo(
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
        assert_forward(routes, &matrix, &rhs, &[zero.clone(), zero.clone()], zero);
        let mut rhs = rhs;
        rhs.set(weight - 1, zero.clone());
        assert_forward(
            routes,
            &matrix,
            &rhs,
            &[largest.clone(), zero.clone()],
            zero,
        );
    }
}

/// Every table within memory, whatever the host's private cache.
const LARGE: Routes = Routes::AUTOMATIC.with_table_budget(Some(usize::MAX));
/// No table.
const SMALL: Routes = Routes::AUTOMATIC.with_table_budget(Some(1));
/// No table and no packed convolution.
const NATIVE: Routes = SMALL
    .with_sparse_forward(SparseForward::Native)
    .with_sparse_product(SparseProduct::Unpacked);

fn sparse_product_routes(routes: Routes, runtime_first: bool) {
    conformance_with(routes, test_fields::Gf9::zero(), false);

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
    conformance_with(routes, CubicExt::<Cube>::zero(), false);

    let static_zero = ConstQuotient::<5, Gf243>::zero();
    let runtime = ConstQuotient::<5, Gf243>::runtime_field().unwrap();
    let runtime_zero = runtime.element(vec![]).unwrap();
    assert_eq!(static_zero.field_id(), runtime_zero.field_id());
    if runtime_first {
        conformance_with(routes, runtime_zero.clone(), false);
    }
    comparison_field(routes, static_zero);
    if !runtime_first {
        conformance_with(routes, runtime_zero, false);
    }
    comparison_field(routes, ConstQuotient::<2, Gf49A>::zero());
    comparison_field(routes, ConstQuotient::<3, Gf343>::zero());
    comparison_field(routes, ConstQuotient::<2, Gf961>::zero());
    comparison_field(routes, ConstQuotient::<4, Binary4>::zero());
    comparison_field(routes, ConstQuotient::<8, Binary8>::zero());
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

fn comparison_field<F: FieldIdentity>(routes: Routes, zero: F) {
    exact_weights(routes, &zero);
    conformance_with(routes, zero, true);
}

support::fresh_tuning_test!(
    sparse_convolution_when_small_power_tables_decline,
    {
        // Unequal halves and a modulus with three nonconstant terms.
        conformance_with(SMALL, ConstQuotient::<5, Gf243>::zero(), true);
        comparison_field(SMALL, ConstQuotient::<8, Binary8>::zero());
    },
    sparse_products_with_native_convolution_override,
    {
        let one = Octic::one();
        let a = SpFieldMatrix::from_coo(1, 1, [(0, 0, one)]);
        assert_eq!(NATIVE.on(&a).matvec(&vec![one].into()).as_slice(), &[one]);
        assert_eq!(a.product_packing(), (SparseProductPacking::Native, 0));
        conformance_with(NATIVE, Octic::zero(), false);
    },
    sparse_products_with_fixed_coordinates,
    {
        sparse_product_routes(LARGE.with_sparse_product(SparseProduct::Table), false);
    },
    sparse_products_with_fixed_coordinates_runtime_first,
    {
        sparse_product_routes(LARGE, true);
        centred_matmul_general_fold_capacity(LARGE);
    },
    sparse_products_with_general_coordinates,
    {
        force_general_sparse_decode(true);
        let routes = LARGE.with_sparse_product(SparseProduct::Carrier);
        sparse_product_routes(routes, false);
        centred_matmul_general_fold_capacity(routes);
    },
    sparse_products_with_generic_arithmetic,
    {
        sparse_product_routes(NATIVE.with_sparse_product(SparseProduct::Table), false);
    },
    sparse_products_at_the_table_order_limit,
    {
        binary_order_limit();
    }
);

#[test]
fn quadratic_sparse_products() {
    conformance(tower_fields::Fq2Small::zero(), false);
}

#[test]
fn cubic_sparse_products() {
    conformance(tower_fields::Fq3Fp7Beta3::zero(), false);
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
    conformance(tower_fields::Fq2Large::zero(), false);
}

mod invalid_csr {
    use super::*;

    type F = Fp<7>;

    #[test]
    #[should_panic(expected = "SpFieldMatrix::from_csr: rows + 1 overflows usize")]
    fn row_count_overflow() {
        SpFieldMatrix::<F>::from_csr(usize::MAX, 0, vec![], vec![], vec![]);
    }

    #[test]
    #[should_panic(expected = "SpFieldMatrix::from_csr: row_ptr length must equal rows + 1")]
    fn row_ptr_length() {
        SpFieldMatrix::<F>::from_csr(0, 0, vec![], vec![], vec![]);
    }

    #[test]
    #[should_panic(expected = "SpFieldMatrix::from_csr: row_ptr must start at 0")]
    fn row_ptr_start() {
        SpFieldMatrix::from_csr(1, 1, vec![1, 1], vec![0], vec![F::one()]);
    }

    #[test]
    #[should_panic(expected = "SpFieldMatrix::from_csr: row_ptr decreases")]
    fn row_ptr_decreases() {
        SpFieldMatrix::from_csr(3, 1, vec![0, 1, 0, 1], vec![0], vec![F::one()]);
    }

    #[test]
    #[should_panic(expected = "SpFieldMatrix::from_csr: row_ptr exceeds nnz")]
    fn intermediate_offset_exceeds_nnz() {
        SpFieldMatrix::from_csr(2, 1, vec![0, 2, 1], vec![0], vec![F::one()]);
    }

    #[test]
    #[should_panic(expected = "SpFieldMatrix::from_csr: row_ptr must end at nnz")]
    fn row_ptr_end() {
        SpFieldMatrix::from_csr(1, 1, vec![0, 0], vec![0], vec![F::one()]);
    }

    #[test]
    #[should_panic(expected = "SpFieldMatrix::from_csr: col_idx and values lengths differ")]
    fn entry_lengths() {
        SpFieldMatrix::from_csr(1, 1, vec![0, 1], vec![], vec![F::one()]);
    }

    #[test]
    #[should_panic(expected = "SpFieldMatrix::from_csr: col 1 out of bounds")]
    fn column_out_of_bounds() {
        SpFieldMatrix::from_csr(1, 1, vec![0, 1], vec![1], vec![F::one()]);
    }

    #[test]
    #[should_panic(expected = "SpFieldMatrix::from_csr: columns must be strictly ascending")]
    fn columns_descend() {
        SpFieldMatrix::from_csr(1, 2, vec![0, 2], vec![1, 0], vec![F::one(); 2]);
    }

    #[test]
    #[should_panic(expected = "SpFieldMatrix::from_csr: columns must be strictly ascending")]
    fn duplicate_columns() {
        SpFieldMatrix::from_csr(1, 2, vec![0, 2], vec![1, 1], vec![F::one(); 2]);
    }

    #[test]
    #[should_panic(expected = "SpFieldMatrix::from_csr: stored zero")]
    fn stored_zero() {
        SpFieldMatrix::from_csr(1, 1, vec![0, 1], vec![0], vec![F::zero()]);
    }
}

/// Rows of these products span several reduction chunks, and the base of the
/// quintic admits fewer unreduced products than its degree.
#[test]
fn large_const_quotient_sparse_products() {
    const P62: u64 = 4_611_686_018_427_387_847;
    const P63: u64 = 9_223_372_036_854_775_783;
    // x^2 + x + 2 and x^3 + x + 3.
    struct Quadratic;
    impl ConstQuotientConfig<2> for Quadratic {
        type BaseField = Fp<P62>;
        const MODULUS: [Fp<P62>; 2] = [Fp::new(2), Fp::new(1)];
    }
    struct Cubic;
    impl ConstQuotientConfig<3> for Cubic {
        type BaseField = Fp<P62>;
        const MODULUS: [Fp<P62>; 3] = [Fp::new(3), Fp::new(1), Fp::new(0)];
    }
    // x^5 + x + 14.
    struct Quintic;
    impl ConstQuotientConfig<5> for Quintic {
        type BaseField = Fp<P63>;
        const MODULUS: [Fp<P63>; 5] = [Fp::new(14), Fp::new(1), Fp::new(0), Fp::new(0), Fp::new(0)];
    }
    assert!(Fp::<P63>::max_unreduced_additions() < 5);
    type Q = ConstQuotient<2, Quadratic>;
    // Both coordinates contribute to the fold, including across chunk boundaries.
    let limit = Q::max_unreduced_additions();
    let weights = [0, 1, limit - 1, limit, limit + 1, 2 * limit + 1];
    let inner = weights[5];
    let value = |i: usize| Q::new([Fp::new(P62 - 1 - i as u64), Fp::new(3 + 5 * i as u64)]);
    let a = SpFieldMatrix::from_coo(
        weights.len(),
        inner,
        weights
            .into_iter()
            .enumerate()
            .flat_map(|(r, w)| (0..w).map(move |k| (r, k, value(k)))),
    );
    let (ptr, cols, values) = a.as_raw_parts();
    for width in [0, 1, 2, 17] {
        let b: Vec<_> = (0..inner * width).map(value).collect();
        let mut expected = vec![Q::zero(); weights.len() * width];
        for (r, w) in weights.into_iter().enumerate() {
            for j in 0..width {
                expected[r * width + j] =
                    (0..w).fold(Q::zero(), |sum, k| sum + value(k) * b[k * width + j]);
            }
        }
        use gf2_core::reference::RowStrips;
        for strips in [RowStrips::Serial, RowStrips::Rayon, RowStrips::Automatic] {
            let mut out = vec![Q::one(); weights.len() * width];
            let ran = Q::try_simd_spmm((ptr, cols, values), &b, width, &mut out, strips);
            assert_eq!(ran, width >= 2);
            if ran {
                assert_eq!(out, expected);
            } else {
                assert!(out.iter().all(FiniteField::is_one));
            }
        }
        let rhs = FieldMatrix::from_row_major(inner, width, b.into());
        assert_eq!(a.matmat(&rhs).into_row_major().as_slice(), expected);
    }
    conformance(ConstQuotient::<2, Quadratic>::zero(), false);
    conformance(ConstQuotient::<3, Cubic>::zero(), false);
    conformance(ConstQuotient::<5, Quintic>::zero(), false);
}

#[test]
fn degree_one_binary_table_matches_generic_sparse_products() {
    use gf2_core::field::resources::ResourcePolicy;
    use gf2_core::gf2m::Gf2mField;

    let generic = Gf2mField::new(1, 0b11);
    let tabled = generic.clone().with_resources(ResourcePolicy::Prepare);
    assert_eq!(tabled.primitive_element(), Some(tabled.one()));
    for field in [&generic, &tabled] {
        let matrix = SpFieldMatrix::from_coo(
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
        let matrix =
            SpFieldMatrix::from_coo(3, weight, (0..weight).map(|i| (0, i, a)).chain([(1, 0, a)]));
        let mut x = FieldVec::from(vec![F::one(); weight]);
        let expected = a * F::new(std::array::from_fn(|i| {
            Fp::new(if i == 0 { weight as u64 } else { 0 })
        }));
        assert_forward(
            Routes::AUTOMATIC,
            &matrix,
            &x,
            &[expected, a, F::zero()],
            &F::zero(),
        );
        x.set(weight - 1, F::zero());
        assert_forward(
            Routes::AUTOMATIC,
            &matrix,
            &x,
            &[expected + a, a, F::zero()],
            &F::zero(),
        );

        if weight == 1025 {
            let rhs = FieldMatrix::new(weight, 3, F::one());
            let y = FieldMatrix::from_rows(vec![
                vec![a; 3].into(),
                vec![a; 3].into(),
                vec![F::zero(); 3].into(),
            ]);
            assert_eq!(matrix.matmat(&rhs), y);
            let transpose = SpFieldMatrix::from_coo(weight, 1, (0..weight).map(|i| (i, 0, a)));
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
    let largest_coordinate = element(&zero, u64::from(u16::MAX));
    let matrix = SpFieldMatrix::from_coo(3, 2, [(0, 0, largest_coordinate), (1, 1, F::one())]);
    let rhs = FieldVec::from(vec![F::one(), largest_coordinate]);
    assert_forward(
        LARGE,
        &matrix,
        &rhs,
        &[largest_coordinate, largest_coordinate, zero],
        &zero,
    );
    let rhs = FieldVec::from(vec![zero, F::one()]);
    assert_forward(LARGE, &matrix, &rhs, &[zero, F::one(), zero], &zero);
    // The log tables take the first generator in encoding order, and x is
    // primitive, so x^(q − 2) has log q − 2. Squaring it gives the log sum
    // 2(q − 2) ≥ q − 1, which the table matmul reduces by one period.
    let period = u64::try_from(zero.field_id().order().unwrap()).unwrap() - 1;
    for prime in [3, 5, 17, 257] {
        assert_ne!(F::indeterminate().pow(period / prime), F::one());
    }
    let largest_log = F::indeterminate().pow(period - 1);
    let square = SpFieldMatrix::from_coo(1, 1, [(0, 0, largest_log)]);
    let routes = LARGE.with_sparse_product(SparseProduct::Table);
    let product = routes.on(&square).matmul(&square);
    assert_matmul(routes, &square, &square);
    assert_eq!(product.as_raw_parts().2, &[largest_log * largest_log]);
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
    let matrix = SpFieldMatrix::from_coo(2, 2, [(0, 0, one.clone())]);
    let rhs = FieldMatrix::from_rows(vec![vec![one.clone()].into(), vec![b.clone()].into()]);
    let product = FieldMatrix::from_rows(vec![vec![one.clone()].into(), vec![a.clone()].into()]);
    assert_eq!(matrix.matmat(&rhs), product);
    let x = FieldVec::from(vec![one.clone(), b]);
    let expected = FieldVec::from(vec![one, a]);
    assert_eq!(matrix.matvec(&x), expected);
    assert_eq!(matrix.matvec_transpose(&x), expected);
}

struct Gf7D8;
impl ConstQuotientConfig<8> for Gf7D8 {
    type BaseField = Fp<7>;
    const MODULUS: [Fp<7>; 8] = {
        let mut f = [Fp::new(0); 8];
        f[0] = Fp::new(3);
        f[1] = Fp::new(1);
        f
    };
}
type Octic = ConstQuotient<8, Gf7D8>;

// For x² + 1 and p ≡ 3 mod 4, both the largest convolution digit
// and the folded bound are 2 floor(p/2)².
struct Gaussian<const P: u64>;
impl<const P: u64> ConstQuotientConfig<2> for Gaussian<P> {
    type BaseField = Fp<P>;
    const MODULUS: [Fp<P>; 2] = [Fp::new(1), Fp::new(0)];
}

fn centred_products<F: FieldIdentity>(routes: Routes, zero: F, overlap: usize) {
    let mid = zero.characteristic() / 2;
    let x = zero
        .from_prime_coords(&vec![mid; zero.extension_degree()])
        .unwrap();
    let y = -x.clone();
    let singleton = SpFieldMatrix::from_coo(1, 1, [(0, 0, x.clone())]);
    assert_matmul(routes, &singleton, &singleton);
    let a = SpFieldMatrix::from_coo(
        7,
        overlap,
        (0..overlap)
            .flat_map(|k| [(0, k, x.clone()), (5, k, x.clone()), (6, k, y.clone())])
            .chain([
                (1, 0, y.clone()),
                (3, 0, x.clone()),
                (3, 1, y.clone()),
                (4, 1, x.clone()),
            ]),
    );
    let b = SpFieldMatrix::from_coo(
        overlap,
        1025,
        (0..overlap)
            .flat_map(|k| [(k, 0, x.clone()), (k, 1024, y.clone())])
            .chain((1..=64).map(|c| (0, c, if c % 2 == 0 { x.clone() } else { y.clone() }))),
    );
    assert_matmul(routes, &a, &b);
}

#[test]
fn centred_matmul_bounds_and_cancellation() {
    fn both<const D: usize, C: ConstQuotientConfig<D>>(overlap: usize) {
        centred_products(Routes::AUTOMATIC, ConstQuotient::<D, C>::zero(), overlap);
        centred_products(
            Routes::AUTOMATIC,
            ConstQuotient::<D, C>::runtime_field()
                .unwrap()
                .element(vec![])
                .unwrap(),
            overlap,
        );
    }
    // Each 12-bit power lane reserves one reduced partial sum.
    both::<5, Gf243>(2046);
    both::<5, Gf243>(2047);
    both::<2, Gf49A>(11);
    both::<3, Gf343>(11);
    both::<8, Gf7D8>(11);
    both::<2, Gf961>(11);
    // Four maximal products fit in i32, the fifth exceeds it.
    both::<2, Gaussian<32719>>(4);
    both::<2, Gaussian<32719>>(5);
    // The signed digit needs 32 and 33 bits respectively.
    both::<2, Gaussian<65519>>(2);
    both::<2, Gaussian<65539>>(2);
}

fn centred_matmul_general_fold_capacity(routes: Routes) {
    struct Cubic127;
    impl ConstQuotientConfig<3> for Cubic127 {
        type BaseField = Fp<127>;
        const MODULUS: [Fp<127>; 3] = [Fp::new(65), Fp::new(0), Fp::new(64)];
    }

    // For x³ − 63x² − 62, the largest bound is on the x² coefficient:
    // the x⁴ term adds to x³, then the resulting x³ term adds to x².
    let fold_bound = (3 + 63 * (2 + 63)) * 63 * 63;
    let capacity = i32::MAX as usize / fold_bound;
    for overlap in [capacity, capacity + 1] {
        centred_products(routes, ConstQuotient::<3, Cubic127>::zero(), overlap);
        centred_products(
            routes,
            ConstQuotient::<3, Cubic127>::runtime_field()
                .unwrap()
                .element(vec![])
                .unwrap(),
            overlap,
        );
    }
}

#[test]
fn packed_convolution_sparse_products() {
    conformance(Octic::zero(), false);
    // A runtime quotient has the same polynomial semantics and checks operand identities.
    let small = ConstQuotient::<5, Gf243>::one();
    let a = SpFieldMatrix::from_coo(1, 1, [(0, 0, small)]);
    assert_eq!(a.matvec(&vec![small].into()).as_slice(), &[small]);
    assert_eq!(a.product_packing(), (SparseProductPacking::PackedPowers, 2));
    let field = Octic::runtime_field().unwrap();
    let x = field.element(vec![Fp::new(2), Fp::new(3)]).unwrap();
    let a = SpFieldMatrix::from_coo(1, 1, [(0, 0, x.clone())]);
    assert_eq!(
        a.matvec(&vec![x.clone()].into()).as_slice(),
        &[x.clone() * x]
    );
    assert_eq!(a.product_packing(), (SparseProductPacking::Convolution, 16));
    // Substituting −x gives a different irreducible presentation of the same order.
    let mut modulus = Gf7D8::MODULUS.to_vec();
    modulus[1] = -modulus[1];
    modulus.push(Fp::one());
    let other = QuotientField::new(Fp::zero(), FieldPoly::new(modulus)).unwrap();
    let x = field.element(vec![Fp::new(1), Fp::new(2)]).unwrap();
    let a = SpFieldMatrix::from_coo(1, 2, [(0, 0, x.clone())]);
    let unused = other.element(vec![Fp::new(1)]).unwrap();
    let product = x.clone() * &x;
    let b = SpFieldMatrix::from_coo(2, 1, [(0, 0, x.clone()), (1, 0, unused.clone())]);
    assert_matmul(Routes::AUTOMATIC, &a, &b);
    let rhs: FieldVec<_> = vec![x.clone(), unused.clone()].into();
    assert_eq!(a.matvec(&rhs).as_slice(), std::slice::from_ref(&product));
    let mut rhs = FieldMatrix::from_rows(vec![
        vec![x.clone(), x.zero_like()].into(),
        vec![unused.clone(), unused].into(),
    ]);
    assert_eq!(a.matmat(&rhs).row(0), &[product.clone(), x.zero_like()]);
    rhs.row_mut(0).swap(0, 1);
    assert_eq!(a.matmat(&rhs).row(0), &[x.zero_like(), product]);
    let identity = FieldMatrix::<Octic>::identity(64);
    use gf2_core::field::panel_gemm::{
        last_panel_observation, reset_panel_observation, PanelRoute,
    };
    reset_panel_observation();
    assert_eq!(
        gf2_core::field::matrix::gemm(&identity, &identity),
        identity
    );
    assert!(matches!(
        last_panel_observation(),
        Some(PanelRoute::Panels { .. })
    ));
}

#[test]
fn sparse_convolution_row_bound_and_concurrent_first_products() {
    // At base 7 and half length 4 the middle product contributes at most 576 per digit.
    let chunk = usize::from(u16::MAX) / (4 * 4 * 6 * 6);
    let largest = Octic::new([Fp::new(6); 8]);
    let square = largest * largest;
    for (weights, route) in [
        ([chunk, 0], SparseProductPacking::Convolution),
        ([chunk + 1, 0], SparseProductPacking::Native),
        ([chunk, chunk + 1], SparseProductPacking::MixedConvolution),
    ] {
        let cols = chunk + 1;
        let a = SpFieldMatrix::from_coo(
            2,
            cols,
            weights
                .into_iter()
                .enumerate()
                .flat_map(|(r, w)| (0..w).map(move |c| (r, c, largest))),
        );
        let expected = weights.map(|w| (0..w).fold(Octic::zero(), |sum, _| sum + square));
        let barrier = std::sync::Barrier::new(4);
        std::thread::scope(|s| {
            for i in 0..4 {
                let (a, barrier) = (&a, &barrier);
                s.spawn(move || {
                    barrier.wait();
                    if i % 2 == 0 {
                        assert_eq!(a.matvec(&vec![largest; cols].into()).as_slice(), &expected);
                    } else {
                        let rhs = FieldMatrix::new(cols, 2, largest);
                        assert_eq!(
                            a.matmat(&rhs),
                            FieldMatrix::from_rows(expected.map(|v| vec![v; 2].into()).into())
                        );
                    }
                });
            }
        });
        let mut rhs = FieldMatrix::new(cols, 2, largest);
        for r in 0..cols {
            rhs.set(r, 0, Octic::zero());
        }
        let changed = a.matmat(&rhs);
        for (r, value) in expected.into_iter().enumerate() {
            assert_eq!(changed.row(r), &[Octic::zero(), value]);
        }
        let bytes = if route == SparseProductPacking::Native {
            0
        } else {
            16 * a.nnz()
        };
        assert_eq!(a.product_packing(), (route, bytes));
    }
}

#[cfg(feature = "parallel")]
#[test]
fn sparse_convolution_in_local_worker_pools() {
    for threads in [1, 2, 4] {
        rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()
            .unwrap()
            .install(|| conformance(Octic::zero(), false));
    }
}

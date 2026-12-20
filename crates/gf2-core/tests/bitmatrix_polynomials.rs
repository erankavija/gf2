#![deny(unsafe_code)]

use gf2_core::field::matrix::FieldMatrix;
use gf2_core::field::FieldPoly;
use gf2_core::gfp::Fp;
use gf2_core::{BitMatrix, BitPoly};

#[path = "support/carrier_families.rs"]
mod carriers;
use carriers::{companion, random, ORDERS};

fn pack(matrix: &FieldMatrix<Fp<2>>) -> BitMatrix {
    let mut packed = BitMatrix::zeros(matrix.rows(), matrix.cols());
    for r in 0..matrix.rows() {
        for c in 0..matrix.cols() {
            packed.set(r, c, matrix.get(r, c).value() == 1);
        }
    }
    packed
}

fn pack_polynomial(poly: FieldPoly<Fp<2>>) -> BitPoly {
    let exponents: Vec<_> = poly
        .iter()
        .enumerate()
        .filter_map(|(i, coefficient)| (coefficient.value() == 1).then_some(i))
        .collect();
    BitPoly::from_exponents(&exponents)
}

#[test]
fn packed_polynomials_match_field_matrix() {
    let zero = Fp::<2>::new(0);
    let binary = |seed| Fp::<2>::new(seed & 1);
    for n in ORDERS {
        let mut nilpotent = FieldMatrix::zeros(n, n);
        for i in 1..n {
            nilpotent.set(i - 1, i, Fp::new(1));
        }
        let companion = companion(n, &zero, &binary);
        let matrices = [
            ("identity", FieldMatrix::identity(n)),
            ("zero", FieldMatrix::zeros(n, n)),
            ("nilpotent", nilpotent),
            ("transposed companion", companion.transpose()),
            ("companion", companion),
            ("seeded random", random(n, 7, &zero, &binary)),
        ];
        for (family, reference) in matrices {
            let packed = pack(&reference);
            assert_eq!(
                packed.charpoly(),
                pack_polynomial(reference.charpoly()),
                "characteristic polynomial, order {n}, {family}"
            );
            assert_eq!(
                packed.minpoly(),
                pack_polynomial(reference.minpoly()),
                "minimal polynomial, order {n}, {family}"
            );
        }
    }
}

#[test]
fn coupling_joins_two_nilpotent_chains() {
    let mut matrix = BitMatrix::zeros(65, 65);
    for i in (0..31).chain(32..64) {
        matrix.set(i + 1, i, true);
    }
    let characteristic = BitPoly::from_exponents(&[65]);
    assert_eq!(matrix.charpoly(), characteristic);
    assert_eq!(matrix.minpoly(), BitPoly::from_exponents(&[33]));

    // Continue the second chain into the first, which starts at index zero.
    matrix.set(0, 64, true);
    for matrix in [matrix.transpose(), matrix] {
        assert_eq!(matrix.charpoly(), characteristic);
        assert_eq!(matrix.minpoly(), characteristic);
    }
}

#[test]
fn empty_square_has_unit_polynomials() {
    let matrix = BitMatrix::zeros(0, 0);
    let one = BitPoly::from_exponents(&[0]);
    assert_eq!(matrix.charpoly(), one);
    assert_eq!(matrix.minpoly(), one);
}

#[test]
#[should_panic(expected = "square")]
fn characteristic_polynomial_rejects_rectangular_matrix() {
    let _ = BitMatrix::zeros(0, 1).charpoly();
}

#[test]
#[should_panic(expected = "square")]
fn minimal_polynomial_rejects_rectangular_matrix() {
    let _ = BitMatrix::zeros(1, 0).minpoly();
}

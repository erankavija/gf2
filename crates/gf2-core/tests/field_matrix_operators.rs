//! `FieldMatrix` operators `&a * &x`, `+=`, `-=` and `*=` against `matvec`
//! and element-wise references over a word-sized prime field and GF(2^8).

use gf2_core::field::matrix::FieldMatrix;
use gf2_core::field::{ConstField, FieldVec};
use gf2_core::gf2m::{Gf256, Poly11d};
use gf2_core::gfp::Fp;

const SHAPES: [(usize, usize); 7] = [(0, 0), (0, 3), (3, 0), (1, 1), (5, 7), (64, 65), (65, 64)];

fn matrix<F: ConstField>(
    rows: usize,
    cols: usize,
    seed: u64,
    element: impl Fn(u64) -> F,
) -> FieldMatrix<F> {
    let data: FieldVec<F> = (0..(rows * cols) as u64)
        .map(|i| element((i * 2654435761 + seed * 40503) >> 3))
        .collect();
    FieldMatrix::from_row_major(rows, cols, data)
}

fn element_wise<F: ConstField>(
    a: &FieldMatrix<F>,
    b: &FieldMatrix<F>,
    op: impl Fn(F, F) -> F,
) -> FieldMatrix<F> {
    let mut out = FieldMatrix::zeros(a.rows(), a.cols());
    for r in 0..a.rows() {
        for c in 0..a.cols() {
            out.set(r, c, op(a.get(r, c), b.get(r, c)));
        }
    }
    out
}

fn check_operators<F: ConstField>(element: impl Fn(u64) -> F + Copy) {
    for (rows, cols) in SHAPES {
        let a = matrix(rows, cols, 1, element);
        let b = matrix(rows, cols, 2, element);

        let x: FieldVec<F> = (0..cols as u64).map(|i| element(i * 31 + 7)).collect();
        assert_eq!(&a * &x, a.matvec(&x), "&a * &x at {rows}×{cols}");

        let mut sum = a.clone();
        sum += &b;
        assert_eq!(
            sum,
            element_wise(&a, &b, |p, q| p + q),
            "+= at {rows}×{cols}"
        );

        let mut difference = a.clone();
        difference -= &b;
        assert_eq!(
            difference,
            element_wise(&a, &b, |p, q| p - q),
            "-= at {rows}×{cols}"
        );

        let factor = element(0x5b);
        let mut scaled = a.clone();
        scaled *= factor;
        assert_eq!(
            scaled,
            element_wise(&a, &a, |p, _| p * factor),
            "*= at {rows}×{cols}"
        );
    }
}

#[test]
fn operators_match_references_over_a_word_prime_field() {
    check_operators(Fp::<251>::new);
}

#[test]
fn operators_match_references_over_gf256() {
    check_operators(|v| Gf256::<Poly11d>::new(v as u8));
}

#[test]
#[should_panic(expected = "shape")]
fn add_assign_panics_on_shape_mismatch() {
    let mut a = FieldMatrix::<Fp<251>>::zeros(2, 3);
    a += &FieldMatrix::zeros(3, 2);
}

#[test]
#[should_panic(expected = "shape")]
fn sub_assign_panics_on_shape_mismatch() {
    let mut a = FieldMatrix::<Fp<251>>::zeros(2, 3);
    a -= &FieldMatrix::zeros(2, 4);
}

#[test]
#[should_panic(expected = "x.len()")]
fn mul_operator_panics_on_length_mismatch() {
    let a = FieldMatrix::<Fp<251>>::zeros(2, 3);
    let _ = &a * &FieldVec::<Fp<251>>::zeros(4);
}

#[test]
fn external_matrix_leaf_uses_the_default_visitor() {
    use gf2_core::field::expr::{Evaluate, Scale};
    use gf2_core::field::resources::ResourcePolicy;
    use gf2_core::field::FiniteField;
    use gf2_core::gf2m::Gf2mField;
    use gf2_core::matrix_like::MatrixLike;
    use std::cell::Cell;

    struct Leaf<F: FiniteField>(FieldMatrix<F>, Cell<usize>);
    impl<F: FiniteField> MatrixLike<F> for Leaf<F> {
        type Owned = FieldMatrix<F>;
        fn rows(&self) -> usize {
            self.0.rows()
        }
        fn cols(&self) -> usize {
            self.0.cols()
        }
        fn get(&self, r: usize, c: usize) -> F {
            self.1.set(self.1.get() + 1);
            MatrixLike::get(&self.0, r, c)
        }
        fn transpose(&self) -> Self::Owned {
            self.0.transpose()
        }
    }

    let field = Gf2mField::gf256();
    let prohibit = field.clone().with_resources(ResourcePolicy::Prohibit);
    let mut values = FieldMatrix::new(1, 2, field.element(3));
    values.set(0, 1, prohibit.element(3));
    let leaf = Leaf(values, Cell::new(0));
    let mut out = FieldMatrix::new(1, 2, field.zero());
    Scale(field.element(2), &leaf).evaluate_into(&mut out);
    assert_eq!(out, FieldMatrix::new(1, 2, field.element(6)));
    assert_eq!(
        MatrixLike::get(&out, 0, 0).resource_policy(),
        ResourcePolicy::Prohibit
    );
    assert_eq!(leaf.1.get(), 4);

    let leaf = Leaf(FieldMatrix::new(1, 2, Fp::<7>::new(3)), Cell::new(0));
    let out: FieldMatrix<_> = Scale(Fp::<7>::new(2), &leaf).into();
    assert_eq!(out, FieldMatrix::new(1, 2, Fp::<7>::new(6)));
    assert_eq!(leaf.1.get(), 2);
}

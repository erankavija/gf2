//! Shared dense elimination checks for packed GF(2) and generic field matrices.

use std::fmt::Debug;

use gf2_core::alg::m4rm;
use gf2_core::bench_seed::{field_matrix_from_seed, field_matrix_with_rank_from_seed};
use gf2_core::field::matrix::{gemm, FieldMatrix};
use gf2_core::field::{ConstField, FieldIdentity, FieldVec};
use gf2_core::gf2m::{Gf256, Poly11d};
use gf2_core::gfp::Fp;
use gf2_core::matrix::BitMatrix;
use gf2_core::{BitVec, PivotOrder, Rref};

type Prime = Fp<2_147_483_647>;
type BinaryExtension = Gf256<Poly11d>;

trait EliminationUnderTest {
    type Matrix: Debug + PartialEq;
    type Vector: Debug + PartialEq;
    type Element: Debug + PartialEq;

    fn zero() -> Self::Element;
    fn one() -> Self::Element;
    fn from_fn(
        rows: usize,
        cols: usize,
        entry: impl FnMut(usize, usize) -> Self::Element,
    ) -> Self::Matrix;
    fn shape(a: &Self::Matrix) -> (usize, usize);
    fn entry(a: &Self::Matrix, row: usize, col: usize) -> Self::Element;
    fn vector_entry(v: &Self::Vector, col: usize) -> Self::Element;
    fn zero_vector(len: usize) -> Self::Vector;
    fn random_vector(len: usize, seed: u64) -> Self::Vector;
    fn random_dense(rows: usize, cols: usize, seed: u64) -> Self::Matrix;
    fn with_rank(rows: usize, cols: usize, rank: usize, seed: u64) -> Self::Matrix;
    fn identity(order: usize) -> Self::Matrix;
    fn transpose(a: &Self::Matrix) -> Self::Matrix;
    fn matmul(a: &Self::Matrix, b: &Self::Matrix) -> Self::Matrix;
    fn matvec(a: &Self::Matrix, x: &Self::Vector) -> Self::Vector;
    fn rank(a: &Self::Matrix) -> usize;
    fn rref(a: &Self::Matrix) -> (Self::Matrix, usize);
    fn rref_with_metadata(a: &Self::Matrix) -> Rref<Self::Matrix>;
    fn inv(a: &Self::Matrix) -> Option<Self::Matrix>;
    fn solve(a: &Self::Matrix, b: &Self::Vector) -> Option<Self::Vector>;
    fn nullspace(a: &Self::Matrix) -> Vec<Self::Vector>;
}

impl EliminationUnderTest for BitMatrix {
    type Matrix = Self;
    type Vector = BitVec;
    type Element = bool;

    fn zero() -> bool {
        false
    }

    fn one() -> bool {
        true
    }

    fn from_fn(rows: usize, cols: usize, mut entry: impl FnMut(usize, usize) -> bool) -> Self {
        let mut a = Self::zeros(rows, cols);
        for row in 0..rows {
            for col in 0..cols {
                a.set(row, col, entry(row, col));
            }
        }
        a
    }

    fn shape(a: &Self) -> (usize, usize) {
        (a.rows(), a.cols())
    }

    fn entry(a: &Self, row: usize, col: usize) -> bool {
        a.get(row, col)
    }

    fn vector_entry(v: &BitVec, col: usize) -> bool {
        v.get(col)
    }

    fn zero_vector(len: usize) -> BitVec {
        BitVec::zeros(len)
    }

    fn random_vector(len: usize, seed: u64) -> BitVec {
        BitVec::random_seeded(len, seed)
    }

    fn random_dense(rows: usize, cols: usize, seed: u64) -> Self {
        Self::random_seeded(rows, cols, seed)
    }

    fn with_rank(rows: usize, cols: usize, rank: usize, seed: u64) -> Self {
        let a = field_matrix_with_rank_from_seed(&Fp::<2>::zero(), rows, cols, rank, seed);
        Self::from_fn(rows, cols, |row, col| a.get(row, col).value() != 0)
    }

    fn identity(order: usize) -> Self {
        Self::identity(order)
    }

    fn transpose(a: &Self) -> Self {
        a.transpose()
    }

    fn matmul(a: &Self, b: &Self) -> Self {
        m4rm::multiply(a, b)
    }

    fn matvec(a: &Self, x: &BitVec) -> BitVec {
        a.matvec(x)
    }

    fn rank(a: &Self) -> usize {
        a.rank()
    }

    fn rref(a: &Self) -> (Self, usize) {
        a.rref()
    }

    fn rref_with_metadata(a: &Self) -> Rref<Self> {
        a.rref_with_metadata()
    }

    fn inv(a: &Self) -> Option<Self> {
        a.inv()
    }

    fn solve(a: &Self, b: &BitVec) -> Option<BitVec> {
        a.solve(b)
    }

    fn nullspace(a: &Self) -> Vec<BitVec> {
        a.nullspace()
    }
}

impl<F: ConstField + FieldIdentity> EliminationUnderTest for FieldMatrix<F> {
    type Matrix = Self;
    type Vector = FieldVec<F>;
    type Element = F;

    fn zero() -> F {
        F::zero()
    }

    fn one() -> F {
        F::one()
    }

    fn from_fn(rows: usize, cols: usize, mut entry: impl FnMut(usize, usize) -> F) -> Self {
        let cells = (0..rows * cols).map(|i| entry(i / cols, i % cols));
        Self::from_row_major(rows, cols, cells.collect())
    }

    fn shape(a: &Self) -> (usize, usize) {
        a.shape()
    }

    fn entry(a: &Self, row: usize, col: usize) -> F {
        a.get(row, col)
    }

    fn vector_entry(v: &FieldVec<F>, col: usize) -> F {
        *v.get(col)
    }

    fn zero_vector(len: usize) -> FieldVec<F> {
        FieldVec::zeros(len)
    }

    fn random_vector(len: usize, seed: u64) -> FieldVec<F> {
        Self::random_dense(1, len, seed).into_row_major()
    }

    fn random_dense(rows: usize, cols: usize, seed: u64) -> Self {
        field_matrix_from_seed(&F::zero(), rows, cols, seed)
    }

    fn with_rank(rows: usize, cols: usize, rank: usize, seed: u64) -> Self {
        field_matrix_with_rank_from_seed(&F::zero(), rows, cols, rank, seed)
    }

    fn identity(order: usize) -> Self {
        Self::identity(order)
    }

    fn transpose(a: &Self) -> Self {
        a.transpose()
    }

    fn matmul(a: &Self, b: &Self) -> Self {
        gemm(a, b)
    }

    fn matvec(a: &Self, x: &FieldVec<F>) -> FieldVec<F> {
        a.matvec(x)
    }

    fn rank(a: &Self) -> usize {
        a.rank()
    }

    fn rref(a: &Self) -> (Self, usize) {
        a.rref()
    }

    fn rref_with_metadata(a: &Self) -> Rref<Self> {
        a.rref_with_metadata()
    }

    fn inv(a: &Self) -> Option<Self> {
        a.inv()
    }

    fn solve(a: &Self, b: &FieldVec<F>) -> Option<FieldVec<F>> {
        a.solve(b)
    }

    fn nullspace(a: &Self) -> Vec<FieldVec<F>> {
        a.nullspace()
    }
}

fn for_each_matrix<T: EliminationUnderTest>(
    order: usize,
    mut check: impl FnMut(&T::Matrix, Option<usize>),
) {
    for (rows, cols) in [(order, order), (order, order + 1), (order + 1, order)] {
        let full = rows.min(cols);
        check(&T::random_dense(rows, cols, 207), None);
        check(&T::with_rank(rows, cols, 0, 953), Some(0));
        if full > 0 {
            check(&T::with_rank(rows, cols, full, 953), Some(full));
        }
        if full > 1 {
            // Lead with a zero row and column to require row swaps and a free column before the pivots.
            let rank = full / 2;
            let interior = T::with_rank(rows - 1, cols - 1, rank, 167);
            let a = T::from_fn(rows, cols, |row, col| {
                if row == 0 || col == 0 {
                    T::zero()
                } else {
                    T::entry(&interior, row - 1, col - 1)
                }
            });
            check(&a, Some(rank));
        }
    }
}

fn rank<T: EliminationUnderTest>(order: usize) {
    for_each_matrix::<T>(order, |a, expected| {
        let (rows, cols) = T::shape(a);
        let case = format!("{rows}×{cols}, prescribed rank {expected:?}");
        let rank = T::rank(a);
        if let Some(expected) = expected {
            assert_eq!(rank, expected, "constructed rank for {case}");
        }
        let reduced = T::rref_with_metadata(a);
        assert_eq!(rank, reduced.rank, "RREF rank for {case}");
        assert_eq!(rank, reduced.pivot_cols.len(), "pivot count for {case}");
        assert_eq!(rank, T::rank(&T::transpose(a)), "transpose rank for {case}");
    });
}

fn echelon<T: EliminationUnderTest>(order: usize) {
    for_each_matrix::<T>(order, |a, expected| {
        let (rows, cols) = T::shape(a);
        let case = format!("{rows}×{cols}, prescribed rank {expected:?}");
        let Rref {
            matrix: reduced,
            rank,
            pivot_cols: pivots,
            ..
        } = T::rref_with_metadata(a);
        let plain = T::rref(a);
        assert_eq!(
            (&plain.0, plain.1),
            (&reduced, rank),
            "default RREF for {case}"
        );
        assert_eq!(T::shape(&reduced), (rows, cols), "RREF shape for {case}");
        assert!(rank <= rows.min(cols), "RREF rank bound for {case}");
        assert_eq!(pivots.len(), rank, "pivot count for {case}");
        assert!(pivots.windows(2).all(|p| p[0] < p[1]), "pivots for {case}");
        for (row, &pivot) in pivots.iter().enumerate() {
            assert!(pivot < cols, "pivot column {pivot} for {case}");
            assert_eq!(T::entry(&reduced, row, pivot), T::one(), "pivot for {case}");
            for col in 0..pivot {
                assert_eq!(
                    T::entry(&reduced, row, col),
                    T::zero(),
                    "leading entry for {case}"
                );
            }
            for other in (0..rows).filter(|&other| other != row) {
                assert_eq!(
                    T::entry(&reduced, other, pivot),
                    T::zero(),
                    "pivot column for {case}"
                );
            }
        }
        for row in rank..rows {
            for col in 0..cols {
                assert_eq!(
                    T::entry(&reduced, row, col),
                    T::zero(),
                    "zero row for {case}"
                );
            }
        }

        let again = T::rref_with_metadata(&reduced);
        assert_eq!(
            (&again.matrix, again.rank, again.pivot_cols),
            (&reduced, rank, pivots),
            "idempotence for {case}"
        );
        let stacked = T::from_fn(2 * rows, cols, |row, col| {
            if row < rows {
                T::entry(a, row, col)
            } else {
                T::entry(&reduced, row - rows, col)
            }
        });
        assert_eq!(rank, T::rank(a), "row-space dimension for {case}");
        assert_eq!(
            T::rank(&stacked),
            rank,
            "stacked row-space dimension for {case}"
        );
    });
}

/// Output row `i` comes from input row `row_perm[i]`: for every `k ≤ rank`,
/// input rows `row_perm[..k]` restricted to columns `pivot_cols[..k]` form a
/// nonsingular `k × k` matrix, so input rows `row_perm[..rank]` span the row
/// space. A rank-zero result carries the identity.
fn row_permutation<T: EliminationUnderTest>(order: usize) {
    for_each_matrix::<T>(order, |a, expected| {
        let (rows, cols) = T::shape(a);
        let case = format!("{rows}×{cols}, prescribed rank {expected:?}");
        let reduced = T::rref_with_metadata(a);
        let perm = reduced.row_perm.indices();
        let mut sorted = perm.to_vec();
        sorted.sort_unstable();
        assert_eq!(
            sorted,
            (0..rows).collect::<Vec<_>>(),
            "permutation for {case}"
        );
        if reduced.rank == 0 {
            assert_eq!(perm, sorted, "rank-zero identity for {case}");
        }
        for k in 1..=reduced.rank {
            let leading = T::from_fn(k, k, |row, col| {
                T::entry(a, perm[row], reduced.pivot_cols[col])
            });
            assert_eq!(T::rank(&leading), k, "leading {k}×{k} block for {case}");
        }
    });
}

fn inverse<T: EliminationUnderTest>(order: usize) {
    let a = T::with_rank(order, order, order, 881);
    let inv = T::inv(&a).expect("every full-rank matrix, including 0×0, has an inverse");
    let identity = T::identity(order);
    assert_eq!(T::matmul(&a, &inv), identity, "right inverse");
    assert_eq!(T::matmul(&inv, &a), identity, "left inverse");

    if order > 0 {
        let singular = T::with_rank(order, order, order - 1, 881);
        assert!(
            T::inv(&singular).is_none(),
            "singular matrix has no inverse"
        );
    }
}

fn solve<T: EliminationUnderTest>(order: usize) {
    let a = T::with_rank(order, order, order, 768);
    let x = T::random_vector(order, 301);
    let b = T::matvec(&a, &x);

    if order > 0 {
        let singular = T::with_rank(order, order, order - 1, 768);
        let compatible = T::matvec(&singular, &x);
        assert!(
            T::solve(&singular, &compatible).is_none(),
            "singular system has no unique solution"
        );
    }

    assert_eq!(T::solve(&a, &b), Some(x), "recover the original vector");
}

fn nullspace<T: EliminationUnderTest>(order: usize) {
    for_each_matrix::<T>(order, |a, expected| {
        let (rows, cols) = T::shape(a);
        let case = format!("{rows}×{cols}, prescribed rank {expected:?}");
        let basis = T::nullspace(a);
        let rank = expected.unwrap_or_else(|| T::rank(a));
        assert_eq!(basis.len(), cols - rank, "nullity for {case}");
        let zero = T::zero_vector(rows);
        for v in &basis {
            assert_eq!(T::matvec(a, v), zero, "kernel membership for {case}");
        }
        let basis_rows = T::from_fn(basis.len(), cols, |row, col| {
            T::vector_entry(&basis[row], col)
        });
        assert_eq!(
            T::rank(&basis_rows),
            basis.len(),
            "basis independence for {case}"
        );
    });
}

macro_rules! conformance {
    ($name:ident, $matrix:ty) => {
        mod $name {
            use super::*;

            conformance!($matrix; rank, echelon, row_permutation, inverse, solve, nullspace);
        }
    };
    ($matrix:ty; $($check:ident),+ $(,)?) => {
        $(mod $check {
            use super::*;

            conformance!($matrix, $check; order_0 = 0, order_1 = 1, order_63 = 63, order_64 = 64, order_65 = 65);
        })+
    };
    ($matrix:ty, $check:ident; $($name:ident = $order:literal),+ $(,)?) => {
        $(#[test]
        fn $name() {
            super::super::$check::<$matrix>($order);
        })+
    };
}

conformance!(bit_matrix, BitMatrix);
conformance!(prime_field_matrix, FieldMatrix<Prime>);
conformance!(binary_extension_field_matrix, FieldMatrix<BinaryExtension>);

#[test]
fn right_to_left_echelon() {
    for order in [0, 1, 63, 64, 65] {
        for_each_matrix::<BitMatrix>(order, |a, _| {
            let result = a.rref_with_order(PivotOrder::RightToLeft);
            assert_eq!(result.rank, a.rank());
            assert_eq!(result.rank, result.pivot_cols.len());
            assert!(result.pivot_cols.windows(2).all(|p| p[0] < p[1]));
            for row in 0..a.rows() {
                let last = (0..a.cols()).rfind(|&col| result.matrix.get(row, col));
                assert_eq!(last, result.pivot_cols.get(row).copied());
                for (other, &pivot) in result.pivot_cols.iter().enumerate() {
                    assert_eq!(result.matrix.get(row, pivot), row == other);
                }
            }
        });
    }
}

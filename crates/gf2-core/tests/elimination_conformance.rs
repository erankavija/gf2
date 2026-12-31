//! Shared dense elimination checks for packed GF(2) and generic field matrices.

use std::fmt::Debug;
use std::panic::{catch_unwind, AssertUnwindSafe};

use gf2_core::alg::m4rm;
use gf2_core::bench_seed::{field_matrix_from_seed, field_matrix_with_rank_from_seed};
use gf2_core::field::matrix::{gemm, FieldMatrix};
use gf2_core::field::{ConstField, FieldIdentity, FieldVec};
use gf2_core::gf2m::{Gf256, Gf2mElement, Gf2mField, Poly11d};
use gf2_core::gfp::Fp;
use gf2_core::matrix::BitMatrix;
use gf2_core::{BitVec, PivotOrder, Rref};

#[path = "support/carrier_families.rs"]
mod carriers;

type Tower = carriers::Gf49Tower;
type Quotient = gf2_core::gfpn::ConstQuotient<2, carriers::Gf961>;
type Prime = Fp<2_147_483_647>;
type BinaryExtension = Gf256<Poly11d>;

trait EliminationUnderTest {
    type Matrix: Debug + PartialEq;
    type Vector: Debug + PartialEq;
    type Element: Debug + PartialEq;

    fn zero(&self) -> Self::Element;
    fn one(&self) -> Self::Element;
    fn from_fn(
        rows: usize,
        cols: usize,
        entry: impl FnMut(usize, usize) -> Self::Element,
    ) -> Self::Matrix;
    fn shape(a: &Self::Matrix) -> (usize, usize);
    fn entry(a: &Self::Matrix, row: usize, col: usize) -> Self::Element;
    fn vector_entry(v: &Self::Vector, col: usize) -> Self::Element;
    fn zero_vector(&self, len: usize) -> Self::Vector;
    fn random_vector(&self, len: usize, seed: u64) -> Self::Vector;
    fn random_dense(&self, rows: usize, cols: usize, seed: u64) -> Self::Matrix;
    fn with_rank(&self, rows: usize, cols: usize, rank: usize, seed: u64) -> Self::Matrix;
    fn identity(&self, order: usize) -> Self::Matrix;
    fn transpose(a: &Self::Matrix) -> Self::Matrix;
    fn matmul(a: &Self::Matrix, b: &Self::Matrix) -> Self::Matrix;
    fn matvec(a: &Self::Matrix, x: &Self::Vector) -> Self::Vector;
    fn rank(a: &Self::Matrix) -> usize;
    fn rref(a: &Self::Matrix) -> (Self::Matrix, usize);
    fn rref_with_metadata(a: &Self::Matrix) -> Rref<Self::Matrix>;
    fn inv(a: &Self::Matrix) -> Option<Self::Matrix>;
    fn solve(a: &Self::Matrix, b: &Self::Vector) -> Option<Self::Vector>;
    fn has_nullspace_witness(a: &Self::Matrix) -> bool;
    fn nullspace(a: &Self::Matrix) -> Vec<Self::Vector>;
}

struct BitFixture;

impl EliminationUnderTest for BitFixture {
    type Matrix = BitMatrix;
    type Vector = BitVec;
    type Element = bool;

    fn zero(&self) -> bool {
        false
    }

    fn one(&self) -> bool {
        true
    }

    fn from_fn(
        rows: usize,
        cols: usize,
        mut entry: impl FnMut(usize, usize) -> bool,
    ) -> Self::Matrix {
        let mut a = BitMatrix::zeros(rows, cols);
        for row in 0..rows {
            for col in 0..cols {
                a.set(row, col, entry(row, col));
            }
        }
        a
    }

    fn shape(a: &Self::Matrix) -> (usize, usize) {
        (a.rows(), a.cols())
    }

    fn entry(a: &Self::Matrix, row: usize, col: usize) -> bool {
        a.get(row, col)
    }

    fn vector_entry(v: &BitVec, col: usize) -> bool {
        v.get(col)
    }

    fn zero_vector(&self, len: usize) -> BitVec {
        BitVec::zeros(len)
    }

    fn random_vector(&self, len: usize, seed: u64) -> BitVec {
        BitVec::random_seeded(len, seed)
    }

    fn random_dense(&self, rows: usize, cols: usize, seed: u64) -> Self::Matrix {
        BitMatrix::random_seeded(rows, cols, seed)
    }

    fn with_rank(&self, rows: usize, cols: usize, rank: usize, seed: u64) -> Self::Matrix {
        let a = field_matrix_with_rank_from_seed(&Fp::<2>::zero(), rows, cols, rank, seed);
        Self::from_fn(rows, cols, |row, col| a.get(row, col).value() != 0)
    }

    fn identity(&self, order: usize) -> Self::Matrix {
        BitMatrix::identity(order)
    }

    fn transpose(a: &Self::Matrix) -> Self::Matrix {
        a.transpose()
    }

    fn matmul(a: &Self::Matrix, b: &Self::Matrix) -> Self::Matrix {
        m4rm::multiply(a, b)
    }

    fn matvec(a: &Self::Matrix, x: &BitVec) -> BitVec {
        a.matvec(x)
    }

    fn rank(a: &Self::Matrix) -> usize {
        a.rank()
    }

    fn rref(a: &Self::Matrix) -> (Self::Matrix, usize) {
        a.rref()
    }

    fn rref_with_metadata(a: &Self::Matrix) -> Rref<Self::Matrix> {
        a.rref_with_metadata()
    }

    fn inv(a: &Self::Matrix) -> Option<Self::Matrix> {
        a.inv()
    }

    fn solve(a: &Self::Matrix, b: &BitVec) -> Option<BitVec> {
        a.solve(b)
    }

    fn has_nullspace_witness(_: &Self::Matrix) -> bool {
        true
    }

    fn nullspace(a: &Self::Matrix) -> Vec<BitVec> {
        a.nullspace()
    }
}

struct FieldFixture<F>(F);

impl<F: FieldIdentity> EliminationUnderTest for FieldFixture<F> {
    type Matrix = FieldMatrix<F>;
    type Vector = FieldVec<F>;
    type Element = F;

    fn zero(&self) -> F {
        self.0.zero_like()
    }

    fn one(&self) -> F {
        self.0.one_like()
    }

    fn from_fn(rows: usize, cols: usize, mut entry: impl FnMut(usize, usize) -> F) -> Self::Matrix {
        let cells = (0..rows * cols).map(|i| entry(i / cols, i % cols));
        FieldMatrix::from_row_major(rows, cols, cells.collect())
    }

    fn shape(a: &Self::Matrix) -> (usize, usize) {
        a.shape()
    }

    fn entry(a: &Self::Matrix, row: usize, col: usize) -> F {
        a.get(row, col)
    }

    fn vector_entry(v: &FieldVec<F>, col: usize) -> F {
        v.get(col).clone()
    }

    fn zero_vector(&self, len: usize) -> FieldVec<F> {
        FieldVec::zeros_from(len, &self.0)
    }

    fn random_vector(&self, len: usize, seed: u64) -> FieldVec<F> {
        self.random_dense(1, len, seed).into_row_major()
    }

    fn random_dense(&self, rows: usize, cols: usize, seed: u64) -> Self::Matrix {
        field_matrix_from_seed(&self.0, rows, cols, seed)
    }

    fn with_rank(&self, rows: usize, cols: usize, rank: usize, seed: u64) -> Self::Matrix {
        field_matrix_with_rank_from_seed(&self.0, rows, cols, rank, seed)
    }

    fn identity(&self, order: usize) -> Self::Matrix {
        Self::from_fn(order, order, |row, col| {
            if row == col {
                self.one()
            } else {
                self.zero()
            }
        })
    }

    fn transpose(a: &Self::Matrix) -> Self::Matrix {
        a.transpose()
    }

    fn matmul(a: &Self::Matrix, b: &Self::Matrix) -> Self::Matrix {
        gemm(a, b)
    }

    fn matvec(a: &Self::Matrix, x: &FieldVec<F>) -> FieldVec<F> {
        a.matvec(x)
    }

    fn rank(a: &Self::Matrix) -> usize {
        a.rank()
    }

    fn rref(a: &Self::Matrix) -> (Self::Matrix, usize) {
        a.rref()
    }

    fn rref_with_metadata(a: &Self::Matrix) -> Rref<Self::Matrix> {
        a.rref_with_metadata()
    }

    fn inv(a: &Self::Matrix) -> Option<Self::Matrix> {
        a.inv()
    }

    fn solve(a: &Self::Matrix, b: &FieldVec<F>) -> Option<FieldVec<F>> {
        a.solve(b)
    }

    fn has_nullspace_witness(a: &Self::Matrix) -> bool {
        a.rows() != 0 || a.cols() == 0 || F::zero_hint().is_some()
    }

    fn nullspace(a: &Self::Matrix) -> Vec<FieldVec<F>> {
        a.nullspace()
    }
}

fn for_each_matrix<T: EliminationUnderTest>(
    fixture: &T,
    order: usize,
    mut check: impl FnMut(&T::Matrix, Option<usize>),
) {
    for (rows, cols) in [(order, order), (order, order + 1), (order + 1, order)] {
        let full = rows.min(cols);
        check(&fixture.random_dense(rows, cols, 207), None);
        check(&fixture.with_rank(rows, cols, 0, 953), Some(0));
        if full > 0 {
            check(&fixture.with_rank(rows, cols, full, 953), Some(full));
        }
        if full > 1 {
            // Lead with a zero row and column to require row swaps and a free column before the pivots.
            let rank = full / 2;
            let interior = fixture.with_rank(rows - 1, cols - 1, rank, 167);
            let a = T::from_fn(rows, cols, |row, col| {
                if row == 0 || col == 0 {
                    fixture.zero()
                } else {
                    T::entry(&interior, row - 1, col - 1)
                }
            });
            check(&a, Some(rank));
        }
    }
}

fn rank<T: EliminationUnderTest>(fixture: &T, order: usize) {
    for_each_matrix(fixture, order, |a, expected| {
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

fn echelon<T: EliminationUnderTest>(fixture: &T, order: usize) {
    for_each_matrix(fixture, order, |a, expected| {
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
            assert_eq!(
                T::entry(&reduced, row, pivot),
                fixture.one(),
                "pivot for {case}"
            );
            for col in 0..pivot {
                assert_eq!(
                    T::entry(&reduced, row, col),
                    fixture.zero(),
                    "leading entry for {case}"
                );
            }
            for other in (0..rows).filter(|&other| other != row) {
                assert_eq!(
                    T::entry(&reduced, other, pivot),
                    fixture.zero(),
                    "pivot column for {case}"
                );
            }
        }
        for row in rank..rows {
            for col in 0..cols {
                assert_eq!(
                    T::entry(&reduced, row, col),
                    fixture.zero(),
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
fn row_permutation<T: EliminationUnderTest>(fixture: &T, order: usize) {
    for_each_matrix(fixture, order, |a, expected| {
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

fn inverse<T: EliminationUnderTest>(fixture: &T, order: usize) {
    let a = fixture.with_rank(order, order, order, 881);
    let inv = T::inv(&a).expect("every full-rank matrix, including 0×0, has an inverse");
    let identity = fixture.identity(order);
    assert_eq!(T::matmul(&a, &inv), identity, "right inverse");
    assert_eq!(T::matmul(&inv, &a), identity, "left inverse");

    if order > 0 {
        let singular = fixture.with_rank(order, order, order - 1, 881);
        assert!(
            T::inv(&singular).is_none(),
            "singular matrix has no inverse"
        );
    }
    for (rows, cols) in [(order, order + 1), (order + 1, order)] {
        let a = fixture.with_rank(rows, cols, order, 881);
        assert!(catch_unwind(AssertUnwindSafe(|| T::inv(&a))).is_err());
    }
}

fn solve<T: EliminationUnderTest>(fixture: &T, order: usize) {
    let a = fixture.with_rank(order, order, order, 768);
    let x = fixture.random_vector(order, 301);
    let b = T::matvec(&a, &x);

    if order > 0 {
        let singular = fixture.with_rank(order, order, order - 1, 768);
        let compatible = T::matvec(&singular, &x);
        assert!(
            T::solve(&singular, &compatible).is_none(),
            "singular system has no unique solution"
        );
    }

    assert_eq!(T::solve(&a, &b), Some(x), "recover the original vector");
    for (rows, cols) in [(order, order + 1), (order + 1, order)] {
        let a = fixture.with_rank(rows, cols, order, 768);
        let b = fixture.zero_vector(rows);
        assert!(catch_unwind(AssertUnwindSafe(|| T::solve(&a, &b))).is_err());
    }
}

fn nullspace<T: EliminationUnderTest>(fixture: &T, order: usize) {
    for_each_matrix(fixture, order, |a, expected| {
        let (rows, cols) = T::shape(a);
        let case = format!("{rows}×{cols}, prescribed rank {expected:?}");
        if !T::has_nullspace_witness(a) {
            assert!(catch_unwind(AssertUnwindSafe(|| T::nullspace(a))).is_err());
            return;
        }
        let basis = T::nullspace(a);
        let rank = expected.unwrap_or_else(|| T::rank(a));
        assert_eq!(basis.len(), cols - rank, "nullity for {case}");
        let zero = fixture.zero_vector(rows);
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
    ($name:ident, $fixture:ty, $value:expr) => {
        mod $name {
            use super::*;

            conformance!($fixture, $value; rank, echelon, row_permutation, inverse, solve, nullspace);
        }
    };
    ($fixture:ty, $value:expr; $($check:ident),+ $(,)?) => {
        $(mod $check {
            use super::*;

            conformance!($fixture, $value, $check; order_0 = 0, order_1 = 1, order_63 = 63, order_64 = 64, order_65 = 65);
        })+
    };
    ($fixture:ty, $value:expr, $check:ident; $($name:ident = $order:literal),+ $(,)?) => {
        $(#[test]
        fn $name() {
            super::super::$check::<$fixture>(&$value, $order);
        })+
    };
}

conformance!(tower, FieldFixture<Tower>, FieldFixture(Tower::zero()));
conformance!(
    quotient,
    FieldFixture<Quotient>,
    FieldFixture(Quotient::zero())
);

#[test]
fn held_ple_recovers_the_solution_over_both_quotient_carriers() {
    fn check<F: FieldIdentity>(fixture: FieldFixture<F>) {
        let a = fixture.random_dense(64, 64, 768);
        let x = fixture.random_vector(64, 301);
        let b = a.matvec(&x);
        assert_eq!(a.ple().solve(&b), Some(x));
    }
    check(FieldFixture(Quotient::zero()));
    check(FieldFixture(
        Quotient::runtime_field().unwrap().indeterminate(),
    ));
}

#[cfg(feature = "test-support")]
#[test]
fn extension_ple_matches_scalar() {
    fn check<F: FieldIdentity>(fixture: &FieldFixture<F>) {
        for order in carriers::ORDERS {
            for_each_matrix(fixture, order, |a, _| {
                assert_eq!(a.clone().ple(), gf2_core::reference::ple_scalar(a.clone()));
            });
        }
    }
    check(&FieldFixture(Tower::zero()));
    check(&FieldFixture(Quotient::zero()));
}

#[cfg(feature = "test-support")]
#[test]
fn runtime_ple_switches_presentations_on_one_thread() {
    use gf2_core::gfpn::{ConstQuotient, QuotientField};

    for modulus in [
        ConstQuotient::<2, carriers::Gf49A>::modulus(),
        ConstQuotient::<3, carriers::Gf343>::modulus(),
    ] {
        let field = QuotientField::new(Fp::<7>::zero(), modulus).unwrap();
        let a = field_matrix_from_seed(&field.indeterminate(), 8, 8, 207);
        assert_eq!(a.clone().ple(), gf2_core::reference::ple_scalar(a));
    }
}

#[cfg(feature = "test-support")]
#[test]
fn extension_field_laws() {
    use gf2_core::field::axiom_tests::{
        fp_strategy, gf2m_wide_strategy, quadratic_strategy, test_const_field_axioms,
    };
    use proptest::strategy::Strategy;

    test_const_field_axioms(gf2m_wide_strategy::<1, carriers::Gf2m16Config>(), 2);
    test_const_field_axioms(gf2m_wide_strategy::<1, carriers::Gf2m32Config>(), 2);
    test_const_field_axioms(quadratic_strategy::<carriers::Fp7Beta3>(fp_strategy()), 7);
    test_const_field_axioms(
        [fp_strategy(), fp_strategy()]
            .prop_map(Quotient::new)
            .boxed(),
        31,
    );
}

conformance!(bit_matrix, BitFixture, BitFixture);
conformance!(
    prime_field_matrix,
    FieldFixture<Prime>,
    FieldFixture(Prime::zero())
);
conformance!(
    gf7_matrix,
    FieldFixture<Fp<7>>,
    FieldFixture(Fp::<7>::zero())
);
conformance!(
    gf31_matrix,
    FieldFixture<Fp<31>>,
    FieldFixture(Fp::<31>::zero())
);
conformance!(
    gf251_matrix,
    FieldFixture<Fp<251>>,
    FieldFixture(Fp::<251>::zero())
);
conformance!(
    gf65521_matrix,
    FieldFixture<Fp<65521>>,
    FieldFixture(Fp::<65521>::zero())
);
conformance!(
    gf1000003_matrix,
    FieldFixture<Fp<1000003>>,
    FieldFixture(Fp::<1000003>::zero())
);
conformance!(
    gf4294967291_matrix,
    FieldFixture<Fp<4294967291>>,
    FieldFixture(Fp::<4294967291>::zero())
);
conformance!(
    binary_extension_field_matrix,
    FieldFixture<BinaryExtension>,
    FieldFixture(BinaryExtension::zero())
);
conformance!(
    runtime_binary_extension_field_matrix,
    FieldFixture<Gf2mElement>,
    FieldFixture(Gf2mField::gf256().element(0))
);

#[test]
fn right_to_left_echelon() {
    for order in [0, 1, 63, 64, 65] {
        for_each_matrix(&BitFixture, order, |a, _| {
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

#[cfg(feature = "parallel")]
#[path = "support/fresh_case.rs"]
mod support;

#[cfg(feature = "parallel")]
support::fresh_tuning_test!(binary_elimination_is_independent_of_row_partition, {
    use gf2_core::compute::field::run_in_dedicated_parallel_pool;
    use gf2_core::field::matrix::force_gemm_task_rows;
    use std::num::NonZeroUsize;

    force_gemm_task_rows(NonZeroUsize::new(3));
    let fixture = FieldFixture(BinaryExtension::zero());
    for order in [0, 1, 63, 64, 65, 129] {
        for rank in [order, order / 2] {
            let a = fixture.with_rank(order, order, rank, 881);
            let compute = || (a.clone().ple(), a.rref(), a.inv());
            let expected = run_in_dedicated_parallel_pool(NonZeroUsize::new(1), compute);
            assert_eq!(expected.0.rank(), rank);
            assert_eq!(compute(), expected);
            for workers in [2, 3, 6] {
                assert_eq!(
                    run_in_dedicated_parallel_pool(NonZeroUsize::new(workers), compute),
                    expected
                );
            }
        }
    }
});

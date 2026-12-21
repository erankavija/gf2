//! Scoped algorithm choices for tests and comparisons.
//!
//! A forced route bypasses automatic selection while preserving its result.
//! Choices apply only to calls through the [view](Routes::on). They do not
//! change tuning profiles or the execution of other calls.
//!
//! Named reference algorithms also include
//! [Keller–Gehrig](crate::field::matrix::FieldMatrix::charpoly_keller_gehrig)
//! and [cubic characteristic polynomial](crate::field::matrix::FieldMatrix::charpoly_cubic),
//! [NTT multiplication](crate::field::FieldPoly::mul_ntt),
//! [fast division](crate::field::FieldPoly::div_rem_fast),
//! [series inversion](crate::field::FieldPoly::invert_series),
//! [subproduct evaluation](crate::field::poly::batch_evaluate_subproduct) and
//! [Horner evaluation](crate::field::FieldPoly::eval_batch).

use crate::field::{sparse_matrix::SparseFieldMatrix, FiniteField};

/// Sparse multiplication algorithm in the presentation selected by
/// [`SparseFieldMatrix::matmul`], including a flat tower presentation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SparseProduct {
    /// Follow ordinary dispatch.
    #[default]
    Automatic,
    /// Skip packed powers, bounded convolution and the pair-count test.
    /// Use a decoded power table if the presentation, drop-free carrier,
    /// operand logs and table budget permit it. Otherwise use carrier arithmetic.
    Table,
    /// Multiply each pair in the carrier, skipping packed and table products.
    Carrier,
}

/// Leading columns eligible for the shortest pivot row in sparse RREF.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PivotWindow {
    /// Follow ordinary dispatch, which admits all columns by default.
    #[default]
    Automatic,
    /// Search from the leftmost lead through that column plus the given
    /// offset, inclusive. Zero limits each pivot to the leftmost lead.
    Within(usize),
}

/// Per-call algorithm choices for tests and comparisons.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Routes {
    sparse_product: SparseProduct,
    pivot_window: PivotWindow,
}

impl Routes {
    /// Reproduce the ordinary methods without forcing any algorithm.
    pub const AUTOMATIC: Self = Self {
        sparse_product: SparseProduct::Automatic,
        pivot_window: PivotWindow::Automatic,
    };

    /// Select the sparse-times-sparse product algorithm.
    #[must_use]
    pub const fn with_sparse_product(mut self, route: SparseProduct) -> Self {
        self.sparse_product = route;
        self
    }

    /// Select the sparse RREF pivot window.
    #[must_use]
    pub const fn with_pivot_window(mut self, window: PivotWindow) -> Self {
        self.pivot_window = window;
        self
    }

    /// Borrow a matrix for operations under these choices.
    pub fn on<M>(self, matrix: &M) -> Reference<'_, M> {
        Reference {
            matrix,
            routes: self,
        }
    }
}

/// A matrix borrowed under [`Routes`] for tests and comparisons.
pub struct Reference<'a, M> {
    matrix: &'a M,
    routes: Routes,
}

impl<F: FiniteField> Reference<'_, SparseFieldMatrix<F>> {
    /// Compute the same canonical CSR as [`SparseFieldMatrix::matmul`],
    /// bypassing automatic product selection when [`SparseProduct`] is forced.
    /// The scatter visits each contributing pair once. The decoded table
    /// additionally stores and decodes q − 1 field elements for order q.
    ///
    /// # Panics
    ///
    /// Panics if the matrix column count differs from `other.rows()`.
    pub fn matmul(&self, other: &SparseFieldMatrix<F>) -> SparseFieldMatrix<F> {
        self.matrix.matmul_dispatch(other, self.routes)
    }

    /// Compute the same canonical CSR as [`SparseFieldMatrix::rref`],
    /// bypassing automatic pivot scheduling with [`PivotWindow::Within`].
    /// Worst-case cost is `O(rows · cols · min(rows, cols))` field operations.
    pub fn rref(&self) -> SparseFieldMatrix<F> {
        self.matrix.rref_dispatch(self.routes)
    }
}

// Public within a private module so field hooks can bound their choice parameter.
pub(crate) mod choice {
    use super::{PivotWindow, Routes, SparseProduct};

    pub trait Choice: Copy {
        fn sparse_product(self) -> SparseProduct;
        fn pivot_window(self) -> PivotWindow;
    }

    #[derive(Clone, Copy)]
    pub(crate) struct Automatic;

    impl Choice for Automatic {
        #[inline]
        fn sparse_product(self) -> SparseProduct {
            Routes::AUTOMATIC.sparse_product
        }

        #[inline]
        fn pivot_window(self) -> PivotWindow {
            Routes::AUTOMATIC.pivot_window
        }
    }

    impl Choice for Routes {
        fn sparse_product(self) -> SparseProduct {
            self.sparse_product
        }

        fn pivot_window(self) -> PivotWindow {
            self.pivot_window
        }
    }
}

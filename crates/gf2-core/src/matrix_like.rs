//! Shared matrix surface of [`BitMatrix`](crate::matrix::BitMatrix) and
//! [`FieldMatrix<F>`](crate::field::matrix::FieldMatrix): [`MatrixLike`] for
//! reads and [`MatrixLikeMut`] for writes, so that an immutable view
//! implements the read half only.

/// Converts a row-major matrix to transposed bytes, visiting one square tile
/// at a time. Both slices contain `rows * cols` elements.
pub(crate) fn pack_transposed_bytes<T>(
    source: &[T],
    (rows, cols): (usize, usize),
    dest: &mut [u8],
    tile: usize,
    byte_of: impl Fn(&T) -> u8,
) {
    pack_transposed_bytes_strided(source, (rows, cols), dest, rows, tile, byte_of);
}

/// Writes only the logical columns of each destination row.
pub(crate) fn pack_transposed_bytes_strided<T>(
    source: &[T],
    (rows, cols): (usize, usize),
    dest: &mut [u8],
    stride: usize,
    tile: usize,
    byte_of: impl Fn(&T) -> u8,
) {
    assert_eq!(rows.checked_mul(cols), Some(source.len()));
    assert!(stride >= rows);
    assert_eq!(stride.checked_mul(cols), Some(dest.len()));
    if source.is_empty() {
        return;
    }
    for r0 in (0..rows).step_by(tile) {
        let r1 = r0 + tile.min(rows - r0);
        for c0 in (0..cols).step_by(tile) {
            let c1 = c0 + tile.min(cols - c0);
            for r in r0..r1 {
                let row = &source[r * cols + c0..r * cols + c1];
                for (c, value) in (c0..c1).zip(row) {
                    dest[c * stride + r] = byte_of(value);
                }
            }
        }
    }
}

/// Shared read-only matrix surface.
///
/// Every matrix-shaped type in `gf2-core` that exposes a *row-major* 2-D
/// indexing model implements this trait.  The element type is generic so that
/// [`BitMatrix`](crate::matrix::BitMatrix) can implement `MatrixLike<bool>`
/// and [`FieldMatrix<F>`](crate::field::matrix::FieldMatrix) can implement
/// `MatrixLike<F>`.
pub trait MatrixLike<Elem> {
    /// Owned matrix type produced by [`transpose`](Self::transpose).
    ///
    /// Concrete owned matrices set this to `Self`. Borrow-only views set it
    /// to the parent owned type (e.g. `MatView<'_, F>::Owned = FieldMatrix<F>`).
    type Owned: MatrixLike<Elem>;

    /// Number of rows.
    fn rows(&self) -> usize;

    /// Number of columns.
    fn cols(&self) -> usize;

    /// Value at `(row, col)`.
    ///
    /// # Panics
    ///
    /// Panics if `row >= self.rows()` or `col >= self.cols()`.
    fn get(&self, row: usize, col: usize) -> Elem;

    /// Visits the inputs to one entry before doing arithmetic.
    ///
    /// The default treats [`get`](Self::get) as a leaf read, which must not
    /// access optional tables. Lazy expressions must forward `leaf` to every
    /// input, including scalar factors, in operand order. When `leaf` returns
    /// `None` throughout, visit all inputs without evaluating the expression.
    /// When it returns `Some` throughout, evaluate using the returned values.
    /// This lets callers resolve a shared resource policy before multiplication.
    ///
    /// # Panics
    ///
    /// As for [`get`](Self::get) on out-of-bounds indices.
    #[inline]
    fn get_with(
        &self,
        row: usize,
        col: usize,
        leaf: &mut dyn FnMut(Elem) -> Option<Elem>,
    ) -> Option<Elem> {
        leaf(self.get(row, col))
    }

    /// Value at `(row, col)` for inputs of one resource policy.
    ///
    /// The caller has observed every input of the expression, for instance
    /// with [`visit_leaves`](Self::visit_leaves), and their policies agree.
    /// Otherwise the evaluation may read a table that one input prohibits.
    /// The value is correct in either case.
    ///
    /// The default, [`get`](Self::get), suits every implementation. A lazy
    /// expression can override it to combine its inputs without resolving
    /// their policies again.
    ///
    /// # Panics
    ///
    /// As for [`get`](Self::get) on out-of-bounds indices.
    #[inline]
    fn get_one_policy(&self, row: usize, col: usize) -> Elem {
        self.get(row, col)
    }

    /// Visits the inputs to every entry before doing arithmetic.
    ///
    /// Inputs arrive in runs of consecutive entries, in written order: all
    /// of one operand before the next, each participating matrix in
    /// row-major order and a scalar factor at its written position. The
    /// default visits each entry in row-major order through
    /// [`get_with`](Self::get_with), so a leaf matrix needs no override; one
    /// that stores its entries contiguously can pass whole rows without
    /// copying them. Lazy expressions override it to visit whole operands in
    /// turn. Like `get_with`, a visit must not access optional tables.
    ///
    /// # Complexity
    ///
    /// The default makes one `get_with` call per entry.
    fn visit_leaves(&self, leaf: &mut dyn FnMut(&[Elem])) {
        for row in 0..self.rows() {
            for col in 0..self.cols() {
                self.get_with(row, col, &mut |v| {
                    leaf(std::slice::from_ref(&v));
                    None
                });
            }
        }
    }

    /// The entries of row `row` when the matrix stores them contiguously, so
    /// that a pass over the row needs no copy of an entry. The default
    /// declines.
    ///
    /// # Panics
    ///
    /// May panic if `row >= self.rows()`.
    #[inline]
    fn stored_row(&self, row: usize) -> Option<&[Elem]> {
        let _ = row;
        None
    }

    /// Returns a freshly allocated owned matrix that is the transpose of
    /// `self`.
    ///
    /// Views materialise a new `Self::Owned` because a row-major slice cannot
    /// be reinterpreted in-place as column-major without data motion.
    fn transpose(&self) -> Self::Owned;

    /// Returns `(rows, cols)`.
    #[inline]
    fn shape(&self) -> (usize, usize) {
        (self.rows(), self.cols())
    }

    /// Returns `true` if the matrix is square.
    #[inline]
    fn is_square(&self) -> bool {
        self.rows() == self.cols()
    }

    /// Returns `true` if either dimension is zero.
    #[inline]
    fn is_empty(&self) -> bool {
        self.rows() == 0 || self.cols() == 0
    }
}

/// Mutating extension of [`MatrixLike`].
///
/// Types that support in-place element writes and row swaps implement this in
/// addition to [`MatrixLike`]. Read-only views (e.g. `MatView`) deliberately
/// do not.
pub trait MatrixLikeMut<Elem>: MatrixLike<Elem> {
    /// Writes `v` at `(row, col)`.
    ///
    /// # Panics
    ///
    /// Panics if `row >= self.rows()` or `col >= self.cols()`.
    fn set(&mut self, row: usize, col: usize, v: Elem);

    /// Swaps rows `r1` and `r2`. A no-op when `r1 == r2`.
    ///
    /// # Panics
    ///
    /// Panics if either index is out of range.
    fn swap_rows(&mut self, r1: usize, r2: usize);
}

// Lets a generic `A: MatrixLike<Elem>` operand be a reference; `Owned` is the
// referent's, so `(&m).transpose()` returns the same owned type.
impl<Elem, T: MatrixLike<Elem> + ?Sized> MatrixLike<Elem> for &T {
    type Owned = T::Owned;

    #[inline]
    fn rows(&self) -> usize {
        (**self).rows()
    }

    #[inline]
    fn cols(&self) -> usize {
        (**self).cols()
    }

    #[inline]
    fn get(&self, row: usize, col: usize) -> Elem {
        (**self).get(row, col)
    }

    #[inline]
    fn get_with(
        &self,
        row: usize,
        col: usize,
        leaf: &mut dyn FnMut(Elem) -> Option<Elem>,
    ) -> Option<Elem> {
        (**self).get_with(row, col, leaf)
    }

    #[inline]
    fn get_one_policy(&self, row: usize, col: usize) -> Elem {
        (**self).get_one_policy(row, col)
    }

    #[inline]
    fn visit_leaves(&self, leaf: &mut dyn FnMut(&[Elem])) {
        (**self).visit_leaves(leaf)
    }

    #[inline]
    fn stored_row(&self, row: usize) -> Option<&[Elem]> {
        (**self).stored_row(row)
    }

    #[inline]
    fn transpose(&self) -> Self::Owned {
        (**self).transpose()
    }
}

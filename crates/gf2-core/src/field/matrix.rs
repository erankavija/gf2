//! Dense row-major matrix [`FieldMatrix<F>`] over an arbitrary
//! [`FiniteField`], its zero-copy views [`MatView`], [`MatViewMut`] and
//! [`ColView`], and the classical `gemm` kernels.

#[cfg(not(verify_lean))]
use super::{FlatPresentation, FlatShape};
#[cfg(not(verify_lean))]
use crate::reference::EliminationUpdate;
use crate::reference::Routes;
use std::fmt;
use std::ops::{Bound, Index, RangeBounds};
use std::slice::from_ref;

#[cfg(not(verify_lean))]
use crate::field::resources::PackedTable;
#[cfg(test)]
use crate::field::resources::TableKind;
use crate::field::resources::{
    mixed_slices, rebind_all, representatives, resolved_get, PolicyWitness,
};
use crate::field::vec::scale_slice;
use crate::field::{ConstField, FieldVec, FiniteField};
use crate::matrix_like::{MatrixLike, MatrixLikeMut};

#[cfg(not(verify_lean))]
use crate::field::panel_gemm::{fused_panel_route, PanelCarrier, PanelRoute};
use crate::field::panel_gemm::{with_lent_fields, GemmCapability, PanelThreshold, WorkspacePart};
pub use crate::field::ple::Permutation;

/// Basis of column vectors for the `cyclic_decomposition` reduce loop, held
/// in a field-specific packed form. A field without one returns `None` from
/// `try_make_basis_reducer`.
pub trait BasisReducer<F: FiniteField> {
    /// Appends `col`, which has a non-zero entry, as basis column `self.len()`.
    fn push_col(&mut self, col: &[F]);

    /// [`push_col`](Self::push_col) for a column whose pivot row is known.
    /// The caller guarantees `col[pivot_row]` is non-zero; an implementation
    /// may cache its inverse.
    fn push_col_with_pivot_row(&mut self, col: &[F], pivot_row: usize) {
        let _ = pivot_row;
        self.push_col(col);
    }

    /// Computes `(residual, coeffs)` such that
    /// `v = Σ coeffs[j] · basis[j] + residual`, with `residual` having
    /// zeros at every pivot row. `pivot_row_of_col` must align with
    /// the columns appended via [`Self::push_col`] (one entry per
    /// column, in append order).
    fn reduce(&self, v: &[F], pivot_row_of_col: &[usize]) -> (Vec<F>, Vec<F>);

    /// Columns appended so far: the length [`reduce`](Self::reduce) expects of
    /// `pivot_row_of_col`.
    fn len(&self) -> usize;

    /// Returns `true` when no columns have been appended yet.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Route for a reusable packed matrix-vector product.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PackedMatvecRoute {
    /// Choose the packed implementation's default route.
    Auto,
    /// Compute one packed dot product per row.
    PerRow,
    /// Use the row-panel kernel. Partial panels or rows beyond the kernel's
    /// accumulation bound may still use individual dots.
    RowPanel,
}

/// A matrix packed once for the repeated matvec products of
/// `cyclic_decomposition` and `wiedemann_minpoly_attempt`. Obtain a handle
/// from [`FiniteField::try_prepack_matvec`].
pub trait PackedMatvec<F: FiniteField> {
    /// Computes `out = A · x` using the pre-packed matrix. The caller
    /// guarantees `x.len() == k` and `out.len() == m` where `m, k` were
    /// the shape passed to `try_prepack_matvec`.
    fn matvec(&self, x: &[F], out: &mut [F]);

    /// Computes [`Self::matvec`] with a caller-selected packed route.
    /// Returns `false` and leaves `out` untouched if the handle cannot use
    /// the requested route. [`PackedMatvecRoute::Auto`] is always available.
    /// The caller supplies the same slice lengths as for [`Self::matvec`].
    #[must_use]
    fn matvec_with_route(&self, x: &[F], out: &mut [F], route: PackedMatvecRoute) -> bool {
        if route == PackedMatvecRoute::Auto {
            self.matvec(x, out);
            true
        } else {
            false
        }
    }

    /// Computes `out = A · x` and returns `Aᵀ · w` from one read of the
    /// packed matrix, with `w.len() == out.len() == m` and `x.len() == k`.
    /// Returns `None` (the default) and leaves `out` untouched where the
    /// handle has no fused route; a handle answers the same on every call.
    #[doc(hidden)]
    #[must_use]
    fn matvec_and_transposed(&self, x: &[F], w: &[F], out: &mut [F]) -> Option<Vec<F>> {
        let _ = (x, w, out);
        None
    }
}

/// Packed arithmetic for the chain polynomials of `cyclic_decomposition`,
/// whose Krylov step `d` computes
///
/// ```text
/// next_poly = x · chain_polys[d-1]
///           − Σ_{j=0}^{d-1} α_j · chain_polys[j]
/// ```
///
/// A field without an implementation returns `None` from
/// `try_make_chain_poly_arith`.
pub trait ChainPolyArith<F: FiniteField> {
    /// Appends the constant polynomial `1` as the first chain entry.
    fn push_one(&mut self);

    /// Computes `x · chain_polys[last]` and stores the result into `buf`.
    /// `buf` is an opaque scratch buffer managed by this trait; callers
    /// pass the same value back to [`sub_scaled_into`](Self::sub_scaled_into) and then to
    /// [`push_buf`](Self::push_buf) or [`finish_buf`](Self::finish_buf).
    fn shift_x_last_into(&self, buf: &mut Vec<u8>);

    /// Subtracts `alpha · chain_polys[j]` from `buf`, the accumulator started
    /// by [`shift_x_last_into`](Self::shift_x_last_into).
    fn sub_scaled_into(&mut self, buf: &mut Vec<u8>, alpha: &F, j: usize);

    /// Appends the polynomial stored in `buf` as the next chain entry.
    fn push_buf(&mut self, buf: &[u8]);

    /// Converts `buf` to a `FieldPoly<F>`.
    fn finish_buf(&self, buf: &[u8], zero: &F) -> crate::field::poly::FieldPoly<F>;

    /// Allocates a scratch buffer for polynomials of degree up to `max_deg`.
    fn alloc_buf(&self, max_deg: usize) -> Vec<u8>;

    /// Returns the number of chain polynomials stored so far.
    fn len(&self) -> usize;

    /// Returns `true` when no polynomials have been stored yet.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
thread_local! {
    static FIELDMATRIX_NEW_COUNT: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Matrix constructions (`new`, `transpose`, view `to_owned`) and scratch
/// buffer growths on this thread since [`reset_fieldmatrix_new_count`].
#[cfg(test)]
pub(crate) fn fieldmatrix_new_count() -> u64 {
    FIELDMATRIX_NEW_COUNT.with(|c| c.get())
}

#[cfg(test)]
pub(crate) fn reset_fieldmatrix_new_count() {
    FIELDMATRIX_NEW_COUNT.with(|c| c.set(0));
}

/// Lazy-transpose proxy: wraps a matrix reference and reports `rows` and
/// `cols` swapped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Transposed<M>(pub M);

impl<F: FiniteField> Transposed<&FieldMatrix<F>> {
    /// Rows of the logically transposed matrix (i.e. columns of the backing
    /// matrix).
    pub fn rows(&self) -> usize {
        self.0.cols()
    }

    /// Columns of the logically transposed matrix (i.e. rows of the backing
    /// matrix).
    pub fn cols(&self) -> usize {
        self.0.rows()
    }
}

/// Row-major dense matrix over a [`FiniteField`].
///
/// # Storage
///
/// [`FiniteField::Cells`] selects the row-major store. Each field uses a
/// [`FieldVec<F>`] of length `rows * cols`.
/// Element `(r, c)` lives at linear index `r * cols + c`.
///
/// # Runtime fields
///
/// Matrix storage inherits the [one-field rule](FieldVec#runtime-fields)
/// of [`FieldVec`]. It leaves field membership unchecked. The rule applies
/// to every entry and scalar an operation reads, including its treatment
/// of distinct handles for the same field.
///
/// Result handles follow the rules in
/// [`ResourcePolicy`](crate::field::resources::ResourcePolicy).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldMatrix<F: FiniteField> {
    rows: usize,
    cols: usize,
    data: F::Cells,
}

mod sealed {
    pub trait Sealed<F> {}
}

/// Row-major storage selected by [`FiniteField::Cells`] for a [`FieldMatrix`].
/// This trait is sealed. A field `F` uses [`FieldVec<F>`].
pub trait CellStore<F>: sealed::Sealed<F> + Clone + fmt::Debug + Eq {
    #[doc(hidden)]
    fn from_vec(data: FieldVec<F>) -> Self;
    #[doc(hidden)]
    fn vec(&self) -> &FieldVec<F>;
    #[doc(hidden)]
    fn vec_mut(&mut self) -> &mut FieldVec<F>;
    #[doc(hidden)]
    fn into_vec(self) -> FieldVec<F>;
}

impl<F> sealed::Sealed<F> for FieldVec<F> {}

impl<F: Clone + fmt::Debug + Eq> CellStore<F> for FieldVec<F> {
    #[inline(always)]
    fn from_vec(data: FieldVec<F>) -> Self {
        data
    }

    #[inline(always)]
    fn vec(&self) -> &FieldVec<F> {
        self
    }

    #[inline(always)]
    fn vec_mut(&mut self) -> &mut FieldVec<F> {
        self
    }

    #[inline(always)]
    fn into_vec(self) -> FieldVec<F> {
        self
    }
}

impl<F: FiniteField> FieldMatrix<F> {
    /// Creates an `rows × cols` matrix with every entry equal to `fill`.
    ///
    /// # Panics
    ///
    /// Panics if `rows * cols` overflows `usize`.
    pub fn new(rows: usize, cols: usize, fill: F) -> Self {
        #[cfg(test)]
        FIELDMATRIX_NEW_COUNT.with(|c| c.set(c.get() + 1));
        let len = rows
            .checked_mul(cols)
            .expect("FieldMatrix::new: rows * cols overflows usize");
        let data: FieldVec<F> = (0..len).map(|_| fill.clone()).collect();
        Self::from_raw_parts(rows, cols, data)
    }

    /// Takes `data` as the row-major storage of a `rows × cols` matrix,
    /// entry `(r, c)` at index `r * cols + c`, without copying.
    ///
    /// # Panics
    ///
    /// Panics if `data.len() != rows * cols`.
    pub fn from_row_major(rows: usize, cols: usize, data: FieldVec<F>) -> Self {
        assert_eq!(
            Some(data.len()),
            rows.checked_mul(cols),
            "FieldMatrix::from_row_major: data length does not match shape ({rows}, {cols})"
        );
        Self::from_raw_parts(rows, cols, data)
    }

    /// Returns the row-major storage, the inverse of [`Self::from_row_major`].
    pub fn into_row_major(self) -> FieldVec<F> {
        self.data.into_vec()
    }

    /// Builds a matrix from a pre-sized payload. The caller guarantees
    /// `data.len() == rows * cols`, or an empty `data` when either dimension
    /// is zero; debug builds assert it.
    #[doc(hidden)]
    pub(crate) fn from_raw_parts(rows: usize, cols: usize, data: FieldVec<F>) -> Self {
        debug_assert!(
            (rows == 0 || cols == 0) && data.is_empty() || data.len() == rows * cols,
            "FieldMatrix::from_raw_parts: inconsistent data length {} for shape ({}, {})",
            data.len(),
            rows,
            cols
        );
        Self {
            rows,
            cols,
            data: F::Cells::from_vec(data),
        }
    }

    /// The backing storage, row-major over `rows * cols` cells.
    #[doc(hidden)]
    pub(crate) fn as_data_slice(&self) -> &[F] {
        self.data.vec().as_slice()
    }

    #[doc(hidden)]
    pub(crate) fn as_data_mut_slice(&mut self) -> &mut [F] {
        self.data.vec_mut().as_mut_slice()
    }

    pub(crate) fn rebind_like(&self, witness: &F) -> Self {
        Self::from_raw_parts(self.rows, self.cols, self.data.vec().rebind_like(witness))
    }

    /// Evaluates a proxy once the policy of all participating leaves is known.
    pub(crate) fn materialise_resolved(
        source: &(impl MatrixLike<F> + ?Sized),
        witness: Option<&F>,
    ) -> Self {
        let (rows, cols) = source.shape();
        let mut data = FieldVec::with_capacity(rows * cols);
        if cols != 0 {
            for i in 0..rows {
                for j in 0..cols {
                    data.push(resolved_get(source, i, j, witness));
                }
            }
        }
        Self::from_raw_parts(rows, cols, data)
    }

    pub(crate) fn empty_scratch() -> Self {
        Self::from_raw_parts(0, 0, FieldVec::new())
    }

    /// Shapes the cells for a writer that overwrites the existing ones, at most
    /// `rows * cols`, and appends the rest.
    pub(super) fn scratch_cells(&mut self, rows: usize, cols: usize) -> &mut Vec<F> {
        self.rows = rows;
        self.cols = cols;
        let data = self.data.vec_mut().backing_mut();
        data.truncate(rows * cols);
        #[cfg(test)]
        if data.capacity() < rows * cols {
            FIELDMATRIX_NEW_COUNT.with(|c| c.set(c.get() + 1));
        }
        data.reserve_exact(rows * cols - data.len());
        data
    }

    pub(super) fn refill(&mut self, rows: usize, cols: usize, fill: F) {
        let len = rows * cols;
        if self.as_data_slice().len() == len {
            (self.rows, self.cols) = (rows, cols);
            self.as_data_mut_slice().fill(fill);
        } else if self.data.vec_mut().backing_mut().capacity() < len {
            // A fresh collected zero fill compiles to `calloc`, whose large
            // pages arrive zeroed and are first touched by the consumer,
            // possibly a pool worker, instead of by a serial fill here.
            self.data = F::Cells::from_vec(FieldVec::new());
            *self = Self::new(rows, cols, fill);
        } else {
            let data = self.scratch_cells(rows, cols);
            data.clear();
            data.resize(len, fill);
        }
    }

    pub(super) fn copy_from_matrix(&mut self, source: &Self) {
        let cells = self.scratch_cells(source.rows, source.cols);
        source.as_data_slice().clone_into(cells);
    }

    pub(super) fn transpose_from<M: MatrixLike<F> + ?Sized>(&mut self, choice: Routes, source: &M) {
        let (rows, cols) = source.shape();
        #[cfg(test)]
        if self.data.vec_mut().backing_mut().capacity() < rows * cols {
            FIELDMATRIX_NEW_COUNT.with(|c| c.set(c.get() + 1));
        }
        let dst = self.overwrite_cells(cols, rows, || resolved_get(source, 0, 0, None));
        let tile_bytes = transpose_tile_bytes(choice);
        transpose_blocked(rows, cols, tile_bytes, dst, |col, top, out| {
            for (cell, row) in out.iter_mut().zip(top..) {
                *cell = resolved_get(source, row, col, None);
            }
        });
    }

    /// Whether `cells` cells fit without a new allocation.
    #[cfg(all(feature = "simd", feature = "parallel", not(verify_lean)))]
    pub(crate) fn holds(&mut self, cells: usize) -> bool {
        self.data.vec_mut().backing_mut().capacity() >= cells
    }

    /// Shapes the cells for a full overwrite. Stale cells stay in place, so
    /// only cells beyond the previous length are filled first.
    pub(crate) fn overwrite_cells(
        &mut self,
        rows: usize,
        cols: usize,
        filler: impl FnOnce() -> F,
    ) -> &mut [F] {
        self.rows = rows;
        self.cols = cols;
        let data = self.data.vec_mut().backing_mut();
        let len = rows * cols;
        if data.len() >= len {
            data.truncate(len);
        } else {
            data.reserve_exact(len - data.len());
            data.resize(len, filler());
        }
        data
    }

    /// A nonempty `rows × cols` view for a full overwrite. The matrix keeps the
    /// cells beyond it, so views of varying size build each cell once.
    pub(super) fn scratch_view(
        &mut self,
        rows: usize,
        cols: usize,
        filler: impl FnOnce() -> F,
    ) -> MatViewMut<'_, F> {
        let len = rows * cols;
        #[cfg(test)]
        if self.data.vec_mut().backing_mut().capacity() < len {
            FIELDMATRIX_NEW_COUNT.with(|c| c.set(c.get() + 1));
        }
        let kept = self.data.vec().len().max(len);
        MatViewMut::from_rows(&mut self.overwrite_cells(1, kept, filler)[..len], cols)
    }

    #[cfg(not(verify_lean))]
    pub(super) fn allocated_bytes(&mut self) -> usize {
        self.data.vec_mut().backing_mut().capacity() * size_of::<F>()
    }

    /// Release any allocations owned by the cells before charging idle capacity.
    #[cfg(not(verify_lean))]
    pub(super) fn idle_bytes(&mut self) -> usize {
        if std::mem::needs_drop::<F>() {
            self.data.vec_mut().backing_mut().clear();
            self.rows = 0;
            self.cols = 0;
        }
        self.allocated_bytes()
    }

    /// Constructs a matrix from a `Vec` of row vectors, one [`FieldVec<F>`] per row.
    ///
    /// # Panics
    ///
    /// Panics if `rows` is empty or if the rows have unequal lengths.
    pub fn from_rows(rows: Vec<FieldVec<F>>) -> Self {
        assert!(
            !rows.is_empty(),
            "FieldMatrix::from_rows: need at least one row"
        );
        let cols = rows[0].len();
        for (i, r) in rows.iter().enumerate() {
            assert_eq!(
                r.len(),
                cols,
                "FieldMatrix::from_rows: row {} has length {} but expected {}",
                i,
                r.len(),
                cols
            );
        }
        let nrows = rows.len();
        let mut data = FieldVec::with_capacity(nrows * cols);
        for r in rows {
            for e in r.into_iter() {
                data.push(e);
            }
        }
        Self::from_raw_parts(nrows, cols, data)
    }
}

impl<F: ConstField> FieldMatrix<F> {
    /// Returns a `rows × cols` zero matrix.
    ///
    /// # Panics
    ///
    /// Panics if `rows * cols` overflows `usize`.
    pub fn zeros(rows: usize, cols: usize) -> Self {
        let len = rows
            .checked_mul(cols)
            .expect("FieldMatrix::zeros: rows * cols overflows usize");
        Self::from_raw_parts(rows, cols, FieldVec::zeros(len))
    }

    /// Returns a `rows × cols` matrix filled with the multiplicative identity.
    ///
    /// # Panics
    ///
    /// Panics if `rows * cols` overflows `usize`.
    pub fn ones(rows: usize, cols: usize) -> Self {
        Self::new(rows, cols, F::one())
    }

    /// Returns the `n × n` identity matrix.
    ///
    /// # Panics
    ///
    /// Panics if `n * n` overflows `usize`.
    pub fn identity(n: usize) -> Self {
        let mut m = Self::zeros(n, n);
        for i in 0..n {
            m.set(i, i, F::one());
        }
        m
    }
}

/// Lets `rng.gen::<Fp<P>>()` draw field elements, which
/// [`FieldMatrix::random`] requires.
#[cfg(feature = "rand")]
impl<const P: u64, M: crate::field::resources::ResourceMarker>
    rand::distributions::Distribution<crate::gfp::Fp<P, M>> for rand::distributions::Standard
{
    fn sample<R: rand::Rng + ?Sized>(&self, rng: &mut R) -> crate::gfp::Fp<P, M> {
        crate::gfp::Fp::new(rng.gen::<u64>())
    }
}

#[cfg(feature = "rand")]
impl<F: ConstField> FieldMatrix<F>
where
    rand::distributions::Standard: rand::distributions::Distribution<F>,
{
    /// Returns a `rows × cols` matrix populated from `rng` via
    /// [`rand::distributions::Standard`] (uniform over the storage type).
    ///
    /// # Panics
    ///
    /// Panics if `rows * cols` overflows `usize`.
    pub fn random<R: rand::Rng + ?Sized>(rows: usize, cols: usize, rng: &mut R) -> Self {
        let len = rows
            .checked_mul(cols)
            .expect("FieldMatrix::random: rows * cols overflows usize");
        let data: FieldVec<F> = (0..len).map(|_| rng.gen::<F>()).collect();
        Self::from_raw_parts(rows, cols, data)
    }

    /// Returns a `rows × cols` matrix drawn from a `StdRng` seeded with
    /// `seed`.
    ///
    /// # Panics
    ///
    /// As [`random`](Self::random).
    pub fn random_seeded(rows: usize, cols: usize, seed: u64) -> Self {
        use rand::SeedableRng;
        let mut rng = rand::rngs::StdRng::seed_from_u64(seed);
        Self::random(rows, cols, &mut rng)
    }
}

impl<F: FiniteField> FieldMatrix<F> {
    /// Returns the number of rows.
    #[inline]
    pub fn rows(&self) -> usize {
        self.rows
    }

    /// Returns the number of columns.
    #[inline]
    pub fn cols(&self) -> usize {
        self.cols
    }

    /// Returns `(rows, cols)`.
    #[inline]
    pub fn shape(&self) -> (usize, usize) {
        (self.rows, self.cols)
    }

    /// Returns `true` if the matrix is square.
    #[inline]
    pub fn is_square(&self) -> bool {
        self.rows == self.cols
    }

    /// Returns `true` if either dimension is zero.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.rows == 0 || self.cols == 0
    }

    /// Returns the value at `(row, col)`.
    ///
    /// # Panics
    ///
    /// Panics if `row >= self.rows()` or `col >= self.cols()`.
    #[inline]
    pub fn get(&self, row: usize, col: usize) -> F
    where
        F: Clone,
    {
        assert!(
            row < self.rows,
            "row index {} out of bounds (rows={})",
            row,
            self.rows
        );
        assert!(
            col < self.cols,
            "col index {} out of bounds (cols={})",
            col,
            self.cols
        );
        self.data.vec().get(row * self.cols + col).clone()
    }

    /// Writes `val` at `(row, col)`.
    ///
    /// # Panics
    ///
    /// Panics if `row >= self.rows()` or `col >= self.cols()`.
    #[inline]
    pub fn set(&mut self, row: usize, col: usize, val: F) {
        assert!(
            row < self.rows,
            "row index {} out of bounds (rows={})",
            row,
            self.rows
        );
        assert!(
            col < self.cols,
            "col index {} out of bounds (cols={})",
            col,
            self.cols
        );
        self.data.vec_mut().set(row * self.cols + col, val);
    }

    /// Returns the element at `(row, col)` without the per-axis range checks of
    /// [`Self::get`].
    ///
    /// Out-of-range indices panic in debug builds; in release builds they read
    /// another position of the backing store or panic on its bounds.
    #[inline]
    pub fn get_unchecked(&self, row: usize, col: usize) -> F
    where
        F: Clone,
    {
        debug_assert!(row < self.rows);
        debug_assert!(col < self.cols);
        self.data.vec().get(row * self.cols + col).clone()
    }

    /// Returns the row as a contiguous slice of field elements.
    ///
    /// # Panics
    ///
    /// Panics if `i >= self.rows()`.
    #[inline]
    pub fn row(&self, i: usize) -> &[F] {
        assert!(
            i < self.rows,
            "row index {} out of bounds (rows={})",
            i,
            self.rows
        );
        let start = i * self.cols;
        &self.as_data_slice()[start..start + self.cols]
    }

    /// Mutable view of row `i`.
    ///
    /// # Panics
    ///
    /// Panics if `i >= self.rows()`.
    #[inline]
    pub fn row_mut(&mut self, i: usize) -> &mut [F] {
        assert!(
            i < self.rows,
            "row index {} out of bounds (rows={})",
            i,
            self.rows
        );
        let start = i * self.cols;
        let end = start + self.cols;
        &mut self.as_data_mut_slice()[start..end]
    }

    /// Returns a non-owning strided view over column `j`.
    ///
    /// # Panics
    ///
    /// Panics if `j >= self.cols()`.
    #[inline]
    pub fn col(&self, j: usize) -> ColView<'_, F> {
        assert!(
            j < self.cols,
            "col index {} out of bounds (cols={})",
            j,
            self.cols
        );
        ColView {
            data: self.as_data_slice(),
            start: j,
            stride: self.cols,
            len: self.rows,
        }
    }

    /// Iterator yielding references to each element of column `j`.
    ///
    /// # Panics
    ///
    /// Panics if `j >= self.cols()`.
    pub fn col_iter(&self, j: usize) -> impl Iterator<Item = &F> {
        assert!(
            j < self.cols,
            "col index {} out of bounds (cols={})",
            j,
            self.cols
        );
        let slice = self.as_data_slice();
        let cols = self.cols;
        (0..self.rows).map(move |r| &slice[r * cols + j])
    }

    /// Returns an immutable submatrix view over the rectangle
    /// `(rows, cols)`.
    ///
    /// Ranges follow standard Rust semantics: `a..b` (half-open), `a..=b`
    /// (inclusive), `..`, `..b`, `a..`. End bounds may equal the matrix
    /// dimension.
    ///
    /// # Panics
    ///
    /// Panics if the range exceeds the parent dimensions.
    pub fn submat(
        &self,
        rows: impl RangeBounds<usize>,
        cols: impl RangeBounds<usize>,
    ) -> MatView<'_, F> {
        let (r0, r1) = resolve_range(rows, self.rows);
        let (c0, c1) = resolve_range(cols, self.cols);
        MatView {
            data: self.as_data_slice(),
            parent_cols: self.cols,
            row_offset: r0,
            col_offset: c0,
            rows: r1 - r0,
            cols: c1 - c0,
        }
    }

    /// Returns a mutable submatrix view.
    ///
    /// See [`FieldMatrix::submat`] for range semantics.
    ///
    /// # Panics
    ///
    /// Panics if the range exceeds the parent dimensions.
    pub fn submat_mut(
        &mut self,
        rows: impl RangeBounds<usize>,
        cols: impl RangeBounds<usize>,
    ) -> MatViewMut<'_, F> {
        let (r0, r1) = resolve_range(rows, self.rows);
        let (c0, c1) = resolve_range(cols, self.cols);
        let parent_cols = self.cols;
        MatViewMut {
            data: self.as_data_mut_slice(),
            parent_cols,
            row_offset: r0,
            col_offset: c0,
            rows: r1 - r0,
            cols: c1 - c0,
        }
    }

    /// Convenience: submatrix selecting a contiguous row range, all columns.
    ///
    /// # Panics
    ///
    /// Panics if the range exceeds the row count.
    pub fn row_range(&self, rows: impl RangeBounds<usize>) -> MatView<'_, F> {
        self.submat(rows, ..)
    }

    /// Convenience: submatrix selecting all rows and a contiguous column range.
    ///
    /// # Panics
    ///
    /// Panics if the range exceeds the column count.
    pub fn col_range(&self, cols: impl RangeBounds<usize>) -> MatView<'_, F> {
        self.submat(.., cols)
    }
}

impl<F: FiniteField> FieldMatrix<F> {
    /// Swaps rows `r1` and `r2`. A no-op when `r1 == r2`.
    ///
    /// # Panics
    ///
    /// Panics if either index is out of bounds.
    pub fn swap_rows(&mut self, r1: usize, r2: usize) {
        assert!(
            r1 < self.rows,
            "row index {} out of bounds (rows={})",
            r1,
            self.rows
        );
        assert!(
            r2 < self.rows,
            "row index {} out of bounds (rows={})",
            r2,
            self.rows
        );
        if r1 == r2 {
            return;
        }
        let cols = self.cols;
        let data = self.as_data_mut_slice();
        let (lo, hi) = if r1 < r2 { (r1, r2) } else { (r2, r1) };
        let (left, right) = data.split_at_mut(hi * cols);
        let a = &mut left[lo * cols..lo * cols + cols];
        let b = &mut right[..cols];
        a.swap_with_slice(b);
    }

    /// Scales every entry of `row` by `factor`.
    ///
    /// # Panics
    ///
    /// Panics if `row >= self.rows()`.
    ///
    /// Panics if operands it reads belong to different runtime fields, leaving
    /// the destination's contents unspecified.
    pub fn scale_row(&mut self, row: usize, factor: F) {
        assert!(
            row < self.rows,
            "row index {} out of bounds (rows={})",
            row,
            self.rows
        );
        let entries = self.row_mut(row);
        let factor = if let Some(w) = mixed_slices([&*entries, from_ref(&factor)]).cloned() {
            rebind_all(entries, &w);
            factor.rebind_like(&w)
        } else {
            factor
        };
        if !entries.is_empty() && !F::try_simd_scale(entries, &factor) {
            scale_slice(entries, &factor);
        }
    }

    /// Fused multiply-add on rows: `row[dst] += factor * row[src]`.
    ///
    /// # Panics
    ///
    /// Panics if either row index is out of bounds.
    ///
    /// Panics if operands it reads belong to different runtime fields, leaving
    /// the destination's contents unspecified.
    pub fn axpy_row(&mut self, dst: usize, src: usize, factor: F) {
        self.axpy_row_dispatch(Routes::AUTOMATIC, dst, src, factor);
    }

    pub(crate) fn axpy_row_dispatch(&mut self, choice: Routes, dst: usize, src: usize, factor: F) {
        assert!(
            dst < self.rows,
            "dst row index {} out of bounds (rows={})",
            dst,
            self.rows
        );
        assert!(
            src < self.rows,
            "src row index {} out of bounds (rows={})",
            src,
            self.rows
        );
        if self.cols == 0 {
            return;
        }
        if dst == src {
            // `row[dst] += factor · row[dst]` ⇔ `row[dst] := (1 + factor) · row[dst]`.
            let mut scale = factor;
            scale.add_one_assign();
            self.scale_row(dst, scale);
            return;
        }
        let cols = self.cols;
        let data = self.as_data_mut_slice();
        let (lo, hi) = if dst < src { (dst, src) } else { (src, dst) };
        let (left, right) = data.split_at_mut(hi * cols);
        let (lo_slice, hi_slice) = (&mut left[lo * cols..lo * cols + cols], &mut right[..cols]);
        let (dst_slice, src_slice) = if dst < src {
            (lo_slice, &*hi_slice)
        } else {
            (hi_slice, &*lo_slice)
        };
        FieldVec::axpy_slices(choice, dst_slice, &factor, src_slice);
    }
}

impl<F: FiniteField> FieldMatrix<F> {
    /// Returns an owned transpose.
    pub fn transpose(&self) -> Self {
        self.transpose_reusing(Routes::AUTOMATIC, None)
    }

    pub(crate) fn transpose_reusing(&self, choice: Routes, previous: Option<Self>) -> Self {
        #[cfg(test)]
        if previous.is_none() {
            FIELDMATRIX_NEW_COUNT.with(|c| c.set(c.get() + 1));
        }
        let mut out = previous.unwrap_or_else(Self::empty_scratch);
        let (rows, cols) = self.shape();
        let source = self.as_data_slice();
        let dst = out.overwrite_cells(cols, rows, || source[0].clone());
        let tile_bytes = transpose_tile_bytes(choice);
        transpose_blocked(rows, cols, tile_bytes, dst, |col, top, out| {
            let mut at = top * cols + col;
            for cell in out {
                cell.clone_from(&source[at]);
                at += cols;
            }
        });
        out
    }

    /// Converts this dense matrix into a [`SpFieldMatrix<F>`](crate::field::sparse_matrix::SpFieldMatrix),
    /// keeping only the non-zero entries. The returned matrix is in CSR
    /// layout with column indices sorted ascending within each row.
    pub fn to_sparse(&self) -> crate::field::sparse_matrix::SpFieldMatrix<F> {
        crate::field::sparse_matrix::SpFieldMatrix::from_dense(self)
    }

    /// Returns a lazy transpose proxy borrowing `self`.
    pub fn t(&self) -> Transposed<&Self> {
        Transposed(self)
    }

    /// Returns the diagonal, of length `min(rows, cols)`.
    pub fn diag(&self) -> FieldVec<F> {
        let n = self.rows.min(self.cols);
        (0..n)
            .map(|i| self.data.vec().get(i * self.cols + i).clone())
            .collect()
    }

    /// Sum of the diagonal entries.
    ///
    /// Elements the algorithm does not read are not validated.
    ///
    /// # Panics
    ///
    /// Panics if the matrix is empty.
    pub fn trace(&self) -> F {
        assert!(!self.is_empty(), "FieldMatrix::trace: matrix is empty");
        let n = self.rows.min(self.cols);
        let mut acc = self.data.vec().get(0).clone();
        for i in 1..n {
            acc += self.data.vec().get(i * self.cols + i);
        }
        acc
    }

    /// Returns `true` if `self == self.transpose()`.
    pub fn is_symmetric(&self) -> bool {
        if self.rows != self.cols {
            return false;
        }
        let data = self.data.vec();
        for i in 0..self.rows {
            for j in (i + 1)..self.cols {
                if data.get(i * self.cols + j) != data.get(j * self.cols + i) {
                    return false;
                }
            }
        }
        true
    }

    /// Computes `y = A · x`.
    ///
    /// # Panics
    ///
    /// Panics if `x.len() != self.cols()`, or if `self.rows() > 0`,
    /// `self.cols() == 0` and `F::zero_hint()` is `None`.
    pub fn matvec(&self, x: &FieldVec<F>) -> FieldVec<F> {
        assert_eq!(
            x.len(),
            self.cols,
            "FieldMatrix::matvec: x.len() ({}) != cols ({})",
            x.len(),
            self.cols
        );
        if self.rows == 0 {
            return FieldVec::new();
        }
        if let (Some(left), Some(right)) = (self.as_data_slice().first(), x.as_slice().first()) {
            let mut y = Vec::new();
            for row in self.as_data_slice().chunks_exact(self.cols) {
                let Some(sum) = F::try_one_policy_dot_product(left, right, row, x.as_slice())
                else {
                    break;
                };
                if y.is_empty() {
                    y.reserve_exact(self.rows);
                }
                y.push(sum);
            }
            if y.len() == self.rows {
                return y.into();
            }
        }
        if let Some(w) = mixed_slices([self.as_data_slice(), x.as_slice()]) {
            return self.rebind_like(w).matvec_resolved(&x.rebind_like(w));
        }
        self.matvec_resolved(x)
    }

    pub(super) fn matvec_resolved(&self, x: &FieldVec<F>) -> FieldVec<F> {
        // A zero without `F: ConstField`: from `x[0]` when `cols > 0`, else
        // from `F::zero_hint()`.
        let zero: F = if self.cols > 0 {
            x.as_slice()[0].zero_like()
        } else if let Some(z) = F::zero_hint() {
            z
        } else {
            panic!(
                "FieldMatrix::matvec: producing length-{} zero vector from \
                 ({}×0) matrix requires a zero witness; use F: ConstField \
                 or ensure the matrix has at least one column",
                self.rows, self.rows
            );
        };
        // Runtime fields have no whole-product kernel, so their rows need no
        // zeros to write over.
        if F::zero_hint().is_none() {
            return self
                .as_data_slice()
                .chunks_exact(self.cols)
                .map(|row| crate::field::vec::dot_product_slices(row, x.as_slice(), &zero))
                .collect();
        }
        let mut y: FieldVec<F> = FieldVec::zeros_from(self.rows, &zero);
        if self.cols > 0
            && F::try_simd_matvec(
                self.as_data_slice(),
                x.as_slice(),
                self.rows,
                self.cols,
                y.as_mut_slice(),
            )
        {
            return y;
        }
        // The delayed-reduction dot-product kernel serves large-prime fields
        // and GF(2^m) through one code path.
        for r in 0..self.rows {
            let row = &self.as_data_slice()[r * self.cols..(r + 1) * self.cols];
            y.set(
                r,
                crate::field::vec::dot_product_slices(row, x.as_slice(), &zero),
            );
        }
        y
    }

    /// Computes `y = Aᵀ · x`.
    ///
    /// # Panics
    ///
    /// Panics if `x.len() != self.rows()`, or if `self.rows() == 0`,
    /// `self.cols() > 0` and `F::zero_hint()` is `None`.
    ///
    /// # Complexity
    ///
    /// O(rows · cols) multiply-adds, plus one transposed copy of `self`.
    pub fn matvec_transpose(&self, x: &FieldVec<F>) -> FieldVec<F> {
        self.matvec_transpose_dispatch(Routes::AUTOMATIC, x)
    }

    pub(crate) fn matvec_transpose_dispatch(&self, choice: Routes, x: &FieldVec<F>) -> FieldVec<F> {
        assert_eq!(
            x.len(),
            self.rows,
            "FieldMatrix::matvec_transpose: x.len() ({}) != rows ({})",
            x.len(),
            self.rows
        );
        if self.cols == 0 {
            return FieldVec::new();
        }
        if let Some(w) = mixed_slices([self.as_data_slice(), x.as_slice()]) {
            return self
                .rebind_like(w)
                .matvec_transpose_resolved(choice, &x.rebind_like(w));
        }
        self.matvec_transpose_resolved(choice, x)
    }

    fn matvec_transpose_resolved(&self, choice: Routes, x: &FieldVec<F>) -> FieldVec<F> {
        // The zero witness follows the rule of `matvec`.
        let zero: F = if self.rows > 0 {
            x.as_slice()[0].zero_like()
        } else if let Some(z) = F::zero_hint() {
            z
        } else {
            panic!(
                "FieldMatrix::matvec_transpose: producing length-{} zero \
                 vector from (0×{}) matrix requires a zero witness; use \
                 F: ConstField or ensure the matrix has at least one row",
                self.cols, self.cols
            );
        };
        let mut y: FieldVec<F> = FieldVec::zeros_from(self.cols, &zero);
        // Dot products over the transposed copy keep both operands contiguous
        // for the delayed-reduction kernel.
        let self_t = self.transpose_reusing(choice, None);
        for j in 0..self.cols {
            let row = &self_t.as_data_slice()[j * self_t.cols..(j + 1) * self_t.cols];
            y.set(
                j,
                crate::field::vec::dot_product_slices(row, x.as_slice(), &zero),
            );
        }
        y
    }
}

impl<F: FiniteField> MatrixLike<F> for FieldMatrix<F> {
    type Owned = FieldMatrix<F>;

    #[inline]
    fn rows(&self) -> usize {
        FieldMatrix::rows(self)
    }

    #[inline]
    fn cols(&self) -> usize {
        FieldMatrix::cols(self)
    }

    #[inline]
    fn get(&self, row: usize, col: usize) -> F {
        FieldMatrix::get(self, row, col)
    }

    fn visit_leaves(&self, leaf: &mut dyn FnMut(&[F])) {
        leaf(self.as_data_slice());
    }

    #[inline]
    fn stored_row(&self, row: usize) -> Option<&[F]> {
        Some(&self.as_data_slice()[row * self.cols..][..self.cols])
    }

    #[inline]
    fn transpose(&self) -> Self {
        FieldMatrix::transpose(self)
    }
}

impl<F: FiniteField> MatrixLikeMut<F> for FieldMatrix<F> {
    #[inline]
    fn set(&mut self, row: usize, col: usize, v: F) {
        FieldMatrix::set(self, row, col, v);
    }

    #[inline]
    fn swap_rows(&mut self, r1: usize, r2: usize) {
        FieldMatrix::swap_rows(self, r1, r2);
    }
}

/// Zero-copy immutable submatrix view.
///
/// A `MatView` borrows a rectangular window of a parent [`FieldMatrix`].
/// Rows are contiguous in memory; stepping between rows uses the parent's
/// full row stride (`parent_cols`) so views over column ranges remain
/// aligned to the parent's row-major layout.
#[derive(Debug)]
pub struct MatView<'a, F> {
    data: &'a [F],
    parent_cols: usize,
    row_offset: usize,
    col_offset: usize,
    rows: usize,
    cols: usize,
}

impl<'a, F: FiniteField> MatView<'a, F> {
    pub(crate) fn from_rows(data: &'a [F], cols: usize) -> Self {
        let rows = data.len() / cols;
        Self {
            data,
            parent_cols: cols,
            row_offset: 0,
            col_offset: 0,
            rows,
            cols,
        }
    }

    /// Number of rows in the view.
    #[inline]
    pub fn rows(&self) -> usize {
        self.rows
    }

    /// Number of columns in the view.
    #[inline]
    pub fn cols(&self) -> usize {
        self.cols
    }

    /// Element at `(r, c)`, relative to the view's origin.
    ///
    /// # Panics
    ///
    /// Panics if `r >= self.rows()` or `c >= self.cols()`.
    pub fn get(&self, r: usize, c: usize) -> F {
        assert!(r < self.rows && c < self.cols, "MatView::get out of bounds");
        self.data[(self.row_offset + r) * self.parent_cols + self.col_offset + c].clone()
    }

    #[inline]
    pub(crate) fn row_slice(&self, r: usize) -> &[F] {
        assert!(
            r < self.rows,
            "MatView::row_slice index {} out of bounds (rows={})",
            r,
            self.rows
        );
        let start = (self.row_offset + r) * self.parent_cols + self.col_offset;
        &self.data[start..start + self.cols]
    }

    /// Materialises this view into a freshly allocated [`FieldMatrix<F>`].
    pub fn to_owned(&self) -> FieldMatrix<F> {
        #[cfg(test)]
        FIELDMATRIX_NEW_COUNT.with(|c| c.set(c.get() + 1));
        if self.rows == 0 || self.cols == 0 {
            return FieldMatrix::from_raw_parts(self.rows, self.cols, FieldVec::new());
        }
        let mut data = FieldVec::with_capacity(self.rows * self.cols);
        for r in 0..self.rows {
            for c in 0..self.cols {
                let idx = (self.row_offset + r) * self.parent_cols + self.col_offset + c;
                data.push(self.data[idx].clone());
            }
        }
        FieldMatrix::from_raw_parts(self.rows, self.cols, data)
    }

    /// Returns a sub-view restricted to the rectangle `(rows, cols)`.
    ///
    /// # Panics
    ///
    /// Panics if either range exceeds the view's dimensions.
    pub fn submat(
        &self,
        rows: impl RangeBounds<usize>,
        cols: impl RangeBounds<usize>,
    ) -> MatView<'_, F> {
        let (r0, r1) = resolve_range(rows, self.rows);
        let (c0, c1) = resolve_range(cols, self.cols);
        MatView {
            data: self.data,
            parent_cols: self.parent_cols,
            row_offset: self.row_offset + r0,
            col_offset: self.col_offset + c0,
            rows: r1 - r0,
            cols: c1 - c0,
        }
    }
}

impl<F: FiniteField> MatrixLike<F> for MatView<'_, F> {
    type Owned = FieldMatrix<F>;

    #[inline]
    fn rows(&self) -> usize {
        self.rows
    }

    #[inline]
    fn cols(&self) -> usize {
        self.cols
    }

    #[inline]
    fn get(&self, row: usize, col: usize) -> F {
        MatView::get(self, row, col)
    }

    fn visit_leaves(&self, leaf: &mut dyn FnMut(&[F])) {
        (0..self.rows).for_each(|row| leaf(self.row_slice(row)));
    }

    #[inline]
    fn stored_row(&self, row: usize) -> Option<&[F]> {
        Some(self.row_slice(row))
    }

    fn transpose(&self) -> FieldMatrix<F> {
        // A MatView borrows a row-major slice; the transpose cannot be
        // expressed as another borrowed view without physically moving the
        // data. Materialise an owned FieldMatrix and return its transpose.
        self.to_owned().transpose()
    }
}

/// Zero-copy mutable submatrix view.
///
/// A `MatViewMut` borrows a rectangular window of a parent [`FieldMatrix`]
/// with exclusive write access. Like [`MatView`], rows are contiguous in
/// memory and stepping between rows uses the parent's row stride.
#[derive(Debug)]
pub struct MatViewMut<'a, F> {
    data: &'a mut [F],
    parent_cols: usize,
    row_offset: usize,
    col_offset: usize,
    rows: usize,
    cols: usize,
}

impl<'a, F: FiniteField> MatViewMut<'a, F> {
    pub(crate) fn from_rows(data: &'a mut [F], cols: usize) -> Self {
        let rows = data.len() / cols;
        Self {
            data,
            parent_cols: cols,
            row_offset: 0,
            col_offset: 0,
            rows,
            cols,
        }
    }

    /// Row count.
    #[inline]
    pub fn rows(&self) -> usize {
        self.rows
    }

    /// Column count.
    #[inline]
    pub fn cols(&self) -> usize {
        self.cols
    }

    /// Element at `(r, c)`, relative to the view's origin.
    ///
    /// # Panics
    ///
    /// Panics if `r >= self.rows()` or `c >= self.cols()`.
    pub fn get(&self, r: usize, c: usize) -> F {
        assert!(
            r < self.rows && c < self.cols,
            "MatViewMut::get out of bounds"
        );
        self.data[(self.row_offset + r) * self.parent_cols + self.col_offset + c].clone()
    }

    /// The entry that [`get`](Self::get) clones.
    #[inline]
    pub(crate) fn entry(&self, r: usize, c: usize) -> &F {
        assert!(
            r < self.rows && c < self.cols,
            "MatViewMut::entry out of bounds"
        );
        &self.data[(self.row_offset + r) * self.parent_cols + self.col_offset + c]
    }

    /// Writes `v` at `(r, c)`.
    ///
    /// # Panics
    ///
    /// Panics if `r >= self.rows()` or `c >= self.cols()`.
    pub fn set(&mut self, r: usize, c: usize, v: F) {
        assert!(
            r < self.rows && c < self.cols,
            "MatViewMut::set out of bounds"
        );
        let idx = (self.row_offset + r) * self.parent_cols + self.col_offset + c;
        self.data[idx] = v;
    }

    pub(crate) fn row_slice_mut(&mut self, r: usize) -> &mut [F] {
        assert!(r < self.rows);
        let start = (self.row_offset + r) * self.parent_cols + self.col_offset;
        &mut self.data[start..start + self.cols]
    }

    /// Fills every cell of the view with `value`.
    pub fn fill(&mut self, value: F) {
        for r in 0..self.rows {
            for c in 0..self.cols {
                let idx = (self.row_offset + r) * self.parent_cols + self.col_offset + c;
                self.data[idx] = value.clone();
            }
        }
    }

    /// Copies every entry of `src` into this view.
    ///
    /// # Panics
    ///
    /// Panics if `src.shape() != self.shape()`.
    pub fn assign(&mut self, src: &FieldMatrix<F>) {
        assert_eq!(src.rows(), self.rows, "assign: row count mismatch");
        assert_eq!(src.cols(), self.cols, "assign: col count mismatch");
        for r in 0..self.rows {
            for c in 0..self.cols {
                let idx = (self.row_offset + r) * self.parent_cols + self.col_offset + c;
                self.data[idx] = src.get(r, c);
            }
        }
    }

    /// Swaps rows `r1` and `r2` within the view.
    ///
    /// # Panics
    ///
    /// Panics if either index is out of range for the view.
    pub fn swap_rows(&mut self, r1: usize, r2: usize) {
        assert!(r1 < self.rows && r2 < self.rows, "swap_rows out of bounds");
        if r1 == r2 {
            return;
        }
        for c in 0..self.cols {
            let i1 = (self.row_offset + r1) * self.parent_cols + self.col_offset + c;
            let i2 = (self.row_offset + r2) * self.parent_cols + self.col_offset + c;
            self.data.swap(i1, i2);
        }
    }

    /// Materialises this mutable view into a freshly allocated
    /// [`FieldMatrix<F>`].
    pub fn to_owned(&self) -> FieldMatrix<F> {
        #[cfg(test)]
        FIELDMATRIX_NEW_COUNT.with(|c| c.set(c.get() + 1));
        if self.rows == 0 || self.cols == 0 {
            return FieldMatrix::from_raw_parts(self.rows, self.cols, FieldVec::new());
        }
        let mut data = FieldVec::with_capacity(self.rows * self.cols);
        for r in 0..self.rows {
            for c in 0..self.cols {
                let idx = (self.row_offset + r) * self.parent_cols + self.col_offset + c;
                data.push(self.data[idx].clone());
            }
        }
        FieldMatrix::from_raw_parts(self.rows, self.cols, data)
    }

    /// Returns a mutable sub-view restricted to the rectangle `(rows, cols)`.
    ///
    /// # Panics
    ///
    /// Panics if either range exceeds the view's dimensions.
    pub fn submat_mut(
        &mut self,
        rows: impl RangeBounds<usize>,
        cols: impl RangeBounds<usize>,
    ) -> MatViewMut<'_, F> {
        let (r0, r1) = resolve_range(rows, self.rows);
        let (c0, c1) = resolve_range(cols, self.cols);
        MatViewMut {
            data: self.data,
            parent_cols: self.parent_cols,
            row_offset: self.row_offset + r0,
            col_offset: self.col_offset + c0,
            rows: r1 - r0,
            cols: c1 - c0,
        }
    }

    /// Returns an immutable sub-view restricted to `(rows, cols)`.
    ///
    /// # Panics
    ///
    /// Panics if either range exceeds the view's dimensions.
    pub fn submat(
        &self,
        rows: impl RangeBounds<usize>,
        cols: impl RangeBounds<usize>,
    ) -> MatView<'_, F> {
        let (r0, r1) = resolve_range(rows, self.rows);
        let (c0, c1) = resolve_range(cols, self.cols);
        MatView {
            data: self.data,
            parent_cols: self.parent_cols,
            row_offset: self.row_offset + r0,
            col_offset: self.col_offset + c0,
            rows: r1 - r0,
            cols: c1 - c0,
        }
    }

    /// Reborrows this mutable view as an immutable view over the same
    /// rectangle.
    pub fn as_view(&self) -> MatView<'_, F> {
        MatView {
            data: self.data,
            parent_cols: self.parent_cols,
            row_offset: self.row_offset,
            col_offset: self.col_offset,
            rows: self.rows,
            cols: self.cols,
        }
    }

    /// Splits the view at row `mid`, consuming `self`, into disjoint mutable
    /// views `(top, bot)` over rows `0..mid` and `mid..rows`.
    ///
    /// # Panics
    ///
    /// Panics if `mid > self.rows()`.
    pub fn split_rows_mut(self, mid: usize) -> (MatViewMut<'a, F>, MatViewMut<'a, F>) {
        assert!(
            mid <= self.rows,
            "split_rows_mut: mid ({}) > rows ({})",
            mid,
            self.rows
        );
        let split_index = (self.row_offset + mid) * self.parent_cols;
        let (top_data, bot_data) = self.data.split_at_mut(split_index);
        let top = MatViewMut {
            data: top_data,
            parent_cols: self.parent_cols,
            row_offset: self.row_offset,
            col_offset: self.col_offset,
            rows: mid,
            cols: self.cols,
        };
        let bot = MatViewMut {
            data: bot_data,
            parent_cols: self.parent_cols,
            row_offset: 0,
            col_offset: self.col_offset,
            rows: self.rows - mid,
            cols: self.cols,
        };
        (top, bot)
    }

    /// Reborrows this mutable view with a shorter lifetime, so a callee can
    /// take a `MatViewMut` without consuming the outer borrow.
    pub fn reborrow(&mut self) -> MatViewMut<'_, F> {
        MatViewMut {
            data: self.data,
            parent_cols: self.parent_cols,
            row_offset: self.row_offset,
            col_offset: self.col_offset,
            rows: self.rows,
            cols: self.cols,
        }
    }

    /// The parent backing slice with this view's
    /// `(parent_cols, row_offset, col_offset, rows, cols)`.
    #[doc(hidden)]
    #[inline]
    pub(crate) fn raw_parts_mut(&mut self) -> (&mut [F], usize, usize, usize, usize, usize) {
        (
            self.data,
            self.parent_cols,
            self.row_offset,
            self.col_offset,
            self.rows,
            self.cols,
        )
    }
}

impl<F: FiniteField> MatrixLike<F> for MatViewMut<'_, F> {
    type Owned = FieldMatrix<F>;

    #[inline]
    fn rows(&self) -> usize {
        self.rows
    }

    #[inline]
    fn cols(&self) -> usize {
        self.cols
    }

    #[inline]
    fn get(&self, row: usize, col: usize) -> F {
        MatViewMut::get(self, row, col)
    }

    fn visit_leaves(&self, leaf: &mut dyn FnMut(&[F])) {
        self.as_view().visit_leaves(leaf);
    }

    fn transpose(&self) -> FieldMatrix<F> {
        // A `MatViewMut` borrows a row-major slice; the transpose cannot be
        // expressed as another borrowed view without physically moving the
        // data. Materialise an owned `FieldMatrix` and return its transpose.
        self.to_owned().transpose()
    }
}

impl<F: FiniteField> MatrixLikeMut<F> for MatViewMut<'_, F> {
    #[inline]
    fn set(&mut self, row: usize, col: usize, v: F) {
        MatViewMut::set(self, row, col, v);
    }

    #[inline]
    fn swap_rows(&mut self, r1: usize, r2: usize) {
        MatViewMut::swap_rows(self, r1, r2);
    }
}

/// Zero-copy strided view of a single column.
///
/// `ColView` is returned by [`FieldMatrix::col`] and borrows the parent's
/// backing slice with a stride of `parent.cols()`.
#[derive(Debug, Clone, Copy)]
pub struct ColView<'a, F> {
    data: &'a [F],
    start: usize,
    stride: usize,
    len: usize,
}

impl<'a, F: FiniteField> ColView<'a, F> {
    /// Number of elements in the column.
    #[inline]
    pub fn len(&self) -> usize {
        self.len
    }

    /// Returns `true` if the column is empty.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Element at position `i` along the column.
    ///
    /// # Panics
    ///
    /// Panics if `i >= self.len()`.
    pub fn get(&self, i: usize) -> F {
        assert!(i < self.len, "ColView::get index {} out of bounds", i);
        self.data[self.start + i * self.stride].clone()
    }

    /// Iterator over references to each column element.
    pub fn iter(&self) -> impl Iterator<Item = &'a F> {
        let data = self.data;
        let start = self.start;
        let stride = self.stride;
        (0..self.len).map(move |i| &data[start + i * stride])
    }
}

impl<F: FiniteField> Index<(usize, usize)> for FieldMatrix<F> {
    type Output = F;

    /// Read access `m[(r, c)]`. Panics on out-of-range indices.
    fn index(&self, (r, c): (usize, usize)) -> &F {
        assert!(
            r < self.rows && c < self.cols,
            "FieldMatrix index out of bounds"
        );
        self.data.vec().get(r * self.cols + c)
    }
}

impl<F: FiniteField + fmt::Display> fmt::Display for FieldMatrix<F> {
    /// Formats the matrix with Unicode brackets matching
    /// [`BitMatrix::Display`](crate::matrix::BitMatrix).
    ///
    /// Each column is right-padded to the width of the widest element in
    /// that column so that entries line up vertically.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_empty() {
            return write!(f, "[ ]");
        }
        let rendered: Vec<Vec<String>> = (0..self.rows)
            .map(|r| {
                (0..self.cols)
                    .map(|c| format!("{}", self.data.vec().get(r * self.cols + c)))
                    .collect()
            })
            .collect();
        let col_widths: Vec<usize> = (0..self.cols)
            .map(|c| rendered.iter().map(|row| row[c].len()).max().unwrap_or(0))
            .collect();
        let border_width: usize =
            col_widths.iter().sum::<usize>() + (self.cols).max(1) /* interleaving spaces */ + 1;
        writeln!(f, "  ┌{}┐", " ".repeat(border_width))?;
        for row in &rendered {
            write!(f, "  │ ")?;
            for (c, cell) in row.iter().enumerate() {
                write!(f, "{:>w$}", cell, w = col_widths[c])?;
                if c < self.cols - 1 {
                    write!(f, " ")?;
                }
            }
            writeln!(f, " │")?;
        }
        write!(f, "  └{}┘", " ".repeat(border_width))
    }
}

// The `Add`, `Sub`, `Neg` and `Mul` operator overloads live in
// `crate::field::expr` and return proxy types, so `&a * &b + &c` fuses into
// one kernel call at evaluation.

/// The `(row, column)` tile pair of the per-cell GEMM loops for an
/// `m × k` by `k × n` product over `F`.
///
/// One tile reads `row` rows of `A` and `column` rows of `Bᵀ`, each `k`
/// elements long. The side `T = max(1, ⌊L2 / (4·k·s)⌋)`, with `s` the size of
/// `F`, lets an `A` block and a `Bᵀ` block of `T` rows share half of the
/// per-core L2; each extent is clamped to its dimension and kept positive.
#[cfg(any(test, feature = "test-support"))]
#[must_use]
pub fn structural_gemm_tiles<F>(m: usize, k: usize, n: usize) -> (usize, usize) {
    gemm_tiles::<F>(m, k, n)
}

// Carry the clipped end across tiles. A separate step count can spill into the dot loop.
pub(super) fn gemm_column_tiles(len: usize, tile: usize) -> impl Iterator<Item = (usize, usize)> {
    let mut end = 0usize;
    std::iter::from_fn(move || {
        if end >= len {
            return None;
        }
        let start = end;
        end = start.saturating_add(tile).min(len);
        Some((start, end))
    })
}

// Out of line: inlined, its arithmetic on `k` changes the register
// allocation of the bodies' dot loops.
#[inline(never)]
pub(crate) fn gemm_tiles<F>(m: usize, k: usize, n: usize) -> (usize, usize) {
    gemm_tile_pair(crate::tuning::host_caches().l2, size_of::<F>(), m, k, n)
}

fn gemm_tile_pair(l2: usize, element_bytes: usize, m: usize, k: usize, n: usize) -> (usize, usize) {
    let block_row_bytes = 4usize
        .saturating_mul(k.max(1))
        .saturating_mul(element_bytes.max(1));
    let side = (l2 / block_row_bytes).max(1);
    (side.min(m).max(1), side.min(n).max(1))
}

/// Conservative default for the tuning-profile field
/// `gemm.axpy_fast_path_min_volume`: the smallest work volume `m · k · n` at
/// which fused and overwrite views and packed triangle inner updates offer a
/// whole-product kernel.
pub(crate) const GEMM_AXPY_FAST_PATH_THRESHOLD: usize = 16 * 16 * 16;

/// The selected volume arm of the crate-private `gemm_axpy_with_workspace`
/// dispatcher.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GemmAxpyRoute {
    /// Use the per-cell dot-product traversal.
    PerCell,
    /// Use a whole-product field kernel, including coefficient panels.
    WholeGemm,
}

/// Reports the fused route for a panel carrier, field sample, shape and
/// threshold. Structural admission requires an immediate-base whole-product
/// kernel because it amortises the gather, Karatsuba recombination and fold.
#[cfg(not(verify_lean))]
#[must_use]
pub fn fused_gemm_axpy_route<F: PanelCarrier>(
    sample: &F,
    m: usize,
    k: usize,
    n: usize,
    threshold: PanelThreshold,
) -> GemmAxpyRoute {
    match fused_panel_route(sample, m, k, n, threshold) {
        PanelRoute::Generic => GemmAxpyRoute::PerCell,
        PanelRoute::Panels { .. } => GemmAxpyRoute::WholeGemm,
    }
}

/// Reports the whole-GEMM volume arm for fused and overwrite views and
/// packed triangle inner updates for an `m × k` by `k × n` product. The fused
/// byte update over GF(2^8) is admitted against the route its declined update
/// takes, so it replaces the whole product of this arm on the carriers that
/// offer it; the threshold enters its admission in no other way.
///
/// The work volume `m · k · n` is compared without overflow against the active
/// `gemm.axpy_fast_path_min_volume` threshold. Field capability remains a separate
/// dispatcher condition: a field without a whole-GEMM kernel follows the
/// per-cell implementation even when this reporter returns
/// [`GemmAxpyRoute::WholeGemm`]. This type-independent query does not predict
/// whether a panel carrier takes the fused panel route; use
/// [`fused_gemm_axpy_route`] for that field-specific decision.
#[must_use]
pub fn gemm_axpy_route(m: usize, k: usize, n: usize) -> GemmAxpyRoute {
    gemm_axpy_route_resolved(
        crate::tuning::active().gemm().axpy_fast_path_min_volume(),
        m,
        k,
        n,
    )
}

fn gemm_axpy_route_resolved(
    axpy_fast_path_min_volume: usize,
    m: usize,
    k: usize,
    n: usize,
) -> GemmAxpyRoute {
    // Saturation preserves the comparison against a usize threshold, and a
    // later zero factor still makes the volume zero.
    let volume = m.saturating_mul(k).saturating_mul(n);
    if volume >= axpy_fast_path_min_volume {
        GemmAxpyRoute::WholeGemm
    } else {
        GemmAxpyRoute::PerCell
    }
}

/// A production blocked loop that consumes the GEMM tiles.
#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(usize)]
pub enum GemmTileSite {
    /// The owning [`gemm`] kernel.
    MatrixGemm,
    /// The view-writing `gemm_into_view` kernel.
    MatrixGemmIntoView,
    /// The fused `gemm_axpy_with_workspace` kernel.
    MatrixGemmAxpyIntoView,
    /// The implicit-diagonal `gemm_axpy_into_view_diag` kernel.
    MatrixGemmAxpyIntoViewDiag,
    /// The expression evaluator's concrete GEMM-plus-beta kernel.
    ExprGemmWithBeta,
    /// The expression evaluator's concrete transposed-left GEMM kernel.
    ExprGemmTransA,
    /// The expression evaluator's concrete transposed-left fused kernel.
    ExprGemmTransAWithBeta,
}

#[cfg(not(any(test, feature = "test-support")))]
#[derive(Clone, Copy)]
#[repr(usize)]
pub(crate) enum GemmTileSite {
    MatrixGemm,
    MatrixGemmIntoView,
    MatrixGemmAxpyIntoView,
    MatrixGemmAxpyIntoViewDiag,
    ExprGemmWithBeta,
    ExprGemmTransA,
    ExprGemmTransAWithBeta,
}

#[cfg(any(test, feature = "test-support"))]
impl GemmTileSite {
    /// Every production blocked-loop selection site, in stable display order.
    pub const ALL: [Self; 7] = [
        Self::MatrixGemm,
        Self::MatrixGemmIntoView,
        Self::MatrixGemmAxpyIntoView,
        Self::MatrixGemmAxpyIntoViewDiag,
        Self::ExprGemmWithBeta,
        Self::ExprGemmTransA,
        Self::ExprGemmTransAWithBeta,
    ];
}

/// Compile-time policy for test-support execution observations.
///
/// The computational kernels are generic over this zero-sized policy so a
/// calibration timing adapter can instantiate the production body without
/// observation writes. Ordinary entry points use
/// [`RecordObservations`]; in builds without test support its methods compile
/// to no-ops.
pub(crate) trait ObservationPolicy {
    const ENABLED: bool = false;
    #[inline(always)]
    fn gemm_tiles(_site: GemmTileSite, _row_tile: usize, _col_tile: usize) {}

    #[inline(always)]
    fn gemm_axpy_route(_route: GemmAxpyRoute) {}

    #[inline(always)]
    fn triangular_route(
        _base_case_max_dim: usize,
        _route: crate::field::triangular::TriangularRoute,
    ) {
    }

    #[inline(always)]
    fn trsm_panel_rows(_rows: usize) {}

    #[inline(always)]
    fn ple_panel_cols(_cols: usize) {}

    #[inline(always)]
    fn ple_base_route(_scalar_base_max_cols: usize, _route: crate::field::ple::PleBaseRoute) {}
}

/// Observation policy used by ordinary public entry points.
pub(crate) struct RecordObservations;

impl ObservationPolicy for RecordObservations {
    const ENABLED: bool = true;
    #[inline(always)]
    fn gemm_tiles(site: GemmTileSite, row_tile: usize, col_tile: usize) {
        #[cfg(any(test, feature = "test-support"))]
        record_gemm_tiles(site, row_tile, col_tile);
        #[cfg(not(any(test, feature = "test-support")))]
        let _ = (site, row_tile, col_tile);
    }

    #[inline(always)]
    fn gemm_axpy_route(route: GemmAxpyRoute) {
        #[cfg(any(test, feature = "test-support"))]
        record_gemm_axpy_dispatch_route(route);
        #[cfg(not(any(test, feature = "test-support")))]
        let _ = route;
    }

    #[inline(always)]
    fn triangular_route(
        base_case_max_dim: usize,
        route: crate::field::triangular::TriangularRoute,
    ) {
        #[cfg(any(test, feature = "test-support"))]
        crate::field::triangular::record_triangular_route(base_case_max_dim, route);
        #[cfg(not(any(test, feature = "test-support")))]
        let _ = (base_case_max_dim, route);
    }

    #[inline(always)]
    fn trsm_panel_rows(rows: usize) {
        #[cfg(any(test, feature = "test-support"))]
        crate::field::triangular::record_trsm_panel_rows(rows);
        #[cfg(not(any(test, feature = "test-support")))]
        let _ = rows;
    }

    #[inline(always)]
    fn ple_panel_cols(cols: usize) {
        #[cfg(any(test, feature = "test-support"))]
        crate::field::ple::record_ple_panel_cols(cols);
        #[cfg(not(any(test, feature = "test-support")))]
        let _ = cols;
    }

    #[inline(always)]
    fn ple_base_route(scalar_base_max_cols: usize, route: crate::field::ple::PleBaseRoute) {
        #[cfg(any(test, feature = "test-support"))]
        crate::field::ple::record_ple_base_route(scalar_base_max_cols, route);
        #[cfg(not(any(test, feature = "test-support")))]
        let _ = (scalar_base_max_cols, route);
    }
}

/// Observation-free specialization used by calibration timing adapters.
pub(crate) struct QuietObservations;

impl ObservationPolicy for QuietObservations {}

#[cfg(any(test, feature = "test-support"))]
static FORCED_GEMM_TASK_ROWS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// Forces the output rows per task of GF(2^8) byte and Mersenne-31 GEMM, and
/// of small-prime base-product batches through their concatenated rows, for
/// the whole process; `None` restores the grain derived from the shape,
/// caches and pool width.
///
/// Row-partition tests use it. Runtime tuning profiles carry no row grain.
/// A single worker still runs serially. Inside a parallel product batch, byte
/// products stay serial, and Mersenne-31 and a nested small-prime batch use
/// at most their worker share.
#[cfg(any(test, feature = "test-support"))]
pub fn force_gemm_task_rows(rows: Option<std::num::NonZeroUsize>) {
    FORCED_GEMM_TASK_ROWS.store(
        rows.map_or(0, std::num::NonZeroUsize::get),
        std::sync::atomic::Ordering::Relaxed,
    );
}

/// The rows per task `force_gemm_task_rows` set, or `None` without `test-support`.
#[cfg(all(any(feature = "parallel", feature = "simd"), not(verify_lean)))]
#[inline]
pub(crate) fn forced_gemm_task_rows() -> Option<std::num::NonZeroUsize> {
    #[cfg(any(test, feature = "test-support"))]
    {
        std::num::NonZeroUsize::new(
            FORCED_GEMM_TASK_ROWS.load(std::sync::atomic::Ordering::Relaxed),
        )
    }
    #[cfg(not(any(test, feature = "test-support")))]
    {
        None
    }
}

/// A tile pair observed at one production blocked-loop site.
#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GemmTileObservation {
    /// Production loop that consumed the tile pair.
    pub site: GemmTileSite,
    /// Row-tile extent consumed by that loop.
    pub row_tile: usize,
    /// Column-tile extent consumed by that loop.
    pub col_tile: usize,
}

/// Execution observations of one [`observe_gemm`] call: the tile pair each
/// production blocked-loop site consumed, the last prime-field GEMM arm that
/// ran and the largest executed and packed depths of the prime cascades,
/// including base products that ran on pool workers, and the row tasks of the
/// last small-prime base-product row split.
#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct GemmObservation {
    #[cfg(test)]
    pub(crate) signed_fold: Option<bool>,
    #[cfg(test)]
    pub(crate) byte_register_block: Option<bool>,
    #[cfg(test)]
    pub(crate) right_stride: Option<usize>,
    #[cfg(test)]
    pub(crate) byte_panel_cols: Option<usize>,
    #[cfg(test)]
    pub(crate) transpose_tile: Option<usize>,
    #[cfg(test)]
    pub(crate) krylov_width: Option<usize>,
    #[cfg(all(test, feature = "simd"))]
    pub(crate) resident_factor: bool,
    tiles: [Option<(usize, usize)>; GemmTileSite::ALL.len()],
    #[cfg(feature = "simd")]
    pub(crate) prime_route: Option<crate::gfp::simd_ops::PrimeGemmRoute>,
    #[cfg(feature = "simd")]
    pub(crate) prime_depth: Option<usize>,
    #[cfg(feature = "simd")]
    pub(crate) prime_packed_depth: Option<usize>,
    #[cfg(feature = "simd")]
    pub(crate) base_row_tasks: Option<usize>,
    #[cfg(feature = "simd")]
    pub(crate) base_task_rows: Option<usize>,
}

#[cfg(any(test, feature = "test-support"))]
impl GemmObservation {
    /// The tile pairs observed at production blocked-loop sites, in
    /// [`GemmTileSite::ALL`] order; sites the call did not reach are absent.
    #[must_use]
    pub fn tiles(&self) -> Vec<GemmTileObservation> {
        GemmTileSite::ALL
            .into_iter()
            .filter_map(|site| {
                self.tiles[site as usize].map(|(row_tile, col_tile)| GemmTileObservation {
                    site,
                    row_tile,
                    col_tile,
                })
            })
            .collect()
    }

    /// The arm of the last prime-field GEMM dispatch that ran a kernel, or
    /// `None` when none did. Products that ran concurrently count in their
    /// submission order.
    #[cfg(feature = "simd")]
    #[must_use]
    pub fn prime_route(&self) -> Option<crate::gfp::simd_ops::PrimeGemmRoute> {
        self.prime_route
    }

    /// The most k-axis steps a prime-field cascade kernel accumulated in one
    /// pass: the requested depth after its limits by the inner dimension, the
    /// exactness bound and the cache chunk of the consumer. The consumers are
    /// the byte-prime and medium Schur updates, the medium f64 product, the
    /// block Krylov product and resident prime elimination. `None` when none
    /// ran.
    #[cfg(feature = "simd")]
    #[must_use]
    pub fn prime_depth(&self) -> Option<usize> {
        self.prime_depth
    }

    /// The most k-axis steps a Schur update or resident prime elimination
    /// packed at a time. A packed byte-prime panel can span several passes of
    /// [`Self::prime_depth`] steps. `None` when neither ran; the medium f64
    /// and block Krylov products pack their whole inner dimension and leave
    /// it unset.
    #[cfg(feature = "simd")]
    #[must_use]
    pub fn prime_packed_depth(&self) -> Option<usize> {
        self.prime_packed_depth
    }

    /// The row tasks of the last small-prime base-product batch that split
    /// its concatenated output rows across the pool, or `None` when none did.
    #[cfg(feature = "simd")]
    #[must_use]
    pub fn base_row_tasks(&self) -> Option<usize> {
        self.base_row_tasks
    }

    /// The output rows per task of the batch [`Self::base_row_tasks`] counts,
    /// taken through the concatenated rows of its products; the last task can
    /// hold fewer.
    #[cfg(feature = "simd")]
    #[must_use]
    pub fn base_task_rows(&self) -> Option<usize> {
        self.base_task_rows
    }

    /// Folds `later`, observed after `self`, into `self`.
    #[cfg(feature = "parallel")]
    fn merge(&mut self, later: Self) {
        #[cfg(test)]
        {
            self.signed_fold = later.signed_fold.or(self.signed_fold);
            self.byte_register_block = later.byte_register_block.or(self.byte_register_block);
            self.right_stride = later.right_stride.or(self.right_stride);
            self.byte_panel_cols = later.byte_panel_cols.or(self.byte_panel_cols);
            self.transpose_tile = later.transpose_tile.or(self.transpose_tile);
            self.krylov_width = later.krylov_width.or(self.krylov_width);
            #[cfg(feature = "simd")]
            {
                self.resident_factor |= later.resident_factor;
            }
        }
        for (slot, tile) in self.tiles.iter_mut().zip(later.tiles) {
            if tile.is_some() {
                *slot = tile;
            }
        }
        #[cfg(feature = "simd")]
        if later.prime_route.is_some() {
            self.prime_route = later.prime_route;
        }
        #[cfg(feature = "simd")]
        {
            self.prime_depth = self.prime_depth.max(later.prime_depth);
            self.prime_packed_depth = self.prime_packed_depth.max(later.prime_packed_depth);
        }
        #[cfg(feature = "simd")]
        if later.base_row_tasks.is_some() {
            self.base_row_tasks = later.base_row_tasks;
            self.base_task_rows = later.base_task_rows;
        }
    }
}

// The observations of the calling thread's innermost `observe_gemm` frame.
// Pool workers return theirs with their products (`parallel_base_products`).
#[cfg(any(test, feature = "test-support"))]
std::thread_local! {
    // Restored by field::matrix::observation_cells.
    static GEMM_OBSERVATION: std::cell::Cell<GemmObservation> =
        std::cell::Cell::new(GemmObservation::default());
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn record_gemm_observation(record: impl FnOnce(&mut GemmObservation)) {
    GEMM_OBSERVATION.with(|cell| {
        let mut observation = cell.get();
        record(&mut observation);
        cell.set(observation);
    });
}

#[cfg(any(test, feature = "test-support"))]
fn record_gemm_tiles(site: GemmTileSite, row_tile: usize, col_tile: usize) {
    record_gemm_observation(|observation| {
        observation.tiles[site as usize] = Some((row_tile, col_tile));
    });
}

/// Runs `f` and returns its result with the GEMM executions it observed.
///
/// The observation covers the work `f` runs, on the calling thread and on
/// pool workers running its panel base products; concurrent callers observe
/// only their own calls, and a nested call reports only to its own caller.
/// Collection is per thread: a pool task that this thread runs while the
/// library waits on its own parallel work is excluded, but one it runs while
/// `f` itself waits on the pool (`rayon::join`, `scope`, `yield_now`) is
/// counted as `f`'s.
#[cfg(any(test, feature = "test-support"))]
pub fn observe_gemm<R>(f: impl FnOnce() -> R) -> (R, GemmObservation) {
    observation_cells::isolate_gemm_observation(f)
}

/// Runs a library parallel region, discarding observations recorded on the
/// waiting thread, which can run other callers' tasks. The region returns its
/// own observations explicitly. A pool wait in the caller's observed closure
/// still counts the tasks it runs.
#[cfg(feature = "parallel")]
#[inline]
pub(crate) fn exclude_pool_waits<R>(region: impl FnOnce() -> R) -> R {
    observation_cells::isolate_observations(region).0
}

/// Returns the task results and folds their observations on the caller in index order.
#[cfg(feature = "parallel")]
pub(crate) fn map_pool_tasks<I: rayon::iter::IndexedParallelIterator, R: Send>(
    tasks: I,
    run: impl Fn(I::Item) -> R + Sync,
) -> Vec<R> {
    use rayon::prelude::*;

    let mut results = Vec::new();
    let mut merges = Vec::new();
    exclude_pool_waits(|| {
        tasks
            .map(|task| isolate_observations(|| run(task)))
            .unzip_into_vecs(&mut results, &mut merges);
    });
    for merge in merges {
        merge();
    }
    results
}

#[cfg(any(test, feature = "test-support", feature = "parallel"))]
mod observation_cells;
#[cfg(feature = "parallel")]
pub(crate) use observation_cells::isolate_observations;

// Thread-local, so concurrent tests in one process observe only their own
// dispatches. The dispatcher records on its caller's thread.
#[cfg(any(test, feature = "test-support"))]
std::thread_local! {
    // Restored by field::matrix::observation_cells.
    pub(crate) static LAST_GEMM_AXPY_DISPATCH_ROUTE: std::cell::Cell<Option<GemmAxpyRoute>> =
        const { std::cell::Cell::new(None) };
}

#[cfg(any(test, feature = "test-support"))]
fn record_gemm_axpy_dispatch_route(route: GemmAxpyRoute) {
    LAST_GEMM_AXPY_DISPATCH_ROUTE.set(Some(route));
}

/// Clears the calling thread's test-support observation of the last
/// effective GEMM AXPY route.
#[cfg(any(test, feature = "test-support"))]
pub fn reset_last_gemm_axpy_dispatch_route() {
    LAST_GEMM_AXPY_DISPATCH_ROUTE.set(None);
}

/// Returns the route that completed the calling thread's last fused update
/// or view product. [`GemmAxpyRoute::WholeGemm`] includes coefficient panels.
///
/// [`GemmAxpyRoute::WholeGemm`] is reported only after the whole-GEMM kernel
/// returns successfully. A declined whole-GEMM attempt reports
/// [`GemmAxpyRoute::PerCell`] after its per-cell fallback completes.
#[cfg(any(test, feature = "test-support"))]
#[must_use]
pub fn last_gemm_axpy_dispatch_route() -> Option<GemmAxpyRoute> {
    LAST_GEMM_AXPY_DISPATCH_ROUTE.get()
}

/// Classical blocked product `A · B` with delayed reduction
/// (`@/citation/DumasPernet2012` §1.2): `B` is transposed once and each
/// output cell is a row·row dot product whose accumulation is chunked by
/// [`FiniteField::max_unreduced_additions`].
///
/// Field hooks may replace the whole product or the per-cell dot product;
/// the fallback is `dot_product_slices`. An extension carrier
/// ([`crate::field::panel_gemm::PanelCarrier`]) whose product reaches
/// [`crate::field::panel_gemm::structural_min_volume`] runs it as
/// base-field `gemm` calls on coefficient panels, with the algorithm and count
/// reported by [`crate::field::panel_gemm::panel_route`]. Over a prime base
/// whose product is a byte-lane kernel, evaluation keeps the panels as byte
/// residues and is also selected wherever the base products it saves over
/// Karatsuba outweigh its transforms; [`crate::field::panel_gemm::panel_gemm`]
/// states the rule. Both algorithms write
/// reconstructed elements directly. Owned Karatsuba products reduce by moduli whose
/// lower coefficients lie in `{0, ±1}` with base-field sums and differences.
/// [`gemm_with_panel_threshold`] overrides that threshold or forces the
/// per-cell route. The calling thread keeps the scratch of its last automatic
/// panel product, whose size and release
/// [`release_thread_scratch`](crate::field::panel_gemm::release_thread_scratch)
/// states.
///
/// For one-word binary extensions of degree `d` from 9 through 64,
/// [`Gf2mWide`](crate::gf2m::Gf2mWide) and the [`u64` runtime carrier](crate::gf2m::Gf2mElement)
/// multiply binary coefficient planes by Karatsuba, then reduce by the
/// defining polynomial. By default the shortest of the three dimensions
/// must span a 64-element transpose tile and `d` backend vectors of words,
/// and a square of that side in `u64` elements must fill at least L1d.
/// [`crate::reference::SlicedProduct`]
/// replaces this minimum. Smaller products use the direct field kernels.
/// With `parallel`, independent subproducts use the current Rayon pool.
///
/// # Panics
///
/// Panics if `a.cols() != b.rows()`. Also panics when the output is
/// non-empty, both factors are storage-empty (inner dimension 0) and
/// `F::zero_hint()` is `None`, and wherever the field's own arithmetic
/// panics for the operands.
///
/// # Complexity
///
/// The classical fallback takes `O(m · k · n)` field operations and stores one
/// transpose of `B`. Byte-lane base products pack `B` directly into transposed bytes.
/// Sliced Karatsuba uses at most `3^ceil(log2(d))` binary matrix products.
pub fn gemm<F: FiniteField>(a: &FieldMatrix<F>, b: &FieldMatrix<F>) -> FieldMatrix<F> {
    gemm_dispatch(&Routes::AUTOMATIC, a, b)
}

pub(crate) fn gemm_dispatch<F: FiniteField>(
    choice: &Routes,
    a: &FieldMatrix<F>,
    b: &FieldMatrix<F>,
) -> FieldMatrix<F> {
    gemm_with_presentation(choice, a, b, || gemm_native(choice, a, b))
}

/// A converted product uses the flat field's own scratch. Only the native
/// fallback can borrow a workspace typed for the tower.
#[inline]
pub(super) fn gemm_with_presentation<F: FiniteField>(
    choice: &Routes,
    a: &FieldMatrix<F>,
    b: &FieldMatrix<F>,
    native: impl FnOnce() -> FieldMatrix<F>,
) -> FieldMatrix<F> {
    #[cfg(not(verify_lean))]
    if let Some(FlatPresentation(plan)) =
        F::flat_presentation(FlatShape::gemm(*choice, a.rows(), a.cols(), b.cols()))
    {
        return plan.gemm(*choice, a, b, None);
    }
    #[cfg(verify_lean)]
    let _ = (choice, a, b);
    native()
}

/// Runs an admitted flat product with the caller's panel workspace.
#[cfg(all(feature = "test-support", not(verify_lean)))]
#[doc(hidden)]
pub fn gemm_flat_with_workspace_for_test<F: FiniteField>(
    a: &FieldMatrix<F>,
    b: &FieldMatrix<F>,
    panel: &mut WorkspacePart,
) -> Option<FieldMatrix<F>> {
    let choice = Routes::AUTOMATIC;
    let shape = FlatShape::gemm(choice, a.rows(), a.cols(), b.cols());
    let FlatPresentation(plan) = F::flat_presentation(shape)?;
    Some(plan.gemm(choice, a, b, Some(panel)))
}

pub(super) fn gemm_native<F: FiniteField>(
    choice: &Routes,
    a: &FieldMatrix<F>,
    b: &FieldMatrix<F>,
) -> FieldMatrix<F> {
    gemm_native_with_workspace(choice, a, b, None)
}

pub(super) fn gemm_native_with_workspace<F: FiniteField>(
    choice: &Routes,
    a: &FieldMatrix<F>,
    b: &FieldMatrix<F>,
    work: Option<&mut UpdateWorkspace<'_, F>>,
) -> FieldMatrix<F> {
    gemm_tiled_with::<F, RecordObservations>(choice, a, b, PanelThreshold::Structural, work)
}

/// [`gemm`] with the extension-field panel route of
/// [`crate::field::panel_gemm`] taken under `threshold`:
/// [`PanelThreshold::Generic`] forces the per-cell route below, and
/// [`PanelThreshold::MinVolume`] replaces the structural threshold. Fields
/// that are not extension carriers ignore `threshold`. [`PanelThreshold::Karatsuba`]
/// and [`PanelThreshold::EvaluationInterpolation`] force the named algorithm
/// at every non-empty shape; evaluation requires `p >= 2d - 2` and keeps its
/// panels compact wherever the base field admits byte residues.
///
/// # Panics
///
/// As [`gemm`].
pub fn gemm_with_panel_threshold<F: FiniteField>(
    a: &FieldMatrix<F>,
    b: &FieldMatrix<F>,
    threshold: PanelThreshold,
) -> FieldMatrix<F> {
    gemm_with_panel_threshold_dispatch(&Routes::AUTOMATIC, a, b, threshold)
}

pub(crate) fn gemm_with_panel_threshold_dispatch<F: FiniteField>(
    choice: &Routes,
    a: &FieldMatrix<F>,
    b: &FieldMatrix<F>,
    threshold: PanelThreshold,
) -> FieldMatrix<F> {
    gemm_tiled_with::<F, RecordObservations>(choice, a, b, threshold, None)
}

fn gemm_tiled_with<F: FiniteField, O: ObservationPolicy>(
    choice: &Routes,
    a: &FieldMatrix<F>,
    b: &FieldMatrix<F>,
    threshold: PanelThreshold,
    work: Option<&mut UpdateWorkspace<'_, F>>,
) -> FieldMatrix<F> {
    assert_eq!(
        a.cols, b.rows,
        "FieldMatrix::mul: inner dimensions must match ({} vs {})",
        a.cols, b.rows
    );

    // Degenerate outer dimensions: output is empty in storage. This matches
    // `FieldMatrix::new(rows, 0, _)` and `FieldMatrix::new(0, cols, _)`, both
    // of which carry an empty `FieldVec`.
    if a.rows == 0 || b.cols == 0 {
        return FieldMatrix::from_raw_parts(a.rows, b.cols, FieldVec::new());
    }

    // The non-empty output needs a zero element: from whichever factor is
    // non-empty, else from `F::zero_hint()`.
    let zero: F = if !a.as_data_slice().is_empty() {
        a.as_data_slice()[0].zero_like()
    } else if !b.as_data_slice().is_empty() {
        b.as_data_slice()[0].zero_like()
    } else if let Some(z) = F::zero_hint() {
        z
    } else {
        panic!(
            "gemm: producing an m×n zero matrix from (m×0) * (0×n) is \
             ambiguous for runtime-context fields; use F: ConstField or \
             ensure at least one factor is non-empty"
        );
    };

    let mut out =
        FieldMatrix::from_raw_parts(a.rows, b.cols, FieldVec::zeros_from(a.rows * b.cols, &zero));
    if a.cols == 0 {
        // No inner accumulation; the already-zero `out` is the result.
        return out;
    }

    let (panels, fields) = work.map_or((None, None), |w| {
        (Some(&mut *w.panels), Some(&mut *w.fields))
    });
    gemm_nonempty_into::<F, O>(
        choice,
        (a, b),
        &zero,
        &mut out,
        &mut None,
        threshold,
        (panels, fields),
    );
    out
}

/// The owned GEMM dispatch for conforming nonempty operands and a zeroed destination.
pub(super) fn gemm_nonempty_into<F: FiniteField, O: ObservationPolicy>(
    choice: &Routes,
    (a, b): (&FieldMatrix<F>, &FieldMatrix<F>),
    zero: &F,
    out: &mut FieldMatrix<F>,
    transpose: &mut Option<FieldMatrix<F>>,
    threshold: PanelThreshold,
    (mut panels, mut fields): (Option<&mut WorkspacePart>, Option<&mut WorkspacePart>),
) {
    // The product establishes one policy as it reads the entries, so only a
    // product that fails to do so pays for a scan.
    if a.as_data_slice()[0].product_resolves_policy()
        && gemm_nonempty_with::<F, O>(
            choice,
            (a, b),
            zero,
            out,
            transpose,
            threshold,
            (panels.as_deref_mut(), fields.as_deref_mut()),
            Resolved::ByProduct,
        )
    {
        return;
    }
    let rebound;
    let (a, b, zero) = if let Some(w) = mixed_slices([a.as_data_slice(), b.as_data_slice()]) {
        rebound = (a.rebind_like(w), b.rebind_like(w), zero.rebind_like(w));
        out.as_data_mut_slice().fill(rebound.2.clone());
        (&rebound.0, &rebound.1, &rebound.2)
    } else {
        (a, b, zero)
    };

    gemm_nonempty_resolved_into::<F, O>(
        choice,
        (a, b),
        zero,
        out,
        transpose,
        threshold,
        (panels, fields),
    );
}

/// Inner products of a resolved Winograd or Keller–Gehrig problem.
pub(super) fn gemm_nonempty_resolved<F: FiniteField>(
    choice: Routes,
    a: &FieldMatrix<F>,
    b: &FieldMatrix<F>,
    work: Option<&mut UpdateWorkspace<'_, F>>,
) -> FieldMatrix<F> {
    debug_assert!(!a.is_empty() && !b.is_empty() && a.cols == b.rows);
    let zero = a.as_data_slice()[0].zero_like();
    let mut out =
        FieldMatrix::from_raw_parts(a.rows, b.cols, FieldVec::zeros_from(a.rows * b.cols, &zero));
    let parts = work.map_or((None, None), |w| {
        (Some(&mut *w.panels), Some(&mut *w.fields))
    });
    gemm_nonempty_resolved_into::<F, RecordObservations>(
        &choice,
        (a, b),
        &zero,
        &mut out,
        &mut None,
        PanelThreshold::Structural,
        parts,
    );
    out
}

fn gemm_nonempty_resolved_into<F: FiniteField, O: ObservationPolicy>(
    choice: &Routes,
    operands: (&FieldMatrix<F>, &FieldMatrix<F>),
    zero: &F,
    out: &mut FieldMatrix<F>,
    transpose: &mut Option<FieldMatrix<F>>,
    threshold: PanelThreshold,
    parts: (Option<&mut WorkspacePart>, Option<&mut WorkspacePart>),
) {
    let done = gemm_nonempty_with::<F, O>(
        choice,
        operands,
        zero,
        out,
        transpose,
        threshold,
        parts,
        Resolved::Before,
    );
    debug_assert!(done);
}

/// When the operands of a product are known to carry one policy.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Resolved {
    /// Before the product.
    Before,
    /// While the product reads them, under
    /// [`FiniteField::product_resolves_policy`].
    ByProduct,
}

/// Returns `false`, with `out` unspecified, when [`Resolved::ByProduct`] finds
/// operands of several policies or fields.
#[allow(clippy::too_many_arguments)]
fn gemm_nonempty_with<F: FiniteField, O: ObservationPolicy>(
    choice: &Routes,
    (a, b): (&FieldMatrix<F>, &FieldMatrix<F>),
    zero: &F,
    out: &mut FieldMatrix<F>,
    transpose: &mut Option<FieldMatrix<F>>,
    threshold: PanelThreshold,
    (panels, fields): (Option<&mut WorkspacePart>, Option<&mut WorkspacePart>),
    resolved: Resolved,
) -> bool {
    // `dot_product_slices` chunks by `kmax`, so the `Wide` accumulator does
    // not overflow for any inner dimension.
    let kmax = F::max_unreduced_additions();
    debug_assert!(
        kmax == usize::MAX || a.cols <= kmax || kmax > 0,
        "gemm: delayed-reduction kmax invariant violated \
         (a.cols = {}, kmax = {})",
        a.cols,
        kmax
    );

    #[cfg(not(verify_lean))]
    if F::try_panel_gemm_owned(
        *choice,
        &a.submat(.., ..),
        &b.submat(.., ..),
        zero,
        &mut out.submat_mut(.., ..),
        threshold,
        O::ENABLED,
        panels,
    ) {
        return true;
    }
    #[cfg(verify_lean)]
    let _ = panels;
    #[cfg(verify_lean)]
    if F::try_panel_gemm(
        *choice,
        &zero.one_like(),
        &a.submat(.., ..),
        &b.submat(.., ..),
        zero,
        &mut out.submat_mut(.., ..),
        threshold,
        O::ENABLED,
    ) {
        return true;
    }

    let ran = with_lent_fields::<F, _>(fields, |fields| {
        try_whole_gemm_with(choice, a, b, out, transpose, fields)
    });
    if ran {
        return true;
    }
    let b_t = transpose.as_ref().expect("declining kernel transposed b");

    // Both operands are packed to `u16` once per call.
    // `try_pack_fp_medium_u16` returns `None` for every field without the
    // packed kernel, which leaves the buffers unallocated.
    let inner = a.cols;
    let mut a_pack_buf: Vec<u16> = Vec::new();
    let mut b_pack_buf: Vec<u16> = Vec::new();
    let medium_pack_ok = F::try_pack_fp_medium_u16(a.as_data_slice(), &mut a_pack_buf).is_some()
        && F::try_pack_fp_medium_u16(b_t.as_data_slice(), &mut b_pack_buf).is_some();

    let (row_tile, col_tile) = gemm_tiles::<F>(a.rows, inner, b.cols);
    for i_blk in (0..a.rows).step_by(row_tile) {
        let i_end = (i_blk + row_tile).min(a.rows);
        for j_blk in (0..b.cols).step_by(col_tile) {
            let j_end = (j_blk + col_tile).min(b.cols);
            if resolved == Resolved::ByProduct {
                if !F::try_one_policy_products(
                    a.as_data_slice(),
                    b_t.as_data_slice(),
                    inner,
                    (i_blk..i_end, j_blk..j_end),
                    out.as_data_mut_slice(),
                ) {
                    return false;
                }
                continue;
            }
            for i in i_blk..i_end {
                let a_row = &a.as_data_slice()[i * a.cols..(i + 1) * a.cols];
                let cols = out.cols;
                let out_row = &mut out.as_data_mut_slice()[i * cols..(i + 1) * cols];
                for (j, out_cell) in out_row.iter_mut().enumerate().take(j_end).skip(j_blk) {
                    let b_col = &b_t.as_data_slice()[j * b_t.cols..(j + 1) * b_t.cols];
                    debug_assert_eq!(a_row.len(), b_col.len());
                    if let Some(value) = F::try_gf2m_word_dot_product(a_row, b_col, zero) {
                        *out_cell = value;
                    } else if medium_pack_ok {
                        let a_packed = &a_pack_buf[i * inner..(i + 1) * inner];
                        let b_packed = &b_pack_buf[j * inner..(j + 1) * inner];
                        if let Some(value) = F::try_fp_simd_dot_packed_u16(a_packed, b_packed) {
                            *out_cell = value;
                            continue;
                        }
                        *out_cell = crate::field::vec::dot_product_slices(a_row, b_col, zero);
                    } else {
                        *out_cell = crate::field::vec::dot_product_slices(a_row, b_col, zero);
                    }
                }
            }
        }
    }
    O::gemm_tiles(GemmTileSite::MatrixGemm, row_tile, col_tile);
    true
}

/// Tries the whole-product hooks on validated, nonempty shapes. On decline,
/// returns the transpose of `b` for the per-cell dot products.
pub(super) fn try_whole_gemm<F: FiniteField>(
    choice: Routes,
    a: &FieldMatrix<F>,
    b: &FieldMatrix<F>,
    out: &mut FieldMatrix<F>,
) -> Result<(), FieldMatrix<F>> {
    let mut transpose = None;
    if F::with_gemm_scratch(|fields| {
        try_whole_gemm_with(&choice, a, b, out, &mut transpose, fields)
    }) {
        Ok(())
    } else {
        Err(transpose.expect("declining kernel transposed b"))
    }
}

#[cfg(test)]
std::thread_local! {
    // Outside the observation frame, which nested observations reset.
    static OMIT_GEMM_LOAN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub(super) fn gemm_loan_is_omitted() -> bool {
    OMIT_GEMM_LOAN.get()
}

#[cfg(test)]
pub(super) fn each_gemm_loan(mut check: impl FnMut()) {
    for omit in [false, true] {
        with_gemm_loan_mode(omit, &mut check);
    }
}

#[cfg(test)]
pub(super) fn with_gemm_loan_mode<R>(omit: bool, check: impl FnOnce() -> R) -> R {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            OMIT_GEMM_LOAN.set(self.0);
        }
    }

    let _restore = Restore(gemm_loan_is_omitted());
    OMIT_GEMM_LOAN.set(omit);
    check()
}

fn try_whole_gemm_with<F: FiniteField>(
    choice: &Routes,
    a: &FieldMatrix<F>,
    b: &FieldMatrix<F>,
    out: &mut FieldMatrix<F>,
    transpose: &mut Option<FieldMatrix<F>>,
    mut fields: Option<&mut WorkspacePart>,
) -> bool {
    let (m, k, n) = (a.rows, a.cols, b.cols);
    let left = a.as_data_slice();
    let dest = out.as_data_mut_slice();
    #[cfg(test)]
    if gemm_loan_is_omitted() {
        fields = None;
    }
    if F::try_simd_gemm_row_major(
        *choice,
        left,
        b.as_data_slice(),
        m,
        k,
        n,
        dest,
        fields.as_deref_mut(),
    ) {
        return true;
    }

    let b_t = b.transpose_reusing(*choice, transpose.take());
    let b_t = transpose.insert(b_t);
    F::try_simd_gemm_classical(*choice, left, b_t.as_data_slice(), m, k, n, dest, fields)
}

fn transpose_tile_bytes(choice: Routes) -> usize {
    let bytes = choice
        .transpose_tile
        .value()
        .unwrap_or_else(|| crate::tuning::host_caches().line.max(1));
    #[cfg(test)]
    record_gemm_observation(|o| o.transpose_tile = Some(bytes));
    bytes
}

/// Writes the transpose of a `rows × cols` source into `dst`. Tile width is
/// `tile_bytes` (the cache line size by default) divided by the element size,
/// with a minimum of one byte per element and one element per tile. Tiles one
/// element wide span the whole column. Wider tiles are twice as tall as they are wide.
/// `column(col, top, out)` fills `out` with source column `col` from row `top`.
fn transpose_blocked<F>(
    rows: usize,
    cols: usize,
    tile_bytes: usize,
    dst: &mut [F],
    mut column: impl FnMut(usize, usize, &mut [F]),
) {
    let side = (tile_bytes / size_of::<F>().max(1)).max(1);
    let height = if side == 1 {
        rows.max(1)
    } else {
        side.saturating_mul(2)
    };
    for first in (0..cols).step_by(side) {
        for top in (0..rows).step_by(height) {
            let bottom = top.saturating_add(height).min(rows);
            for col in first..first.saturating_add(side).min(cols) {
                column(col, top, &mut dst[col * rows + top..col * rows + bottom]);
            }
        }
    }
}

/// Visits the entries as [`MatrixLike::visit_leaves`] does, without reading an
/// implicit diagonal.
fn visit_entries<F: FiniteField, M: MatrixLike<F> + ?Sized>(
    m: &M,
    diag: UnitDiag,
    leaf: &mut dyn FnMut(&[F]),
) {
    if diag == UnitDiag::Stored {
        m.visit_leaves(leaf);
    } else {
        for i in 0..m.rows() {
            for j in (0..m.cols()).filter(|&j| j != i) {
                m.get_with(i, j, &mut |v| {
                    leaf(from_ref(&v));
                    None
                });
            }
        }
    }
}

fn rebound_view<F: FiniteField, M: MatrixLike<F> + ?Sized>(
    m: &M,
    diag: UnitDiag,
    w: &F,
) -> FieldMatrix<F> {
    let source = UnitDiagView {
        inner: m,
        one: w.one_like(),
        diag,
    };
    FieldMatrix::materialise_resolved(&source, Some(w))
}

/// Resolves the external update once. Recursive solves and PLE already
/// operate on resolved operands and call the tiled kernels directly.
fn resolve_update<F: FiniteField, A: MatrixLike<F> + ?Sized, B: MatrixLike<F> + ?Sized>(
    (diag_a, a): (UnitDiag, &A),
    (diag_b, b): (UnitDiag, &B),
    alpha: &mut F,
    beta: &mut F,
    out: &mut MatViewMut<'_, F>,
) -> Option<(FieldMatrix<F>, FieldMatrix<F>)> {
    if F::zero_hint().is_some()
        || out.rows() == 0
        || out.cols() == 0
        || a.cols() != b.rows()
        || (a.rows(), b.cols()) != (out.rows(), out.cols())
    {
        return None;
    }
    let participants = |[diag_a, diag_b]: [UnitDiag; 2], leaf: &mut dyn FnMut(&[F])| {
        if a.cols() != 0 {
            leaf(from_ref(alpha));
            visit_entries(a, diag_a, leaf);
            visit_entries(b, diag_b, leaf);
        }
        leaf(from_ref(beta));
        out.visit_leaves(leaf);
    };
    // An owned witness allocates over a quotient field, so take one only
    // when some policy differs. The check includes the entries under an
    // implicit diagonal, which lets it read stored runs; the witness decides
    // without them.
    let policy = beta.resource_policy();
    let mut mixed = false;
    participants([UnitDiag::Stored; 2], &mut |run| {
        mixed = mixed
            || representatives(run)
                .iter()
                .any(|v| v.resource_policy() != policy);
    });
    if !mixed {
        return None;
    }
    let mut inputs = PolicyWitness::new();
    participants([diag_a, diag_b], &mut |run| inputs.observe_slice(run));
    let w = inputs.mixed()?;
    *alpha = alpha.rebind_like(&w);
    *beta = beta.rebind_like(&w);
    for i in 0..out.rows() {
        rebind_all(out.row_slice_mut(i), &w);
    }
    Some((rebound_view(a, diag_a, &w), rebound_view(b, diag_b, &w)))
}

/// Overwrites `out` with `A · B` under the resolved resource policy.
///
/// # Panics
///
/// Panics if `a.cols() != b.rows()`, `out.rows() != a.rows()`, or
/// `out.cols() != b.cols()`.
pub(crate) fn gemm_into_view<F, A, B>(choice: Routes, a: &A, b: &B, out: MatViewMut<'_, F>)
where
    F: FiniteField,
    A: MatrixLike<F> + ?Sized,
    B: MatrixLike<F> + ?Sized,
{
    gemm_into_view_with_workspace(choice, a, b, out, None);
}

pub(super) fn gemm_into_view_with_workspace<
    F: FiniteField,
    A: MatrixLike<F> + ?Sized,
    B: MatrixLike<F> + ?Sized,
>(
    choice: Routes,
    a: &A,
    b: &B,
    out: MatViewMut<'_, F>,
    work: Option<&mut UpdateWorkspace<'_, F>>,
) {
    gemm_into_view_threshold_tiled::<F, A, B, RecordObservations>(
        choice,
        a,
        b,
        out,
        PanelThreshold::Structural,
        work,
    );
}

/// Computes `out ← a · b` with a caller-selected panel threshold. Under
/// `Structural`, fused panel admission requires a whole-product kernel in the
/// immediate base field, which amortises gather, Karatsuba recombination and
/// fold; `MinVolume` and `Generic` remain caller overrides.
///
/// Operands may be strided.
/// For a non-empty inner dimension, the previous contents of `out` are
/// ignored, including their runtime field.
/// After panel refusal, [`gemm_axpy_route`] gates whole-product kernels.
/// These gather operands into scratch and write contiguous outputs
/// directly. Strided outputs receive a scattered product. If no kernel
/// accepts, each cell uses a dot product of length `k`.
///
/// # Panics
///
/// Panics on incompatible matrix shapes.
///
/// Panics if the operands read violate the
/// [one-field rule](FieldMatrix#runtime-fields), leaving the destination's
/// contents unspecified.
pub fn gemm_into_view_with_panel_threshold<F, A, B>(
    a: &A,
    b: &B,
    out: MatViewMut<'_, F>,
    threshold: PanelThreshold,
) where
    F: FiniteField,
    A: MatrixLike<F> + ?Sized,
    B: MatrixLike<F> + ?Sized,
{
    gemm_into_view_with_panel_threshold_dispatch(Routes::AUTOMATIC, a, b, out, threshold);
}

pub(crate) fn gemm_into_view_with_panel_threshold_dispatch<F, A, B>(
    choice: Routes,
    a: &A,
    b: &B,
    out: MatViewMut<'_, F>,
    threshold: PanelThreshold,
) where
    F: FiniteField,
    A: MatrixLike<F> + ?Sized,
    B: MatrixLike<F> + ?Sized,
{
    if F::zero_hint().is_none()
        && a.rows() != 0
        && b.cols() != 0
        && a.cols() == b.rows()
        && (a.rows(), b.cols()) == (out.rows(), out.cols())
    {
        let mut inputs = PolicyWitness::new();
        inputs.observe_matrix(a);
        inputs.observe_matrix(b);
        if let Some(w) = inputs.mixed() {
            return gemm_into_view_threshold_tiled::<F, _, _, RecordObservations>(
                choice,
                &rebound_view(a, UnitDiag::Stored, &w),
                &rebound_view(b, UnitDiag::Stored, &w),
                out,
                threshold,
                None,
            );
        }
    }
    gemm_into_view_threshold_tiled::<F, _, _, RecordObservations>(
        choice, a, b, out, threshold, None,
    );
}

fn gemm_into_view_threshold_tiled<F, A, B, O: ObservationPolicy>(
    choice: Routes,
    a: &A,
    b: &B,
    mut out: MatViewMut<'_, F>,
    threshold: PanelThreshold,
    mut work: Option<&mut UpdateWorkspace<'_, F>>,
) where
    F: FiniteField,
    A: MatrixLike<F> + ?Sized,
    B: MatrixLike<F> + ?Sized,
{
    let (m, k) = a.shape();
    let (kb, n) = b.shape();
    assert_eq!(
        k, kb,
        "gemm_into_view: inner dimensions must match ({} vs {})",
        k, kb
    );
    assert_eq!(
        (m, n),
        (out.rows(), out.cols()),
        "gemm_into_view: output shape mismatch (expected {}×{}, got {}×{})",
        m,
        n,
        out.rows(),
        out.cols()
    );
    if m == 0 || n == 0 {
        O::gemm_axpy_route(GemmAxpyRoute::PerCell);
        return;
    }
    if k == 0 {
        // Empty inner dim: A·B is the zero matrix. Source a zero from
        // `out` itself (which is non-empty here).
        let zero = out.get(0, 0).zero_like();
        for i in 0..m {
            for j in 0..n {
                out.set(i, j, zero.clone());
            }
        }
        O::gemm_axpy_route(GemmAxpyRoute::PerCell);
        return;
    }
    let zero: F = resolved_get(a, 0, 0, None).zero_like();
    let capability = zero.gemm_capability_for(choice, m, k, n);
    if capability.panels && threshold != PanelThreshold::Generic {
        // The fused hook checks the destination's field even at beta = 0.
        // An overwrite view may initially contain elements of another field.
        out.fill(zero.clone());
        if offer_fused_panel(
            choice,
            (&zero.one_like(), &zero),
            (a, b),
            &mut out,
            threshold.for_fused_entry(),
            O::ENABLED,
            work.as_deref_mut().map(|w| &mut *w.panels),
        ) {
            O::gemm_axpy_route(GemmAxpyRoute::WholeGemm);
            return;
        }
    }
    view_product::<F, _, _, O>(choice, (a, b), &zero, None, out, capability, work);
}

/// The most base products per extension product at which an elimination update
/// prefers admitted panels to an admitted table dot.
///
/// Panels pay for each base product and for recombination that grows with
/// their number. The table dot uses one lookup per extension product.
///
/// This is a measured value (@/issue/8c868cbf). For example, on a Ryzen 9
/// 5900X the table dot lost to panels on large updates by 16–29% at three
/// base products and won by 28–47% at six and fifteen (@/issue/9f88e977).
/// [`EliminationUpdate`] forces another limit for one call.
#[cfg(not(verify_lean))]
const MAX_PANEL_BASE_PRODUCTS: usize = 3;

/// Subtracts the product of nonempty matrix views, packing the right operand
/// by column so both log streams in each dot are contiguous.
#[cfg(not(verify_lean))]
fn packed_sub_product<F: FiniteField>(
    choice: Routes,
    a: &MatView<'_, F>,
    b: &MatView<'_, F>,
    out: &mut MatViewMut<'_, F>,
    buffers: Option<&mut UpdateBuffers<F>>,
) -> Option<()> {
    use super::packed_powers::{coordinates, with_coordinates};

    let sample = &a.row_slice(0)[0];
    with_coordinates!(coordinates(sample)?, |codec| packed_sub_product_with(
        choice, a, b, out, buffers, codec
    ))
}

#[cfg(not(verify_lean))]
fn packed_sub_product_with<F: FiniteField>(
    choice: Routes,
    a: &MatView<'_, F>,
    b: &MatView<'_, F>,
    out: &mut MatViewMut<'_, F>,
    buffers: Option<&mut UpdateBuffers<F>>,
    codec: impl super::packed_powers::PowerCoordinates<F>,
) -> Option<()> {
    let sample = &a.row_slice(0)[0];
    // The type names one presentation only for static fields.
    let mut local_logs = Default::default();
    let local_tables;
    let (tables, logs) = match buffers {
        Some(buffers) if F::zero_hint().is_some() => {
            if !buffers.holds_powers(choice) {
                buffers.powers = codec
                    .tables(choice.table_budget)
                    .and_then(PackedTable::fixed);
                buffers.powers_budget = choice.table_budget;
            } else {
                #[cfg(test)]
                TableKind::PackedPowers.record(|counts| counts.local += 1);
            }
            (buffers.powers?, &mut buffers.logs)
        }
        other => {
            local_tables = codec.tables(choice.table_budget)?;
            (
                &*local_tables,
                other.map_or(&mut local_logs, |b| &mut b.logs),
            )
        }
    };
    let k = a.cols();
    let limit = match choice.elimination_update {
        EliminationUpdate::Automatic => MAX_PANEL_BASE_PRODUCTS,
        EliminationUpdate::MaxBaseProducts(limit) => limit,
    };
    if matches!(
        sample.fused_panel_route(choice, a.rows(), k, b.cols()),
        PanelRoute::Panels { base_products, .. } if base_products <= limit
    ) {
        return None;
    }
    // Local vectors keep their lengths in registers across the pushes.
    let [mut left, mut right] = std::mem::take(logs);
    #[cfg(test)]
    TableKind::UpdateLogs.record(|counts| {
        let fits = left.capacity() >= a.rows() * k && right.capacity() >= b.cols() * k;
        counts.local += usize::from(fits);
        counts.build += usize::from(!fits);
    });
    let logged = (|| {
        left.clear();
        left.reserve(a.rows() * k);
        for row in 0..a.rows() {
            for x in a.row_slice(row) {
                left.push(codec.log(tables, x)?);
            }
        }
        right.resize(b.cols() * k, 0);
        for row in 0..k {
            for (col, x) in b.row_slice(row).iter().enumerate() {
                right[col * k + row] = codec.log(tables, x)?;
            }
        }
        Some(())
    })();
    if logged.is_none() {
        *logs = [left, right];
        return None;
    }
    for (i, row) in left.chunks_exact(k).enumerate() {
        for (slot, col) in out.row_slice_mut(i).iter_mut().zip(right.chunks_exact(k)) {
            let sum = tables.dot(0, row, col);
            *slot = slot.clone() - codec.element(tables, sum, tables.lanes);
        }
    }
    *logs = [left, right];
    Some(())
}

fn offer_fused_panel<F: FiniteField, A: MatrixLike<F> + ?Sized, B: MatrixLike<F> + ?Sized>(
    choice: Routes,
    scalars: (&F, &F),
    (a, b): (&A, &B),
    out: &mut MatViewMut<'_, F>,
    threshold: PanelThreshold,
    observe: bool,
    _panels: Option<&mut WorkspacePart>,
) -> bool {
    #[cfg(not(verify_lean))]
    if let Some(panels) = _panels {
        return F::try_panel_gemm_with_workspace(
            choice, scalars, a, b, out, threshold, observe, panels,
        );
    }
    F::try_panel_gemm(choice, scalars.0, a, b, scalars.1, out, threshold, observe)
}

/// Operand storage for fused updates after panel dispatch declines.
pub(super) struct UpdateBuffers<F: FiniteField> {
    transpose: FieldMatrix<F>,
    left: Vec<F>,
    product: Vec<F>,
    packed: [Vec<u16>; 2],
    #[cfg(not(verify_lean))]
    logs: [Vec<u32>; 2],
    /// The admitted table of a field fixed by its type, read by pivots and
    /// packed updates and kept between calls. Entries of a runtime field can
    /// have several handles, so each reads the table of its own.
    #[cfg(not(verify_lean))]
    pub(super) powers: Option<&'static super::packed_powers::PackedPowers>,
    /// The raw budget of the running call, which also admitted `powers`.
    #[cfg(not(verify_lean))]
    powers_budget: usize,
}

impl<F: FiniteField> Default for UpdateBuffers<F> {
    fn default() -> Self {
        Self {
            transpose: FieldMatrix::empty_scratch(),
            left: Vec::new(),
            product: Vec::new(),
            packed: Default::default(),
            #[cfg(not(verify_lean))]
            logs: Default::default(),
            #[cfg(not(verify_lean))]
            powers: None,
            #[cfg(not(verify_lean))]
            powers_budget: 0,
        }
    }
}

impl<F: FiniteField> UpdateBuffers<F> {
    /// Whether the kept powers of a type-fixed field passed the admission that
    /// `choice` asks for, so that a budget never outlives its call.
    #[cfg(not(verify_lean))]
    #[inline]
    fn holds_powers(&self, choice: Routes) -> bool {
        self.powers.is_some() && self.powers_budget == choice.table_budget
    }

    /// Sets the table budget of the elimination about to run and obtains the
    /// packed powers of a type-fixed field where its policy and that budget
    /// admit them.
    #[cfg(not(verify_lean))]
    pub(super) fn bind_powers(&mut self, choice: Routes, sample: &F) {
        use super::packed_powers::{coordinates, with_coordinates, PowerCoordinates};

        if F::zero_hint().is_some() && !self.holds_powers(choice) {
            self.powers = coordinates(sample).and_then(|codec| {
                with_coordinates!(codec, |codec| codec
                    .tables(choice.table_budget)
                    .and_then(PackedTable::fixed))
            });
        }
        self.powers_budget = choice.table_budget;
    }

    /// Drops the powers that an explicit budget admitted, and the budget.
    #[cfg(not(verify_lean))]
    pub(super) fn unbind_powers(&mut self) {
        if self.powers_budget != 0 {
            self.powers = None;
            self.powers_budget = 0;
        }
    }

    /// The inverse of `pivot` through the packed powers, or `None` where they
    /// are not admitted under the budget of [`Self::bind_powers`]. Admission
    /// alone selects this route: a runtime pivot whose handle has no table yet
    /// builds it. A runtime carrier without a slot would build one per pivot
    /// and declines.
    #[cfg(not(verify_lean))]
    pub(super) fn pivot_inverse(&self, pivot: &F) -> Option<F> {
        use super::packed_powers::{coordinates, with_coordinates, PowerCoordinates};
        use super::PresentationCoordinates;

        with_coordinates!(coordinates(pivot)?, |codec| {
            if F::zero_hint().is_some() {
                let powers = self.powers?;
                #[cfg(test)]
                TableKind::PackedPowers.record(|counts| counts.local += 1);
                return powers.pivot_inverse(pivot, &codec);
            }
            codec.presentation().packed_powers_slot()?;
            let powers = codec.tables(self.powers_budget)?;
            powers.pivot_inverse(pivot, &codec)
        })
    }

    /// Retained buffer capacity. The powers belong to their field.
    #[cfg(not(verify_lean))]
    pub(super) fn idle_bytes(&mut self) -> usize {
        self.left.clear();
        self.product.clear();
        self.transpose.idle_bytes()
            + self.left.capacity() * size_of::<F>()
            + self.product.capacity() * size_of::<F>()
            + self.packed.iter().map(Vec::capacity).sum::<usize>() * size_of::<u16>()
            + self.logs.iter().map(Vec::capacity).sum::<usize>() * size_of::<u32>()
    }
}

pub(super) struct UpdateWorkspace<'a, F: FiniteField> {
    pub(super) buffers: &'a mut UpdateBuffers<F>,
    pub(super) panels: &'a mut WorkspacePart,
    /// Lent to the field's Schur, triangular-leaf and GEMM hooks.
    pub(super) fields: &'a mut WorkspacePart,
}

/// Product used for the wide trailing updates during a pivoted factorization.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum SchurProduct {
    Fused,
    Winograd(super::winograd::WinogradAdmission),
}

impl SchurProduct {
    pub(super) fn subtract<F: FiniteField, O: ObservationPolicy>(
        self,
        choice: Routes,
        a: &MatView<'_, F>,
        b: &MatView<'_, F>,
        mut out: MatViewMut<'_, F>,
        work: Option<&mut UpdateWorkspace<'_, F>>,
    ) {
        use super::winograd::gemm_winograd_with_workspace;
        let admission = match self {
            Self::Winograd(admission)
                if a.rows() > 0
                    && a.cols() > 0
                    && b.cols() > 0
                    && admission.peels(choice, &a.get(0, 0), (a.rows(), a.cols(), b.cols())) =>
            {
                admission
            }
            _ => return gemm_sub_with_workspace::<F, O>(choice, a, b, out, work),
        };
        let product =
            gemm_winograd_with_workspace(choice, &a.to_owned(), &b.to_owned(), admission, work);
        for i in 0..out.rows() {
            for j in 0..out.cols() {
                out.set(i, j, out.get(i, j) - product.get(i, j));
            }
        }
    }
}

/// Elimination update `out -= a * b` on strided views.
///
/// An admitted table supplies the dot unless the fused panel selector admits
/// this update's shape and its base-product count is at most
/// `MAX_PANEL_BASE_PRODUCTS`.
#[cfg(test)]
pub(super) fn gemm_sub_into_view<F: FiniteField, O: ObservationPolicy>(
    choice: Routes,
    a: &MatView<'_, F>,
    b: &MatView<'_, F>,
    out: MatViewMut<'_, F>,
) {
    gemm_sub_with_workspace::<F, O>(choice, a, b, out, None);
}

pub(super) fn gemm_sub_with_workspace<F: FiniteField, O: ObservationPolicy>(
    choice: Routes,
    a: &MatView<'_, F>,
    b: &MatView<'_, F>,
    out: MatViewMut<'_, F>,
    work: Option<&mut UpdateWorkspace<'_, F>>,
) {
    #[cfg(not(verify_lean))]
    let (mut out, mut work) = (out, work);
    assert_eq!(a.cols(), b.rows());
    assert_eq!((out.rows(), out.cols()), (a.rows(), b.cols()));
    if a.rows() == 0 || a.cols() == 0 || b.cols() == 0 {
        O::gemm_axpy_route(GemmAxpyRoute::PerCell);
        return;
    }
    #[cfg(not(verify_lean))]
    if with_lent_fields::<F, _>(work.as_deref_mut().map(|w| &mut *w.fields), |fields| {
        F::try_simd_schur_update(choice, a, b, &mut out, fields)
    }) {
        O::gemm_axpy_route(GemmAxpyRoute::WholeGemm);
        return;
    }
    #[cfg(not(verify_lean))]
    if packed_sub_product(
        choice,
        a,
        b,
        &mut out,
        work.as_deref_mut().map(|w| &mut *w.buffers),
    )
    .is_some()
    {
        O::gemm_axpy_route(GemmAxpyRoute::PerCell);
        return;
    }
    let one = a.row_slice(0)[0].one_like();
    gemm_axpy_with_workspace::<F, O>(choice, -one.clone(), a, b, one, out, work);
}

/// [`gemm_axpy_with_workspace`] with no workspace.
#[cfg(test)]
pub(crate) fn gemm_axpy_into_view<F>(
    alpha: F,
    a: &MatView<'_, F>,
    b: &MatView<'_, F>,
    beta: F,
    out: MatViewMut<'_, F>,
) where
    F: FiniteField,
{
    gemm_axpy_with_workspace::<F, RecordObservations>(
        Routes::AUTOMATIC,
        alpha,
        a,
        b,
        beta,
        out,
        None,
    );
}

/// Fused kernel `out ← α · A · B + β · out`, on `work`'s buffers and parts when given.
///
/// Each cell reads `out[i, j]` before writing it, so `out` serves as its own
/// `C` operand: `α = −1, β = 1` is the `trsm` update and `α = 1, β = 1` the
/// `trmm` update.
///
/// Under `Structural`, fused panel admission requires a whole-product kernel
/// in the immediate base field, which amortises its gather, Karatsuba
/// recombination and fold; explicit `MinVolume` and `Generic` thresholds remain
/// caller overrides.
/// A field with classical capability takes its whole-GEMM kernel when
/// [`gemm_axpy_route`] reports [`GemmAxpyRoute::WholeGemm`]; a field whose
/// `try_pack_fp_medium_u16` accepts the operands takes packed per-cell dot
/// products at every volume; every other case uses `dot_product_slices`.
///
/// # Panics
///
/// Panics if `a.cols() != b.rows()` or
/// `out.shape() != (a.rows(), b.cols())`.
///
/// # Complexity
///
/// Panel routes gather operands directly into base-field panels; otherwise
/// `O(m · k · n)` field multiplications, plus one transposed copy of `B`.
pub(super) fn gemm_axpy_with_workspace<F: FiniteField, O: ObservationPolicy>(
    choice: Routes,
    alpha: F,
    a: &MatView<'_, F>,
    b: &MatView<'_, F>,
    beta: F,
    out: MatViewMut<'_, F>,
    work: Option<&mut UpdateWorkspace<'_, F>>,
) {
    gemm_axpy_into_view_threshold_tiled::<F, O>(
        choice,
        alpha,
        (a, b),
        beta,
        out,
        PanelThreshold::Structural,
        work,
    );
}

/// Computes `out ← alpha · a · b + beta · out` with a caller-selected panel threshold.
/// Under `Structural`, fused panels require an immediate-base whole-product
/// kernel, which amortises gather, Karatsuba recombination and fold;
/// `MinVolume` and `Generic` remain caller overrides.
///
/// Runtime binary fields follow the matrix handle rule in
/// [`ResourcePolicy`](crate::field::resources::ResourcePolicy). On a tie,
/// the result need not carry `alpha`’s handle. For zero inner dimension
/// only `beta` and the old output participate.
///
/// Operands may be strided.
/// Non-panel fields retain their ordinary routes. Panel work uses base-field
/// products plus coefficient gather and scatter; other routes take `O(m · k · n)`.
///
/// # Panics
///
/// Panics on incompatible matrix shapes.
///
/// Panics if the operands read violate the
/// [one-field rule](FieldMatrix#runtime-fields), leaving the destination's
/// contents unspecified.
pub fn gemm_axpy_into_view_with_panel_threshold<F>(
    alpha: F,
    a: &MatView<'_, F>,
    b: &MatView<'_, F>,
    beta: F,
    out: MatViewMut<'_, F>,
    threshold: PanelThreshold,
) where
    F: FiniteField,
{
    gemm_update_entry::<F, RecordObservations>(
        Routes::AUTOMATIC,
        alpha,
        a,
        b,
        beta,
        out,
        threshold,
    );
}

pub(crate) fn gemm_update_entry<F: FiniteField, O: ObservationPolicy>(
    choice: Routes,
    mut alpha: F,
    a: &MatView<'_, F>,
    b: &MatView<'_, F>,
    mut beta: F,
    mut out: MatViewMut<'_, F>,
    threshold: PanelThreshold,
) {
    let rebound = resolve_update(
        (UnitDiag::Stored, a),
        (UnitDiag::Stored, b),
        &mut alpha,
        &mut beta,
        &mut out,
    );
    let views = rebound
        .as_ref()
        .map(|(a, b)| (a.submat(.., ..), b.submat(.., ..)));
    let (a, b) = views.as_ref().map_or((a, b), |(a, b)| (a, b));
    gemm_axpy_into_view_threshold_tiled::<F, O>(choice, alpha, (a, b), beta, out, threshold, None);
}

fn gemm_axpy_into_view_threshold_tiled<F, O: ObservationPolicy>(
    choice: Routes,
    alpha: F,
    (a, b): (&MatView<'_, F>, &MatView<'_, F>),
    beta: F,
    mut out: MatViewMut<'_, F>,
    threshold: PanelThreshold,
    mut work: Option<&mut UpdateWorkspace<'_, F>>,
) where
    F: FiniteField,
{
    let (m, k) = (a.rows(), a.cols());
    let (kb, n) = (b.rows(), b.cols());
    assert_eq!(
        k, kb,
        "gemm_axpy_with_workspace: inner dimensions must match ({} vs {})",
        k, kb
    );
    assert_eq!(
        (m, n),
        (out.rows(), out.cols()),
        "gemm_axpy_with_workspace: output shape mismatch (expected {}×{}, got {}×{})",
        m,
        n,
        out.rows(),
        out.cols()
    );
    if m == 0 || n == 0 {
        O::gemm_axpy_route(GemmAxpyRoute::PerCell);
        return;
    }
    if k == 0 {
        // Empty inner dim: A·B is the zero matrix, so out ← β · out.
        for i in 0..m {
            scale_slice(out.row_slice_mut(i), &beta);
        }
        O::gemm_axpy_route(GemmAxpyRoute::PerCell);
        return;
    }
    let sample = &a.row_slice(0)[0];
    let zero = sample.zero_like();
    let capability = sample.gemm_capability_for(choice, m, k, n);
    if capability.panels
        && offer_fused_panel(
            choice,
            (&alpha, &beta),
            (a, b),
            &mut out,
            threshold.for_fused_entry(),
            O::ENABLED,
            work.as_deref_mut().map(|w| &mut *w.panels),
        )
    {
        O::gemm_axpy_route(GemmAxpyRoute::WholeGemm);
        return;
    }
    view_product::<F, _, _, O>(
        choice,
        (a, b),
        &zero,
        Some((&alpha, &beta)),
        out,
        capability,
        work,
    );
}

/// Overwrites every cell with `value`. [`slice::fill`] also clones and drops a
/// field handle on each call.
#[inline]
pub(super) fn assign_all<F: FiniteField>(cells: &mut [F], value: &F) {
    for cell in cells {
        cell.clone_from(value);
    }
}

/// Gather logical entries, including the implicit zeros of a triangular block.
fn gather_rows<F: FiniteField>(a: &(impl MatrixLike<F> + ?Sized), dst: &mut Vec<F>) {
    dst.clear();
    dst.reserve(a.rows() * a.cols());
    for i in 0..a.rows() {
        if let Some(row) = a.stored_row(i) {
            dst.extend_from_slice(row);
        } else {
            dst.extend((0..a.cols()).map(|j| resolved_get(a, i, j, None)));
        }
    }
}

/// Nonempty product after panel refusal. Absent factors mean overwrite:
/// even multiplying the old output by zero could read a foreign field.
fn view_product<
    F: FiniteField,
    A: MatrixLike<F> + ?Sized,
    B: MatrixLike<F> + ?Sized,
    O: ObservationPolicy,
>(
    choice: Routes,
    (a, b): (&A, &B),
    zero: &F,
    factors: Option<(&F, &F)>,
    mut out: MatViewMut<'_, F>,
    capability: GemmCapability,
    work: Option<&mut UpdateWorkspace<'_, F>>,
) {
    let (m, k, n) = (a.rows(), a.cols(), b.cols());
    let mut local = UpdateBuffers::default();
    let (buffers, fields) = if let Some(w) = work {
        (&mut *w.buffers, Some(&mut *w.fields))
    } else {
        (&mut local, None)
    };
    let a_flat = &mut buffers.left;
    let right = &mut buffers.transpose;
    let row_major = factors.is_none() && capability.row_major;
    let transposed = capability.classical || (factors.is_none() && capability.overwrite_transposed);
    let offer = (row_major || transposed) && gemm_axpy_route(m, k, n) == GemmAxpyRoute::WholeGemm;
    if offer {
        gather_rows(a, a_flat);
        let contiguous = factors.is_none() && (m == 1 || out.parent_cols == n);
        let scratch = if contiguous {
            let start = out.row_offset * out.parent_cols + out.col_offset;
            let cells = &mut out.data[start..start + m * n];
            // Runtime kernels may inspect the destination's field handle.
            if F::zero_hint().is_none() {
                cells.fill(zero.clone());
            }
            cells
        } else {
            buffers.product.clear();
            buffers.product.resize(m * n, zero.clone());
            &mut buffers.product[..]
        };
        let mut fields = fields;
        let direct = if row_major {
            // Both orientations have the same size and never coexist.
            gather_rows(b, right.scratch_cells(k, n));
            with_lent_fields::<F, _>(fields.as_deref_mut(), |fields| {
                #[cfg(test)]
                let fields = fields.filter(|_| !gemm_loan_is_omitted());
                F::try_simd_gemm_row_major(
                    choice,
                    a_flat,
                    right.as_data_slice(),
                    m,
                    k,
                    n,
                    scratch,
                    fields,
                )
            })
        } else {
            false
        };
        let ran = direct || {
            right.transpose_from(choice, b);
            transposed
                && with_lent_fields::<F, _>(fields, |fields| {
                    #[cfg(test)]
                    let fields = fields.filter(|_| !gemm_loan_is_omitted());
                    F::try_simd_gemm_classical(
                        choice,
                        a_flat,
                        right.as_data_slice(),
                        m,
                        k,
                        n,
                        scratch,
                        fields,
                    )
                })
        };
        if ran {
            if contiguous {
                O::gemm_axpy_route(GemmAxpyRoute::WholeGemm);
                return;
            }
            let scratch = &buffers.product;
            if let Some((alpha, beta)) = factors {
                let one = zero.one_like();
                let subtract = *beta == one && *alpha == -one;
                for (i, products) in scratch.chunks_exact(n).enumerate() {
                    for (dst, prod) in out.row_slice_mut(i).iter_mut().zip(products) {
                        *dst = if subtract {
                            dst.clone() - prod.clone()
                        } else {
                            alpha.clone() * prod.clone() + beta.clone() * dst.clone()
                        };
                    }
                }
            } else {
                for (i, products) in scratch.chunks_exact(n).enumerate() {
                    out.row_slice_mut(i).clone_from_slice(products);
                }
            }
            O::gemm_axpy_route(GemmAxpyRoute::WholeGemm);
            return;
        }
    } else {
        right.transpose_from(choice, b);
    }
    let b_t = &*right;

    // The packed per-cell path has no volume gate: `dot_product_slices`
    // fills fresh `u16` scratch vectors on every call, which packing once
    // per call avoids at any size.
    let [a_pack_buf, b_pack_buf] = &mut buffers.packed;
    a_pack_buf.clear();
    b_pack_buf.clear();
    let packed = if F::try_pack_fp_medium_u16(b_t.as_data_slice(), b_pack_buf).is_some() {
        if !offer {
            gather_rows(a, a_flat);
        }
        F::try_pack_fp_medium_u16(a_flat, a_pack_buf)
            .map(|()| (a_pack_buf.as_slice(), b_pack_buf.as_slice()))
    } else {
        None
    };
    let tiles = gemm_tiles::<F>(m, k, n);
    let site = if let Some((alpha, beta)) = factors {
        gemm_axpy_cells(
            (a, a_flat),
            b_t,
            packed,
            zero,
            &mut out,
            tiles,
            |dst, prod| {
                *dst = alpha.clone() * prod + beta.clone() * dst.clone();
            },
        );
        GemmTileSite::MatrixGemmAxpyIntoView
    } else {
        gemm_axpy_cells(
            (a, a_flat),
            b_t,
            packed,
            zero,
            &mut out,
            tiles,
            F::clone_from,
        );
        GemmTileSite::MatrixGemmIntoView
    };
    O::gemm_tiles(site, tiles.0, tiles.1);
    O::gemm_axpy_route(GemmAxpyRoute::PerCell);
}

/// The per-cell tiles of [`view_product`]. Out of line,
/// so the dot loop's register allocation is independent of the dispatcher's
/// other routes. `write` reads the product where the dot loop left it: a
/// multi-word product passed by value is stored and copied before its first
/// use, a wide load the store buffer cannot forward.
#[inline(never)]
fn gemm_axpy_cells<F: FiniteField>(
    (a, row): (&(impl MatrixLike<F> + ?Sized), &mut Vec<F>),
    b_t: &FieldMatrix<F>,
    packed: Option<(&[u16], &[u16])>,
    zero: &F,
    out: &mut MatViewMut<'_, F>,
    (row_tile, col_tile): (usize, usize),
    write: impl Fn(&mut F, &F),
) {
    let (m, k, n) = (a.rows(), a.cols(), b_t.rows());
    debug_assert!(packed.is_none_or(|(a, b)| a.len() == m * k && b.len() == n * k));
    let mut i_end = 0;
    while i_end < m {
        let i_blk = i_end;
        i_end = i_blk + row_tile.min(m - i_blk);
        for (j_blk, j_end) in gemm_column_tiles(n, col_tile) {
            for i in i_blk..i_end {
                let a_row = a.stored_row(i).unwrap_or_else(|| {
                    row.clear();
                    row.extend((0..k).map(|t| resolved_get(a, i, t, None)));
                    row.as_slice()
                });
                debug_assert_eq!(a_row.len(), k);
                for j in j_blk..j_end {
                    let b_col = b_t.row(j);
                    debug_assert_eq!(b_col.len(), k);
                    // A panicking slice keeps a second copy of the loop for
                    // carriers without packed buffers.
                    let packed_prod = packed.and_then(|(a, b)| {
                        F::try_fp_simd_dot_packed_u16(
                            a.get(i * k..(i + 1) * k)?,
                            b.get(j * k..(j + 1) * k)?,
                        )
                    });
                    let prod = packed_prod.unwrap_or_else(|| {
                        crate::field::vec::dot_product_slices(a_row, b_col, zero)
                    });
                    write(&mut out.row_slice_mut(i)[j], &prod);
                }
            }
        }
    }
}

/// Runs the production GEMM AXPY dispatcher as `out ← a · b` for
/// test-support route observation.
///
/// # Panics
///
/// Panics when either operand is empty, when their inner dimensions differ,
/// or when `out` does not have the product shape.
///
/// Panics if operands it reads belong to different runtime fields, leaving the
/// destination's contents unspecified.
#[cfg(any(test, feature = "test-support"))]
pub fn run_gemm_axpy_dispatch_for_test<F: FiniteField>(
    a: &FieldMatrix<F>,
    b: &FieldMatrix<F>,
    out: &mut FieldMatrix<F>,
) {
    run_gemm_axpy_with_policy::<F, RecordObservations>(Routes::AUTOMATIC, a, b, out);
}

/// Computes the same product as [`run_gemm_axpy_dispatch_for_test`] with
/// quiet matrix dispatch witnesses. Field-specific test hooks remain active.
///
/// # Panics
///
/// Panics under the same conditions as [`run_gemm_axpy_dispatch_for_test`].
#[cfg(feature = "test-support")]
pub fn run_gemm_axpy_quiet_for_test<F: FiniteField>(
    a: &FieldMatrix<F>,
    b: &FieldMatrix<F>,
    out: &mut FieldMatrix<F>,
) {
    run_gemm_axpy_with_policy::<F, QuietObservations>(Routes::AUTOMATIC, a, b, out);
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn run_gemm_axpy_with_policy<F: FiniteField, O: ObservationPolicy>(
    choice: Routes,
    a: &FieldMatrix<F>,
    b: &FieldMatrix<F>,
    out: &mut FieldMatrix<F>,
) {
    assert!(a.rows() > 0 && a.cols() > 0 && b.cols() > 0);
    let one = a.get(0, 0).one_like();
    let zero = one.zero_like();
    let a_view = a.submat(.., ..);
    let b_view = b.submat(.., ..);
    let out_view = out.submat_mut(.., ..);
    gemm_update_entry::<F, O>(
        choice,
        one,
        &a_view,
        &b_view,
        zero,
        out_view,
        PanelThreshold::Structural,
    );
}

/// Diagonal handling for [`gemm_axpy_into_view_diag_with_panel_threshold`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnitDiag {
    /// Operand storage holds the actual diagonal values.
    Stored,
    /// The diagonal is logically all-ones; the kernel never reads the
    /// `[i, i]` storage cell.
    Implicit,
}

/// Read-time wrapper that returns `F::one()` for `get(i, i)` on any
/// [`MatrixLike`] operand and forwards every other read.
pub(crate) struct UnitDiagView<'a, F, M: ?Sized> {
    inner: &'a M,
    one: F,
    diag: UnitDiag,
}

impl<F: FiniteField, M: MatrixLike<F> + ?Sized> MatrixLike<F> for UnitDiagView<'_, F, M> {
    type Owned = FieldMatrix<F>;

    #[inline]
    fn rows(&self) -> usize {
        self.inner.rows()
    }

    #[inline]
    fn cols(&self) -> usize {
        self.inner.cols()
    }

    #[inline]
    fn get(&self, row: usize, col: usize) -> F {
        if self.diag == UnitDiag::Implicit && row == col {
            self.one.clone()
        } else {
            self.inner.get(row, col)
        }
    }

    fn get_with(&self, row: usize, col: usize, leaf: &mut dyn FnMut(F) -> Option<F>) -> Option<F> {
        if self.diag == UnitDiag::Implicit && row == col {
            leaf(self.one.clone())
        } else {
            self.inner.get_with(row, col, leaf)
        }
    }

    #[inline]
    fn get_one_policy_unchecked(&self, row: usize, col: usize) -> F {
        if self.diag == UnitDiag::Implicit && row == col {
            self.one.clone()
        } else {
            self.inner.get_one_policy_unchecked(row, col)
        }
    }

    fn transpose(&self) -> Self::Owned {
        let data = (0..self.cols())
            .flat_map(|col| (0..self.rows()).map(move |row| self.get(row, col)))
            .collect();
        FieldMatrix::from_raw_parts(self.cols(), self.rows(), data)
    }
}

/// [`gemm_axpy_with_workspace`] for operands with implicit unit diagonals: under
/// `UnitDiag::Implicit` a diagonal read of that operand yields `F::one()`
/// and its storage cell is not read.
///
/// # Complexity
///
/// Coefficient panels when admitted; otherwise `O(m · k · n)` field
/// operations through `MatrixLike::get`, with no transposed copy of `b`.
#[allow(clippy::too_many_arguments)]
pub(super) fn gemm_axpy_into_view_diag<F, A, B>(
    choice: Routes,
    diag_a: UnitDiag,
    alpha: F,
    a: &A,
    diag_b: UnitDiag,
    b: &B,
    beta: F,
    out: MatViewMut<'_, F>,
    work: Option<&mut UpdateWorkspace<'_, F>>,
) where
    F: FiniteField,
    A: MatrixLike<F> + ?Sized,
    B: MatrixLike<F> + ?Sized,
{
    gemm_axpy_into_view_diag_threshold_tiled::<F, A, B, RecordObservations>(
        choice,
        diag_a,
        alpha,
        a,
        diag_b,
        b,
        beta,
        out,
        PanelThreshold::Structural,
        work,
    );
}

/// Computes `out ← alpha · a · b + beta · out` with a caller-selected panel threshold.
/// Under `Structural`, fused panels require an immediate-base whole-product
/// kernel, which amortises gather, Karatsuba recombination and fold;
/// `MinVolume` and `Generic` remain caller overrides.
///
/// Operands may be strided; `UnitDiag::Implicit` supplies diagonal ones
/// without reading their storage.
/// Non-panel fields retain their ordinary routes. Panel work uses base-field
/// products plus coefficient gather and scatter; other routes take `O(m · k · n)`.
///
/// # Panics
///
/// Panics on incompatible matrix shapes.
///
/// Panics if the operands read violate the
/// [one-field rule](FieldMatrix#runtime-fields), leaving the destination's
/// contents unspecified.
#[allow(clippy::too_many_arguments)]
pub fn gemm_axpy_into_view_diag_with_panel_threshold<F, A, B>(
    diag_a: UnitDiag,
    alpha: F,
    a: &A,
    diag_b: UnitDiag,
    b: &B,
    beta: F,
    out: MatViewMut<'_, F>,
    threshold: PanelThreshold,
) where
    F: FiniteField,
    A: MatrixLike<F> + ?Sized,
    B: MatrixLike<F> + ?Sized,
{
    gemm_diag_dispatch(
        Routes::AUTOMATIC,
        diag_a,
        alpha,
        a,
        diag_b,
        b,
        beta,
        out,
        threshold,
    );
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn gemm_diag_dispatch<F, A, B>(
    routes: Routes,
    diag_a: UnitDiag,
    mut alpha: F,
    a: &A,
    diag_b: UnitDiag,
    b: &B,
    mut beta: F,
    mut out: MatViewMut<'_, F>,
    threshold: PanelThreshold,
) where
    F: FiniteField,
    A: MatrixLike<F> + ?Sized,
    B: MatrixLike<F> + ?Sized,
{
    if let Some((a, b)) = resolve_update((diag_a, a), (diag_b, b), &mut alpha, &mut beta, &mut out)
    {
        return gemm_axpy_into_view_diag_threshold_tiled::<F, _, _, RecordObservations>(
            routes, diag_a, alpha, &a, diag_b, &b, beta, out, threshold, None,
        );
    }
    gemm_axpy_into_view_diag_threshold_tiled::<F, _, _, RecordObservations>(
        routes, diag_a, alpha, a, diag_b, b, beta, out, threshold, None,
    );
}

#[allow(clippy::too_many_arguments)]
fn gemm_axpy_into_view_diag_threshold_tiled<F, A, B, O: ObservationPolicy>(
    choice: Routes,
    diag_a: UnitDiag,
    alpha: F,
    a: &A,
    diag_b: UnitDiag,
    b: &B,
    beta: F,
    mut out: MatViewMut<'_, F>,
    threshold: PanelThreshold,
    work: Option<&mut UpdateWorkspace<'_, F>>,
) where
    F: FiniteField,
    A: MatrixLike<F> + ?Sized,
    B: MatrixLike<F> + ?Sized,
{
    let (m, k) = (a.rows(), a.cols());
    let (kb, n) = (b.rows(), b.cols());
    assert_eq!(
        k, kb,
        "gemm_axpy_into_view_diag: inner dimensions must match ({} vs {})",
        k, kb
    );
    assert_eq!(
        (m, n),
        (out.rows(), out.cols()),
        "gemm_axpy_into_view_diag: output shape mismatch (expected {}×{}, got {}×{})",
        m,
        n,
        out.rows(),
        out.cols()
    );
    if m == 0 || n == 0 {
        O::gemm_axpy_route(GemmAxpyRoute::PerCell);
        return;
    }
    if k == 0 {
        // Empty inner dim: A·B is the zero matrix, so out ← β · out.
        for i in 0..m {
            scale_slice(out.row_slice_mut(i), &beta);
        }
        O::gemm_axpy_route(GemmAxpyRoute::PerCell);
        return;
    }
    let zero: F = out.get(0, 0).zero_like();
    let one: F = zero.one_like();
    if F::gemm_capability(choice, m, k, n).panels {
        let a_unit = UnitDiagView {
            inner: a,
            one: one.clone(),
            diag: diag_a,
        };
        let b_unit = UnitDiagView {
            inner: b,
            one: one.clone(),
            diag: diag_b,
        };
        if offer_fused_panel(
            choice,
            (&alpha, &beta),
            (&a_unit, &b_unit),
            &mut out,
            threshold.for_fused_entry(),
            O::ENABLED,
            work.map(|w| &mut *w.panels),
        ) {
            O::gemm_axpy_route(GemmAxpyRoute::WholeGemm);
            return;
        }
    }
    // A unit-diagonal operand has no contiguous slice for
    // `dot_product_slices`, so the dot product is evaluated eagerly.
    let (row_tile, col_tile) = gemm_tiles::<F>(m, k, n);
    for i_blk in (0..m).step_by(row_tile) {
        let i_end = (i_blk + row_tile).min(m);
        for (j_blk, j_end) in gemm_column_tiles(n, col_tile) {
            for i in i_blk..i_end {
                for j in j_blk..j_end {
                    let mut acc = zero.clone();
                    for kk in 0..k {
                        let a_val = if diag_a == UnitDiag::Implicit && i == kk {
                            one.clone()
                        } else {
                            resolved_get(a, i, kk, None)
                        };
                        let b_val = if diag_b == UnitDiag::Implicit && kk == j {
                            one.clone()
                        } else {
                            resolved_get(b, kk, j, None)
                        };
                        acc += a_val * b_val;
                    }
                    let cell = &mut out.row_slice_mut(i)[j];
                    *cell = alpha.clone() * acc + beta.clone() * &*cell;
                }
            }
        }
    }
    O::gemm_axpy_route(GemmAxpyRoute::PerCell);
    O::gemm_tiles(GemmTileSite::MatrixGemmAxpyIntoViewDiag, row_tile, col_tile);
}

fn resolve_range(bounds: impl RangeBounds<usize>, upper: usize) -> (usize, usize) {
    let start = match bounds.start_bound() {
        Bound::Included(&s) => s,
        Bound::Excluded(&s) => s + 1,
        Bound::Unbounded => 0,
    };
    let end = match bounds.end_bound() {
        Bound::Included(&e) => e + 1,
        Bound::Excluded(&e) => e,
        Bound::Unbounded => upper,
    };
    assert!(
        start <= end,
        "range start ({}) must be <= end ({})",
        start,
        end
    );
    assert!(
        end <= upper,
        "range end ({}) exceeds upper bound ({})",
        end,
        upper
    );
    (start, end)
}

#[cfg(test)]
mod cell_store_tests;

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::field::test_random_matrix::{random_fp, random_gf2m_wide_1};
    use crate::gf2m::{Gf2mElement, Gf2mField, Poly11b};
    use crate::gfp::Fp;
    use proptest::prelude::*;

    #[cfg(feature = "parallel")]
    pub(crate) fn assert_library_wait_preserves<T: std::fmt::Debug + PartialEq>(
        seed: impl FnOnce() + Send,
        sibling: impl FnOnce() + Send,
        read: impl Fn() -> T + Send,
    ) {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(1)
            .build()
            .unwrap();
        pool.install(|| {
            rayon::join(
                move || {
                    seed();
                    let expected = read();
                    assert_eq!(
                        exclude_pool_waits(rayon::yield_now),
                        Some(rayon::Yield::Executed)
                    );
                    assert_eq!(read(), expected);
                },
                sibling,
            );
        });
    }

    #[test]
    fn reused_scratch_holds_only_the_new_cells_and_handles() {
        let stale = Gf2mField::new(4, 0x13).element(7);
        let field = Gf2mField::gf256();
        let of = |rows, cols| {
            let cells = (0..rows * cols).map(|i| field.element(i as u64 % 251));
            FieldMatrix::from_row_major(rows, cols, cells.collect())
        };
        let orders = [0usize, 1, 63, 64, 65];
        for (before, n) in orders.into_iter().flat_map(|m| orders.map(|n| (m, n))) {
            let source = of(n, n);
            let owned = |m: &FieldMatrix<Gf2mElement>| {
                let mut cells = m.as_data_slice().iter();
                cells.all(|cell| cell.shares_handle(&field.zero()))
            };
            let scratch = FieldMatrix::new(before, before, stale.clone());

            let mut copy = scratch.clone();
            copy.copy_from_matrix(&source);
            assert_eq!(copy, source, "{before} to {n}");
            assert!(owned(&copy), "{before} to {n}");

            // Spare capacity separates the reusing refill from a fresh one.
            for spare in [0, 65 * 65] {
                let mut filled = scratch.clone();
                filled.data.vec_mut().backing_mut().reserve(spare);
                filled.refill(n, n, field.element(3));
                assert_eq!(filled, FieldMatrix::new(n, n, field.element(3)));
                assert!(owned(&filled), "{before} to {n}");
            }

            if n > 0 {
                let mut viewed = scratch.clone();
                let mut view = viewed.scratch_view(n, n, || field.zero());
                view.assign(&source);
                assert_eq!(view.to_owned(), source, "{before} to {n}");
                assert!(owned(&view.to_owned()), "{before} to {n}");
            }
        }
    }

    #[test]
    fn scratch_keeps_the_cells_a_writer_overwrites() {
        let zero = Gf2mField::gf256().zero();
        let orders = [0usize, 1, 63, 64, 65];
        for (before, n) in orders.into_iter().flat_map(|m| orders.map(|n| (m, n))) {
            let scratch = FieldMatrix::new(before, before, zero.clone());
            let (held, len) = (before * before, n * n);
            assert_eq!(scratch.clone().scratch_cells(n, n).len(), held.min(len));
            if n > 0 {
                let mut viewed = scratch;
                viewed.scratch_view(n, n, || zero.clone());
                assert_eq!(viewed.data.vec().len(), held.max(len));
            }
        }
    }

    #[test]
    #[should_panic(expected = "FieldMatrix::new: rows * cols overflows usize")]
    fn new_rejects_an_overflowing_shape() {
        FieldMatrix::new(usize::MAX, 2, Fp::<7>::new(1));
    }

    #[test]
    #[should_panic(expected = "rows * cols overflows usize")]
    fn ones_rejects_an_overflowing_shape() {
        FieldMatrix::<Fp<7>>::ones(1 << 32, 1 << 32);
    }

    #[cfg(feature = "rand")]
    #[test]
    #[should_panic(expected = "FieldMatrix::random: rows * cols overflows usize")]
    fn random_rejects_an_overflowing_shape() {
        FieldMatrix::<Fp<7>>::random_seeded(1 << 32, 1 << 32, 1);
    }

    #[test]
    fn gemm_tile_pair_shares_half_of_l2_between_the_blocks() {
        const L2: usize = 512 << 10;
        let wide = usize::MAX;
        // Eight-byte elements: k = 64, 128 and 192 give 256, 128 and 85.
        assert_eq!(gemm_tile_pair(L2, 8, wide, 64, wide), (256, 256));
        assert_eq!(gemm_tile_pair(L2, 8, wide, 128, wide), (128, 128));
        assert_eq!(gemm_tile_pair(L2, 8, wide, 192, wide), (85, 85));
        assert_eq!(gemm_tile_pair(L2, 8, wide, 4096, wide), (4, 4));
        assert_eq!(gemm_tile_pair(L2, 1, wide, 4096, wide), (32, 32));
        // A k at which one row of each block exceeds half of L2 keeps T = 1.
        for k in [L2 / 32, L2 / 32 + 1, L2, usize::MAX] {
            assert_eq!(gemm_tile_pair(L2, 8, wide, k, wide), (1, 1), "k = {k}");
        }
        assert_eq!(gemm_tile_pair(L2, 8, wide, L2 / 64, wide), (2, 2));
        // Dimensions below T bound their own extent, and a step stays positive.
        assert_eq!(gemm_tile_pair(L2, 8, 3, 64, 5), (3, 5));
        assert_eq!(gemm_tile_pair(L2, 8, 0, 64, 0), (1, 1));
        assert_eq!(gemm_tile_pair(L2, 8, 1000, 0, 1000), (1000, 1000));
        assert_eq!(gemm_tile_pair(L2, 0, wide, 64, wide), (2048, 2048));
        // T − 1, T and T + 1 in either dimension.
        for (m, n, expected) in [
            (127, 129, (127, 128)),
            (128, 128, (128, 128)),
            (129, 127, (128, 127)),
        ] {
            assert_eq!(gemm_tile_pair(L2, 8, m, 128, n), expected, "{m}x128x{n}");
        }
        assert_eq!(gemm_tile_pair(0, 8, 9, 64, 9), (1, 1));
    }

    /// One worker: the waiting side's `yield_now` runs the joined sibling,
    /// which records without a frame of its own, on the waiting thread.
    #[cfg(feature = "parallel")]
    fn observe_while_sibling_records(
        wait: fn() -> Option<rayon::Yield>,
    ) -> (Option<rayon::Yield>, GemmObservation) {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(1)
            .build()
            .unwrap();
        pool.install(|| {
            rayon::join(
                || observe_gemm(wait),
                || record_gemm_tiles(GemmTileSite::MatrixGemm, 3, 5),
            )
            .0
        })
    }

    #[cfg(feature = "parallel")]
    #[test]
    fn pool_partitions_return_their_callbacks_gemm_observations() {
        use crate::compute::partition::{for_each_partition, PartitionDispatch};
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(2)
            .build()
            .unwrap();
        for partitions in [1, 2, 3] {
            let mut outputs = vec![0u8; 65];
            let mut workspaces = vec![(); partitions];
            let ((), observed) = pool.install(|| {
                observe_gemm(|| {
                    for_each_partition(
                        PartitionDispatch::Pool,
                        &mut outputs,
                        &mut workspaces,
                        |_, _, _| record_gemm_tiles(GemmTileSite::MatrixGemm, 3, 5),
                    );
                })
            });
            assert_eq!(
                observed.tiles(),
                [GemmTileObservation {
                    site: GemmTileSite::MatrixGemm,
                    row_tile: 3,
                    col_tile: 5,
                }],
                "{partitions} partitions"
            );
        }
    }

    #[cfg(feature = "parallel")]
    #[test]
    fn pool_partitions_return_their_callbacks_kernel_counts() {
        use crate::compute::partition::{for_each_partition, PartitionDispatch};
        use crate::field::expr::{kernel_counts, reset_kernel_counts};
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(2)
            .build()
            .unwrap();
        for partitions in [1, 2, 3] {
            let mut outputs = vec![0u8; 65];
            let mut workspaces = vec![(); partitions];
            let counts = pool.install(|| {
                reset_kernel_counts();
                for_each_partition(
                    PartitionDispatch::Pool,
                    &mut outputs,
                    &mut workspaces,
                    |_, _, _| {
                        let a = FieldMatrix::<Fp<7>>::identity(3);
                        let _: FieldMatrix<Fp<7>> = (&a * &a + &a).into();
                    },
                );
                kernel_counts()
            });
            assert_eq!(
                counts.gemm_with_beta, partitions as u64,
                "{partitions} partitions"
            );
        }
    }

    /// Partition `p` of 65 items writes a value that falls with `p`: the last
    /// record comes from the last partition, the maximum from the first.
    #[cfg(feature = "parallel")]
    #[test]
    fn pool_partitions_merge_last_and_max_records_in_partition_order() {
        use crate::compute::field::LAST_EFFECTIVE_SOA_CHUNK;
        use crate::compute::partition::{for_each_partition, PartitionDispatch};
        use crate::field::vec::MAX_EFFECTIVE_DOT_CHUNK_LEN;
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(2)
            .build()
            .unwrap();
        for partitions in [1, 2, 3] {
            let mut outputs = vec![0u8; 65];
            let mut workspaces = vec![(); partitions];
            let last_start =
                crate::compute::partition::partition_offset(65, partitions, partitions - 1);
            let observed = pool.install(|| {
                LAST_EFFECTIVE_SOA_CHUNK.set(Some(999));
                MAX_EFFECTIVE_DOT_CHUNK_LEN.set(1);
                for_each_partition(
                    PartitionDispatch::Pool,
                    &mut outputs,
                    &mut workspaces,
                    |_, items, _| {
                        LAST_EFFECTIVE_SOA_CHUNK.set(Some(100 - items.start));
                        MAX_EFFECTIVE_DOT_CHUNK_LEN
                            .set(MAX_EFFECTIVE_DOT_CHUNK_LEN.get().max(100 - items.start));
                    },
                );
                (
                    LAST_EFFECTIVE_SOA_CHUNK.get(),
                    MAX_EFFECTIVE_DOT_CHUNK_LEN.get(),
                )
            });
            assert_eq!(
                observed,
                (Some(100 - last_start), 100),
                "{partitions} partitions"
            );
        }
    }

    #[cfg(feature = "parallel")]
    #[test]
    fn a_library_pool_wait_excludes_a_sibling_it_runs() {
        let (yielded, observed) =
            observe_while_sibling_records(|| exclude_pool_waits(rayon::yield_now));
        assert_eq!(yielded, Some(rayon::Yield::Executed));
        assert_eq!(observed, GemmObservation::default());
    }

    #[cfg(feature = "parallel")]
    #[test]
    fn a_library_pool_wait_excludes_a_siblings_kernel_counts() {
        use crate::field::expr::{kernel_counts, reset_kernel_counts};
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(1)
            .build()
            .unwrap();
        let (yielded, counts) = pool.install(|| {
            rayon::join(
                || {
                    reset_kernel_counts();
                    let yielded = exclude_pool_waits(rayon::yield_now);
                    (yielded, kernel_counts())
                },
                || {
                    let a = FieldMatrix::<Fp<7>>::identity(3);
                    let _: FieldMatrix<Fp<7>> = (&a * &a + &a).into();
                },
            )
            .0
        });
        assert_eq!(yielded, Some(rayon::Yield::Executed));
        assert_eq!(counts.gemm_with_beta, 0);
    }

    #[cfg(feature = "parallel")]
    #[test]
    fn a_pool_wait_in_the_observed_closure_counts_a_sibling_it_runs() {
        let (yielded, observed) = observe_while_sibling_records(rayon::yield_now);
        assert_eq!(yielded, Some(rayon::Yield::Executed));
        assert_eq!(
            observed.tiles(),
            [GemmTileObservation {
                site: GemmTileSite::MatrixGemm,
                row_tile: 3,
                col_tile: 5,
            }]
        );
    }

    type F = Fp<7>;
    fn f(v: u64) -> F {
        Fp::<7>::new(v)
    }

    // GF(2^4) with primitive polynomial x^4 + x + 1 = 0b10011.
    fn gf16() -> Gf2mField {
        Gf2mField::new(4, 0b10011)
    }

    fn gf16_mat(field: &Gf2mField, values: &[&[u64]]) -> FieldMatrix<Gf2mElement> {
        let rows: Vec<FieldVec<Gf2mElement>> = values
            .iter()
            .map(|row| FieldVec::from(row.iter().map(|v| field.element(*v)).collect::<Vec<_>>()))
            .collect();
        FieldMatrix::from_rows(rows)
    }

    #[test]
    fn tiled_transposes_match_the_definition() {
        use crate::reference::Extent;
        use std::num::NonZeroUsize;

        assert_eq!(
            transpose_tile_bytes(Routes::AUTOMATIC),
            crate::tuning::host_caches().line.max(1)
        );
        check_tiled_transposes(Routes::AUTOMATIC);
        for bytes in [1, 3, 16, 64, 4096, usize::MAX] {
            let route = Routes::AUTOMATIC
                .with_transpose_tile(Extent::Exactly(NonZeroUsize::new(bytes).unwrap()));
            assert_eq!(transpose_tile_bytes(route), bytes);
            check_tiled_transposes(route);
        }
    }

    /// The shapes exercise partial tiles and destinations reused across shapes.
    fn check_tiled_transposes(route: Routes) {
        use crate::gf2m::{Gf256, Poly11d};

        struct Wide;
        impl crate::gfpn::ConstQuotientConfig<6> for Wide {
            type BaseField = Fp<11>;
            const MODULUS: [Fp<11>; 6] = [Fp::new(2); 6];
        }
        fn check<E: FiniteField>(route: Routes, element: impl Fn(u64) -> E) {
            const SIDES: [usize; 8] = [0, 1, 4, 7, 8, 9, 17, 33];
            let mut owned = FieldMatrix::<E>::empty_scratch();
            let mut viewed = FieldMatrix::<E>::empty_scratch();
            for &rows in &SIDES {
                for &cols in &SIDES {
                    let mut a = FieldMatrix::new(rows, cols, element(0));
                    for r in 0..rows {
                        for c in 0..cols {
                            a.set(r, c, element((r * 31 + c * 7 + 1) as u64));
                        }
                    }
                    owned = a.transpose_reusing(route, Some(owned));
                    viewed.transpose_from(route, &a.submat(.., ..));
                    for t in [&a.transpose(), &owned, &viewed] {
                        assert_eq!(t.shape(), (cols, rows));
                        for r in 0..rows {
                            for c in 0..cols {
                                assert!(t.get(c, r) == a.get(r, c), "{rows}x{cols} at ({r}, {c})");
                            }
                        }
                    }
                }
            }
        }
        check(route, |v| Gf256::<Poly11d>::new(v as u8));
        check(route, f);
        let field = gf16();
        check(route, |v| field.element(v % 16));
        check(route, |v| {
            crate::gfpn::ConstQuotient::<6, Wide>::new([
                Fp::new(v),
                Fp::new(v + 1),
                Fp::new(0),
                Fp::new(3),
                Fp::new(v * 5),
                Fp::new(1),
            ])
        });
    }

    #[test]
    fn test_zeros_and_identity_construct_correctly() {
        let z = FieldMatrix::<F>::zeros(2, 3);
        assert_eq!(z.shape(), (2, 3));
        assert_eq!(z.get(1, 2), f(0));
        let id = FieldMatrix::<F>::identity(3);
        assert_eq!(id.get(2, 2), f(1));
        assert_eq!(id.get(0, 2), f(0));
    }

    #[test]
    #[should_panic(expected = "FieldMatrix::zeros: rows * cols overflows usize")]
    fn zeros_rejects_overflowing_shape() {
        let _ = FieldMatrix::<F>::zeros(usize::MAX / 2 + 1, 2);
    }

    #[test]
    fn unit_diagonal_transpose_materializes_the_logical_matrix() {
        let backing = FieldMatrix::new(2, 3, f(5));
        for diag in [UnitDiag::Stored, UnitDiag::Implicit] {
            let view = UnitDiagView {
                inner: &backing,
                one: f(1),
                diag,
            };
            let transposed = view.transpose();
            assert_eq!((transposed.rows(), transposed.cols()), (3, 2));
            for r in 0..3 {
                for c in 0..2 {
                    assert_eq!(transposed.get(r, c), view.get(c, r));
                }
            }
        }
    }

    #[test]
    fn test_set_and_get_round_trip() {
        let mut m = FieldMatrix::<F>::zeros(2, 2);
        m.set(0, 1, f(3));
        assert_eq!(m.get(0, 1), f(3));
        assert_eq!(m[(0, 1)], f(3));
    }

    #[test]
    #[should_panic(expected = "out of bounds")]
    fn test_get_out_of_bounds_panics() {
        let m = FieldMatrix::<F>::zeros(2, 2);
        let _ = m.get(3, 0);
    }

    #[test]
    fn test_row_and_col_views_expose_expected_elements() {
        let mut m = FieldMatrix::<F>::zeros(3, 3);
        m.set(0, 1, f(2));
        m.set(1, 1, f(5));
        m.set(2, 1, f(4));
        let c = m.col(1);
        assert_eq!(c.len(), 3);
        assert_eq!(c.get(0), f(2));
        assert_eq!(c.get(2), f(4));
        let vs: Vec<_> = m.col_iter(1).collect();
        assert_eq!(vs.len(), 3);
        let r = m.row(1);
        assert_eq!(r.len(), 3);
        assert_eq!(r[1], f(5));
    }

    #[test]
    fn test_submat_view_bounds_are_tight() {
        let mut m = FieldMatrix::<F>::zeros(4, 4);
        m.set(1, 1, f(2));
        m.set(2, 2, f(3));
        let v = m.submat(1..=2, 1..=2);
        assert_eq!(v.rows(), 2);
        assert_eq!(v.cols(), 2);
        assert_eq!(v.get(0, 0), f(2));
        assert_eq!(v.get(1, 1), f(3));
    }

    #[test]
    fn test_submat_mut_fill_writes_only_window() {
        let mut m = FieldMatrix::<F>::zeros(3, 3);
        m.submat_mut(0..2, 1..3).fill(f(5));
        assert_eq!(m.get(0, 0), f(0));
        assert_eq!(m.get(0, 1), f(5));
        assert_eq!(m.get(1, 2), f(5));
        assert_eq!(m.get(2, 2), f(0));
    }

    #[test]
    fn test_swap_rows_and_scale_row_row_ops() {
        let mut m = FieldMatrix::<F>::zeros(3, 3);
        m.set(0, 0, f(1));
        m.set(1, 0, f(2));
        m.swap_rows(0, 1);
        assert_eq!(m.get(0, 0), f(2));
        assert_eq!(m.get(1, 0), f(1));
        m.scale_row(0, f(3));
        assert_eq!(m.get(0, 0), f(6));
    }

    #[test]
    fn test_axpy_row_applies_fma_to_target_row() {
        let mut m = FieldMatrix::<F>::zeros(2, 2);
        m.set(0, 0, f(1));
        m.set(1, 0, f(3));
        m.axpy_row(1, 0, f(2));
        assert_eq!(m.get(1, 0), f(3) + f(2) * f(1));
    }

    #[test]
    fn test_transpose_and_diag_shapes_match() {
        let mut m = FieldMatrix::<F>::zeros(2, 3);
        m.set(0, 2, f(3));
        let t = m.transpose();
        assert_eq!(t.shape(), (3, 2));
        assert_eq!(t.get(2, 0), f(3));
        let id = FieldMatrix::<F>::identity(3);
        assert_eq!(id.diag().len(), 3);
        assert_eq!(id.trace(), f(3));
        assert!(id.is_symmetric());
    }

    #[test]
    fn test_matvec_identity_and_general_over_fp() {
        let id = FieldMatrix::<F>::identity(3);
        let x = FieldVec::from(vec![f(1), f(2), f(3)]);
        let y = id.matvec(&x);
        assert_eq!(y[0], f(1));
        assert_eq!(y[2], f(3));

        let mut m = FieldMatrix::<F>::zeros(2, 3);
        m.set(0, 0, f(1));
        m.set(0, 1, f(2));
        m.set(1, 2, f(3));
        let x = FieldVec::from(vec![f(1), f(1), f(2)]);
        let y = m.matvec(&x);
        assert_eq!(y[0], f(1) + f(2));
        assert_eq!(y[1], f(6));
        let yt = m.matvec_transpose(&FieldVec::from(vec![f(1), f(1)]));
        assert_eq!(yt[2], f(3));
    }

    #[test]
    fn test_matvec_over_gf2m_runtime_field() {
        let field = gf16();
        // 2x3 matrix
        //   [ α^1  α^2  0 ]
        //   [ 0    α^3  α^5 ]
        let m = gf16_mat(&field, &[&[2, 4, 0], &[0, 8, 6]]);
        let x = FieldVec::from(vec![field.element(3), field.element(5), field.element(7)]);
        let y = m.matvec(&x);
        // y[0] = 2·3 + 4·5 + 0·7, y[1] = 0·3 + 8·5 + 6·7, using GF(16) mul.
        let expected0 = field.element(2) * field.element(3) + field.element(4) * field.element(5);
        let expected1 = field.element(8) * field.element(5) + field.element(6) * field.element(7);
        assert_eq!(y[0], expected0);
        assert_eq!(y[1], expected1);
    }

    #[test]
    fn test_add_sub_neg_element_wise() {
        let mut a = FieldMatrix::<F>::zeros(2, 2);
        let mut b = FieldMatrix::<F>::zeros(2, 2);
        a.set(0, 0, f(5));
        b.set(0, 0, f(3));
        let sum: FieldMatrix<F> = (&a + &b).into();
        let diff: FieldMatrix<F> = &a - &b;
        let neg: FieldMatrix<F> = (-&a).into();
        assert_eq!(sum.get(0, 0), f(1));
        assert_eq!(diff.get(0, 0), f(2));
        assert_eq!(neg.get(0, 0), f(7 - 5));
    }

    #[test]
    fn test_mul_identity_returns_identity() {
        let a = FieldMatrix::<F>::identity(3);
        let b = FieldMatrix::<F>::identity(3);
        let c: FieldMatrix<F> = (&a * &b).into();
        assert_eq!(c, FieldMatrix::<F>::identity(3));
    }

    #[test]
    fn test_mul_rectangular_dimensions_match() {
        let mut a = FieldMatrix::<F>::zeros(2, 3);
        a.set(0, 0, f(1));
        a.set(0, 1, f(2));
        a.set(1, 2, f(3));
        let mut b = FieldMatrix::<F>::zeros(3, 2);
        b.set(0, 0, f(1));
        b.set(1, 1, f(4));
        b.set(2, 0, f(5));
        let c: FieldMatrix<F> = (&a * &b).into();
        assert_eq!(c.shape(), (2, 2));
        assert_eq!(c.get(0, 0), f(1));
        assert_eq!(c.get(0, 1), f(2) * f(4));
        assert_eq!(c.get(1, 0), f(3) * f(5));
    }

    #[test]
    fn test_mul_over_gf2m_runtime_field() {
        let field = gf16();
        let a = gf16_mat(&field, &[&[2, 4, 0], &[0, 8, 6]]);
        let b = gf16_mat(&field, &[&[1, 3], &[5, 0], &[0, 7]]);
        let c = crate::field::matrix::gemm(&a, &b);
        assert_eq!(c.shape(), (2, 2));
        // c[0][0] = 2·1 + 4·5 + 0·0.
        let expected_00 = field.element(2) * field.element(1) + field.element(4) * field.element(5);
        assert_eq!(c.get(0, 0), expected_00);
        // c[1][1] = 0·3 + 8·0 + 6·7.
        let expected_11 = field.element(6) * field.element(7);
        assert_eq!(c.get(1, 1), expected_11);
    }

    #[test]
    fn test_scalar_mul_both_sides_agree() {
        let mut a = FieldMatrix::<F>::zeros(2, 2);
        a.set(0, 1, f(3));
        let r1: FieldMatrix<F> = (&a * f(2)).into();
        let r2: FieldMatrix<F> = (f(2) * &a).into();
        assert_eq!(r1, r2);
        assert_eq!(r1.get(0, 1), f(6));
    }

    #[test]
    fn test_left_scalar_mul_fp_matches_right() {
        let mut a = FieldMatrix::<Fp<7>>::zeros(2, 2);
        a.set(0, 0, Fp::<7>::new(1));
        a.set(0, 1, Fp::<7>::new(3));
        a.set(1, 0, Fp::<7>::new(5));
        let k = Fp::<7>::new(4);
        let right_ref: FieldMatrix<Fp<7>> = (&a * k).into();
        let left_ref: FieldMatrix<Fp<7>> = (k * &a).into();
        assert_eq!(right_ref, left_ref);
        let right_owned: FieldMatrix<Fp<7>> = (a.clone() * k).into();
        let left_owned: FieldMatrix<Fp<7>> = (k * a.clone()).into();
        assert_eq!(right_owned, left_owned);
        assert_eq!(right_owned, right_ref);
    }

    #[test]
    fn test_left_scalar_mul_goldilocks_matches_right() {
        use crate::gfp::specialized::GoldilocksFp;
        let mut a = FieldMatrix::<GoldilocksFp>::zeros(2, 2);
        a.set(0, 0, GoldilocksFp::new(7));
        a.set(0, 1, GoldilocksFp::new(11));
        a.set(1, 1, GoldilocksFp::new(13));
        let k = GoldilocksFp::new(5);
        let right_ref: FieldMatrix<GoldilocksFp> = (&a * k).into();
        let left_ref: FieldMatrix<GoldilocksFp> = (k * &a).into();
        assert_eq!(right_ref, left_ref);
        let right_owned: FieldMatrix<GoldilocksFp> = (a.clone() * k).into();
        let left_owned: FieldMatrix<GoldilocksFp> = (k * a.clone()).into();
        assert_eq!(right_owned, left_owned);
        assert_eq!(right_owned, right_ref);
    }

    // GF(7²) and GF(7³) with simple non-residues.
    pub(super) struct MatScalarQ7Cfg;
    impl crate::gfpn::ExtConfig for MatScalarQ7Cfg {
        type BaseField = Fp<7>;
        const NON_RESIDUE: Fp<7> = Fp::<7>::new(3);
    }

    pub(super) struct MatScalarC7Cfg;
    impl crate::gfpn::ExtConfig for MatScalarC7Cfg {
        type BaseField = Fp<7>;
        const NON_RESIDUE: Fp<7> = Fp::<7>::new(3);
    }

    #[test]
    fn test_left_scalar_mul_quadratic_ext_matches_right() {
        use crate::gfpn::QuadraticExt;
        type Q = QuadraticExt<MatScalarQ7Cfg>;
        let a00 = Q::new(Fp::<7>::new(2), Fp::<7>::new(1));
        let a01 = Q::new(Fp::<7>::new(5), Fp::<7>::new(3));
        let mut a = FieldMatrix::<Q>::zeros(2, 2);
        a.set(0, 0, a00);
        a.set(0, 1, a01);
        let k = Q::new(Fp::<7>::new(4), Fp::<7>::new(6));
        let right_ref: FieldMatrix<Q> = (&a * k).into();
        let left_ref: FieldMatrix<Q> = (k * &a).into();
        assert_eq!(right_ref, left_ref);
        let right_owned: FieldMatrix<Q> = (a.clone() * k).into();
        let left_owned: FieldMatrix<Q> = (k * a.clone()).into();
        assert_eq!(right_owned, left_owned);
        assert_eq!(right_owned, right_ref);
    }

    #[test]
    fn test_left_scalar_mul_cubic_ext_matches_right() {
        use crate::gfpn::CubicExt;
        type C = CubicExt<MatScalarC7Cfg>;
        let a00 = C::new(Fp::<7>::new(2), Fp::<7>::new(1), Fp::<7>::new(0));
        let a01 = C::new(Fp::<7>::new(5), Fp::<7>::new(3), Fp::<7>::new(4));
        let mut a = FieldMatrix::<C>::zeros(2, 2);
        a.set(0, 0, a00);
        a.set(0, 1, a01);
        let k = C::new(Fp::<7>::new(4), Fp::<7>::new(6), Fp::<7>::new(2));
        let right_ref: FieldMatrix<C> = (&a * k).into();
        let left_ref: FieldMatrix<C> = (k * &a).into();
        assert_eq!(right_ref, left_ref);
        let right_owned: FieldMatrix<C> = (a.clone() * k).into();
        let left_owned: FieldMatrix<C> = (k * a.clone()).into();
        assert_eq!(right_owned, left_owned);
        assert_eq!(right_owned, right_ref);
    }

    // GF(2^4) with irreducible x^4 + x + 1: `MODULUS` stores the low m bits,
    // the leading term being implicit, hence `0b0011`.
    struct MatScalarGf2m4Cfg;
    impl crate::gf2m::Gf2mWideConfig<1> for MatScalarGf2m4Cfg {
        const M: usize = 4;
        const MODULUS: [u64; 1] = [0b0011];
        const NAME: &'static str = "MatScalarGf2m4Cfg";
    }

    #[test]
    fn small_degree_schur_uses_strided_operands_in_place() {
        type W = crate::gf2m::Gf2mWide<1, MatScalarGf2m4Cfg>;
        let left = FieldMatrix::<W>::identity(67);
        let right =
            crate::bench_seed::gf2m_wide_1_matrix_from_seed::<MatScalarGf2m4Cfg>(68, 69, 13);
        let mut out = right.clone();
        let mut expected = out.clone();
        for row in 0..65 {
            for col in 0..65 {
                expected.row_mut(row + 2)[col + 1] += right.get(row + 1, col + 3);
            }
        }
        reset_fieldmatrix_new_count();
        assert!(W::try_simd_schur_update(
            Routes::AUTOMATIC,
            &left.submat(1..66, 1..66),
            &right.submat(1..66, 3..68),
            &mut out.submat_mut(2..67, 1..66),
            None,
        ));
        assert_eq!(out, expected);
        assert_eq!(fieldmatrix_new_count(), 0);
    }

    #[test]
    fn test_left_scalar_mul_gf2m_wide_matches_right() {
        use crate::gf2m::Gf2mWide;
        type W = Gf2mWide<1, MatScalarGf2m4Cfg>;
        let a00 = W::new([0b0110]); // α^2 + α
        let a01 = W::new([0b1001]); // α^3 + 1
        let mut a = FieldMatrix::<W>::zeros(2, 2);
        a.set(0, 0, a00);
        a.set(0, 1, a01);
        let k = W::new([0b0011]); // α + 1
        let right_ref: FieldMatrix<W> = (&a * k).into();
        let left_ref: FieldMatrix<W> = (k * &a).into();
        assert_eq!(right_ref, left_ref);
        let right_owned: FieldMatrix<W> = (a.clone() * k).into();
        let left_owned: FieldMatrix<W> = (k * a.clone()).into();
        assert_eq!(right_owned, left_owned);
        assert_eq!(right_owned, right_ref);
    }

    #[test]
    fn test_right_scalar_mul_gf2m_element_generic() {
        use crate::matrix_like::MatrixLike;
        let field = gf16();
        let values: &[&[u64]] = &[&[1, 2, 3], &[4, 5, 6], &[7, 8, 9]];
        let m = gf16_mat(&field, values);
        let k = field.element(11); // arbitrary non-zero scalar

        let right_ref = &m * k.clone();
        let right_owned = m.clone() * k.clone();

        for (r, row) in values.iter().enumerate() {
            for (c, v) in row.iter().enumerate() {
                let expected = field.element(*v) * k.clone();
                assert_eq!(
                    <_ as MatrixLike<Gf2mElement>>::get(&right_ref, r, c),
                    expected
                );
                assert_eq!(
                    <_ as MatrixLike<Gf2mElement>>::get(&right_owned, r, c),
                    expected
                );
            }
        }

        assert_eq!(<_ as MatrixLike<Gf2mElement>>::shape(&right_ref), (3, 3));
        assert_eq!(<_ as MatrixLike<Gf2mElement>>::shape(&right_owned), (3, 3));
    }

    #[test]
    fn test_display_contains_corner_borders() {
        let m = FieldMatrix::<F>::identity(2);
        let s = format!("{}", m);
        assert!(s.contains('┌'));
        assert!(s.contains('└'));
    }

    #[test]
    fn test_matrixlike_trait_on_field_matrix_forwards_to_inherent() {
        let mut m = FieldMatrix::<F>::zeros(2, 2);
        <FieldMatrix<F> as MatrixLikeMut<F>>::set(&mut m, 1, 0, f(4));
        assert_eq!(<FieldMatrix<F> as MatrixLike<F>>::get(&m, 1, 0), f(4));
        assert_eq!(<FieldMatrix<F> as MatrixLike<F>>::shape(&m), (2, 2));
    }

    #[test]
    fn test_matrixlike_trait_on_matview_honours_window() {
        let mut m = FieldMatrix::<F>::zeros(3, 3);
        m.set(1, 1, f(2));
        let v = m.submat(1..3, 1..3);
        assert_eq!(<MatView<F> as MatrixLike<F>>::rows(&v), 2);
        assert_eq!(<MatView<F> as MatrixLike<F>>::get(&v, 0, 0), f(2));
    }

    #[test]
    fn test_matview_transpose_materialises_owned() {
        let mut m = FieldMatrix::<F>::zeros(3, 3);
        m.set(0, 1, f(2));
        m.set(1, 2, f(5));
        let v = m.submat(0..2, 0..3);
        let t: FieldMatrix<F> = <MatView<F> as MatrixLike<F>>::transpose(&v);
        assert_eq!(t.shape(), (3, 2));
        assert_eq!(t.get(1, 0), f(2));
        assert_eq!(t.get(2, 1), f(5));
    }

    #[test]
    fn test_matview_mut_transpose_materialises_owned() {
        let mut m = FieldMatrix::<F>::zeros(3, 3);
        m.set(0, 1, f(2));
        let v = m.submat_mut(0..2, 0..2);
        let t: FieldMatrix<F> = <MatViewMut<F> as MatrixLike<F>>::transpose(&v);
        assert_eq!(t.shape(), (2, 2));
        assert_eq!(t.get(1, 0), f(2));
    }

    #[test]
    fn test_from_rows_roundtrip_preserves_entries() {
        let r0 = FieldVec::from(vec![f(1), f(2)]);
        let r1 = FieldVec::from(vec![f(3), f(4)]);
        let m = FieldMatrix::from_rows(vec![r0, r1]);
        assert_eq!(m.shape(), (2, 2));
        assert_eq!(m.get(1, 1), f(4));
    }

    #[test]
    fn test_to_sparse_emits_only_non_zero_entries() {
        let mut m = FieldMatrix::<F>::zeros(3, 3);
        m.set(0, 0, f(1));
        m.set(1, 2, f(5));
        m.set(2, 1, f(3));
        let s = m.to_sparse();
        assert_eq!(s.shape(), (3, 3));
        assert_eq!(s.nnz(), 3);
        // CSR stores row-major; row_ptr marks row boundaries.
        let (row_ptr, col_idx, values) = s.as_raw_parts();
        assert_eq!(row_ptr, &[0, 1, 2, 3]);
        assert_eq!(col_idx, &[0, 2, 1]);
        assert_eq!(values, &[f(1), f(5), f(3)]);
    }

    #[test]
    fn test_to_sparse_empty_matrix_is_empty_sparse() {
        let m = FieldMatrix::<F>::zeros(0, 4);
        let s = m.to_sparse();
        assert_eq!(s.shape(), (0, 4));
        assert_eq!(s.nnz(), 0);
    }

    // Dimensions stay ≤ 6 to keep the `n³` proptest cases inside the
    // fast-tier budget.

    fn random_gf2m_matrix_with_mask(
        field: &Gf2mField,
        rows: usize,
        cols: usize,
        seed: u64,
        mask: u64,
    ) -> FieldMatrix<Gf2mElement> {
        use rand::{Rng, SeedableRng};
        let mut rng = rand::rngs::StdRng::seed_from_u64(seed);
        let mut data = FieldVec::with_capacity(rows * cols);
        for _ in 0..(rows * cols) {
            data.push(field.element(rng.gen::<u64>() & mask));
        }
        // Construct row-by-row via from_rows to avoid touching the
        // ConstField-only `zeros` constructor.
        let mut rows_vec: Vec<FieldVec<Gf2mElement>> = Vec::with_capacity(rows);
        let mut iter = data.into_iter();
        for _ in 0..rows {
            let mut row = FieldVec::with_capacity(cols);
            for _ in 0..cols {
                row.push(iter.next().unwrap());
            }
            rows_vec.push(row);
        }
        FieldMatrix::from_rows(rows_vec)
    }

    fn random_gf16_matrix(
        field: &Gf2mField,
        rows: usize,
        cols: usize,
        seed: u64,
    ) -> FieldMatrix<Gf2mElement> {
        random_gf2m_matrix_with_mask(field, rows, cols, seed, 0xF)
    }

    #[test]
    fn test_gemm_m_times_zero_times_zero_times_n_returns_zero_matrix() {
        let a = FieldMatrix::<F>::zeros(3, 0);
        let b = FieldMatrix::<F>::zeros(0, 2);
        let out: FieldMatrix<F> = (&a * &b).into();
        assert_eq!(out.rows(), 3);
        assert_eq!(out.cols(), 2);
        for r in 0..3 {
            for c in 0..2 {
                assert_eq!(out.get(r, c), f(0), "({}, {}) not zero", r, c);
            }
        }
    }

    #[test]
    fn test_gemm_empty_outer_dim_returns_empty_storage() {
        let field = gf16();
        let a_empty_rows = FieldMatrix::<Gf2mElement>::new(0, 3, field.element(0));
        let b = gf16_mat(&field, &[&[1, 2], &[3, 4], &[5, 6]]);
        let out1 = crate::field::matrix::gemm(&a_empty_rows, &b);
        assert_eq!(out1.rows(), 0);
        assert_eq!(out1.cols(), 2);

        let a = gf16_mat(&field, &[&[1, 2, 3], &[4, 5, 6]]);
        let b_empty_cols = FieldMatrix::<Gf2mElement>::new(3, 0, field.element(0));
        let out2 = crate::field::matrix::gemm(&a, &b_empty_cols);
        assert_eq!(out2.rows(), 2);
        assert_eq!(out2.cols(), 0);
    }

    #[test]
    fn test_gemm_panics_for_zero_inner_without_const_zero() {
        let field = gf16();
        let a = FieldMatrix::<Gf2mElement>::new(3, 0, field.element(0));
        let b = FieldMatrix::<Gf2mElement>::new(0, 2, field.element(0));
        let result = std::panic::catch_unwind(|| crate::field::matrix::gemm(&a, &b));
        assert!(result.is_err(), "expected gemm to panic");
        let payload = result.err().unwrap();
        let msg = payload
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| {
                payload
                    .downcast_ref::<&'static str>()
                    .map(|s| s.to_string())
            })
            .unwrap_or_default();
        assert!(
            msg.contains("ambiguous for runtime-context fields"),
            "unexpected panic message: {:?}",
            msg
        );
    }

    #[test]
    fn test_matvec_zero_cols_returns_zero_vector() {
        let a = FieldMatrix::<F>::zeros(3, 0);
        let x = FieldVec::<F>::new();
        let y = a.matvec(&x);
        assert_eq!(y.len(), 3);
        for i in 0..3 {
            assert_eq!(y[i], f(0));
        }
    }

    #[test]
    fn test_matvec_transpose_zero_rows_returns_zero_vector() {
        let a = FieldMatrix::<F>::zeros(0, 3);
        let x = FieldVec::<F>::new();
        let y = a.matvec_transpose(&x);
        assert_eq!(y.len(), 3);
        for i in 0..3 {
            assert_eq!(y[i], f(0));
        }
    }

    #[test]
    fn test_matvec_panics_for_non_const_zero_cols() {
        let field = gf16();
        let a = FieldMatrix::<Gf2mElement>::new(3, 0, field.element(0));
        let x = FieldVec::<Gf2mElement>::new();
        let result = std::panic::catch_unwind(|| a.matvec(&x));
        assert!(result.is_err(), "expected matvec to panic");
        let payload = result.err().unwrap();
        let msg = payload
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| {
                payload
                    .downcast_ref::<&'static str>()
                    .map(|s| s.to_string())
            })
            .unwrap_or_default();
        assert!(
            msg.contains("requires a zero witness"),
            "unexpected panic message: {:?}",
            msg
        );
    }

    #[test]
    fn test_matvec_transpose_panics_for_non_const_zero_rows() {
        let field = gf16();
        let a = FieldMatrix::<Gf2mElement>::new(0, 3, field.element(0));
        let x = FieldVec::<Gf2mElement>::new(); // length 0 == self.rows
        let result = std::panic::catch_unwind(|| a.matvec_transpose(&x));
        assert!(result.is_err(), "expected matvec_transpose to panic");
        let payload = result.err().unwrap();
        let msg = payload
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| {
                payload
                    .downcast_ref::<&'static str>()
                    .map(|s| s.to_string())
            })
            .unwrap_or_default();
        assert!(
            msg.contains("requires a zero witness"),
            "unexpected panic message: {:?}",
            msg
        );
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(32))]

        #[test]
        fn test_addition_is_commutative_over_fp7(
            rows in 1usize..=6,
            cols in 1usize..=6,
            seed_a in any::<u64>(),
            seed_b in any::<u64>(),
        ) {
            let a = random_fp::<7>(rows, cols, seed_a);
            let b = random_fp::<7>(rows, cols, seed_b);
            let ab: FieldMatrix<F> = (&a + &b).into();
            let ba: FieldMatrix<F> = (&b + &a).into();
            prop_assert_eq!(ab, ba);
        }

        #[test]
        fn test_addition_is_associative_over_fp7(
            rows in 1usize..=6,
            cols in 1usize..=6,
            seed_a in any::<u64>(),
            seed_b in any::<u64>(),
            seed_c in any::<u64>(),
        ) {
            let a = random_fp::<7>(rows, cols, seed_a);
            let b = random_fp::<7>(rows, cols, seed_b);
            let c = random_fp::<7>(rows, cols, seed_c);
            let t1: FieldMatrix<F> = (&a + &b).into();
            let lhs: FieldMatrix<F> = (&t1 + &c).into();
            let t2: FieldMatrix<F> = (&b + &c).into();
            let rhs: FieldMatrix<F> = (&a + &t2).into();
            prop_assert_eq!(lhs, rhs);
        }

        #[test]
        fn test_mul_distributes_over_add_on_square_fp7(
            n in 1usize..=5,
            seed_a in any::<u64>(),
            seed_b in any::<u64>(),
            seed_c in any::<u64>(),
        ) {
            let a = random_fp::<7>(n, n, seed_a);
            let b = random_fp::<7>(n, n, seed_b);
            let c = random_fp::<7>(n, n, seed_c);
            let bc: FieldMatrix<F> = (&b + &c).into();
            let lhs: FieldMatrix<F> = (&a * &bc).into();
            let ab: FieldMatrix<F> = (&a * &b).into();
            let ac: FieldMatrix<F> = (&a * &c).into();
            let rhs: FieldMatrix<F> = (&ab + &ac).into();
            prop_assert_eq!(lhs, rhs);
        }

        #[test]
        fn test_transpose_is_involution_over_fp7(
            rows in 1usize..=6,
            cols in 1usize..=6,
            seed in any::<u64>(),
        ) {
            let a = random_fp::<7>(rows, cols, seed);
            prop_assert_eq!(a.transpose().transpose(), a);
        }

        #[test]
        fn test_identity_is_mul_identity_over_fp7(
            n in 1usize..=5,
            seed in any::<u64>(),
        ) {
            let a = random_fp::<7>(n, n, seed);
            let id = FieldMatrix::<F>::identity(n);
            let aid: FieldMatrix<F> = (&a * &id).into();
            let ida: FieldMatrix<F> = (&id * &a).into();
            prop_assert_eq!(aid, a.clone());
            prop_assert_eq!(ida, a);
        }

        #[test]
        fn test_matvec_matches_matrix_times_column_over_fp7(
            rows in 1usize..=5,
            cols in 1usize..=5,
            seed_a in any::<u64>(),
            seed_x in any::<u64>(),
        ) {
            let a = random_fp::<7>(rows, cols, seed_a);
            let x_mat = random_fp::<7>(cols, 1, seed_x);
            let x_vec: FieldVec<F> =
                (0..cols).map(|i| x_mat.get(i, 0)).collect();
            let ax: FieldMatrix<F> = (&a * &x_mat).into();
            let y = a.matvec(&x_vec);
            for i in 0..rows {
                prop_assert_eq!(ax.get(i, 0), y[i]);
            }
        }

        #[test]
        fn test_addition_is_commutative_over_gf16(
            rows in 1usize..=6,
            cols in 1usize..=6,
            seed_a in any::<u64>(),
            seed_b in any::<u64>(),
        ) {
            let field = gf16();
            let a = random_gf16_matrix(&field, rows, cols, seed_a);
            let b = random_gf16_matrix(&field, rows, cols, seed_b);
            let ab = &a + &b;
            let ba = &b + &a;
            for r in 0..rows {
                for c in 0..cols {
                    prop_assert_eq!(
                        <_ as MatrixLike<Gf2mElement>>::get(&ab, r, c),
                        <_ as MatrixLike<Gf2mElement>>::get(&ba, r, c)
                    );
                }
            }
        }

        #[test]
        fn test_addition_is_associative_over_gf16(
            rows in 1usize..=6,
            cols in 1usize..=6,
            seed_a in any::<u64>(),
            seed_b in any::<u64>(),
            seed_c in any::<u64>(),
        ) {
            let field = gf16();
            let a = random_gf16_matrix(&field, rows, cols, seed_a);
            let b = random_gf16_matrix(&field, rows, cols, seed_b);
            let c = random_gf16_matrix(&field, rows, cols, seed_c);
            let ab = &a + &b;
            let bc = &b + &c;
            for r in 0..rows {
                for col in 0..cols {
                    let lhs = <_ as MatrixLike<Gf2mElement>>::get(&ab, r, col)
                        + <_ as MatrixLike<Gf2mElement>>::get(&c, r, col);
                    let rhs = <_ as MatrixLike<Gf2mElement>>::get(&a, r, col)
                        + <_ as MatrixLike<Gf2mElement>>::get(&bc, r, col);
                    prop_assert_eq!(lhs, rhs);
                }
            }
        }

        #[test]
        fn test_mul_distributes_over_add_on_square_gf16(
            n in 1usize..=5,
            seed_a in any::<u64>(),
            seed_b in any::<u64>(),
            seed_c in any::<u64>(),
        ) {
            let field = gf16();
            let a = random_gf16_matrix(&field, n, n, seed_a);
            let b = random_gf16_matrix(&field, n, n, seed_b);
            let c = random_gf16_matrix(&field, n, n, seed_c);
            let bc_proxy = &b + &c;
            let bc = gf16_mat_from_proxy(n, n, &bc_proxy);
            let a_bc = crate::field::matrix::gemm(&a, &bc);
            let ab = crate::field::matrix::gemm(&a, &b);
            let ac = crate::field::matrix::gemm(&a, &c);
            let ab_ac_proxy = &ab + &ac;
            for r in 0..n {
                for col in 0..n {
                    prop_assert_eq!(
                        a_bc.get(r, col),
                        <_ as MatrixLike<Gf2mElement>>::get(&ab_ac_proxy, r, col)
                    );
                }
            }
        }

        #[test]
        fn test_transpose_is_involution_over_gf16(
            rows in 1usize..=5,
            cols in 1usize..=5,
            seed in any::<u64>(),
        ) {
            let field = gf16();
            let a = random_gf16_matrix(&field, rows, cols, seed);
            prop_assert_eq!(a.transpose().transpose(), a);
        }
    }

    // The `From<Expr>` bridge is `ConstField`-only; this materialises a
    // proxy over `Gf2mElement`.
    fn gf16_mat_from_proxy<M: MatrixLike<Gf2mElement>>(
        rows: usize,
        cols: usize,
        m: &M,
    ) -> FieldMatrix<Gf2mElement> {
        let mut data = FieldVec::with_capacity(rows * cols);
        for r in 0..rows {
            for c in 0..cols {
                data.push(m.get(r, c));
            }
        }
        FieldMatrix::from_raw_parts(rows, cols, data)
    }

    use crate::field::FiniteField;

    type Gf2m8 = crate::gf2m::Gf2mWide<1, Poly11b>;

    /// Naive triple-loop gemm reference: every multiply is reduced
    /// immediately, bypassing the `Wide` accumulator.
    pub(crate) fn naive_gemm<F: FiniteField>(
        a: &FieldMatrix<F>,
        b: &FieldMatrix<F>,
    ) -> FieldMatrix<F> {
        assert_eq!(a.cols, b.rows);
        let m = a.rows;
        let n = b.cols;
        if m == 0 || n == 0 {
            return FieldMatrix::from_raw_parts(m, n, FieldVec::new());
        }
        let zero = if !a.as_data_slice().is_empty() {
            a.as_data_slice()[0].zero_like()
        } else if !b.as_data_slice().is_empty() {
            b.as_data_slice()[0].zero_like()
        } else {
            F::zero_hint().expect("naive_gemm: no zero witness")
        };
        let mut out = FieldMatrix::from_raw_parts(m, n, FieldVec::zeros_from(m * n, &zero));
        for i in 0..m {
            for j in 0..n {
                let mut acc = zero.clone();
                for k in 0..a.cols {
                    acc += a.get(i, k) * b.get(k, j);
                }
                out.set(i, j, acc);
            }
        }
        out
    }

    /// In a `simd` build, fails on a host where the GEMM tests would run
    /// without their kernel.
    fn require_gemm_kernel() {
        #[cfg(feature = "simd")]
        gf2_kernels_simd::contract::require_detected(
            "avx2+vpclmulqdq+pclmulqdq+sse4.1",
            crate::simd::maybe_gf2m_gemm(),
        );
    }

    fn random_gf2m_wide1_matrix<F>(rows: usize, cols: usize, seed: u64, mask: u64) -> FieldMatrix<F>
    where
        F: crate::field::ConstField + FromGf2mU64,
    {
        use rand::{Rng, SeedableRng};
        let mut rng = rand::rngs::StdRng::seed_from_u64(seed);
        let mut m = FieldMatrix::<F>::zeros(rows, cols);
        for r in 0..rows {
            for c in 0..cols {
                m.set(r, c, F::from_gf2m_u64(rng.gen::<u64>() & mask));
            }
        }
        m
    }

    trait FromGf2mU64 {
        fn from_gf2m_u64(value: u64) -> Self;
    }

    impl FromGf2mU64 for Gf2m8 {
        fn from_gf2m_u64(value: u64) -> Self {
            Gf2m8::from_u64(value)
        }
    }

    #[test]
    fn test_gemm_matches_naive_fp7_small() {
        for (m, k, n) in [(1, 1, 1), (2, 3, 4), (5, 5, 5), (7, 13, 3)] {
            let a = random_fp::<7>(m, k, 0xA1 ^ (m * k * n) as u64);
            let b = random_fp::<7>(k, n, 0xB2 ^ (m * k * n) as u64);
            let got: FieldMatrix<Fp<7>> = (&a * &b).into();
            assert_eq!(got, naive_gemm(&a, &b), "{}x{}x{}", m, k, n);
        }
    }

    #[test]
    fn test_gemm_matches_naive_fp65521() {
        for (m, k, n) in [(1, 1, 1), (3, 5, 2), (7, 11, 5)] {
            let a = random_fp::<65521>(m, k, 0xCAFEu64 ^ (m * k) as u64);
            let b = random_fp::<65521>(k, n, 0xBEEFu64 ^ (k * n) as u64);
            let got: FieldMatrix<Fp<65521>> = (&a * &b).into();
            assert_eq!(got, naive_gemm(&a, &b), "{}x{}x{}", m, k, n);
        }
    }

    #[test]
    fn test_gemm_matches_naive_fp_mersenne31() {
        const M31: u64 = 2_147_483_647;
        for (m, k, n) in [(1, 1, 1), (4, 6, 3), (5, 17, 5)] {
            let a = random_fp::<M31>(m, k, 0xD00Du64 ^ (m * k) as u64);
            let b = random_fp::<M31>(k, n, 0xE11Eu64 ^ (k * n) as u64);
            let got: FieldMatrix<Fp<M31>> = (&a * &b).into();
            assert_eq!(got, naive_gemm(&a, &b), "{}x{}x{}", m, k, n);
        }
    }

    #[test]
    fn test_gemm_matches_naive_gf2_8_const() {
        for (m, k, n) in [(1, 1, 1), (3, 5, 2), (7, 11, 5)] {
            let a = random_gf2m_wide_1::<Poly11b>(m, k, 0xF00Du64 ^ (m * k) as u64);
            let b = random_gf2m_wide_1::<Poly11b>(k, n, 0x1234u64 ^ (k * n) as u64);
            let got: FieldMatrix<Gf2m8> = (&a * &b).into();
            assert_eq!(got, naive_gemm(&a, &b), "{}x{}x{}", m, k, n);
        }
    }

    #[test]
    fn test_gemm_matches_naive_gf2_16_const() {
        type Gf2m16 = crate::gf2m::Gf2mWide<1, crate::gf2m::DvbT2Degree16>;
        use rand::{Rng, SeedableRng};
        let mk_mat = |rows: usize, cols: usize, seed: u64| {
            let mut rng = rand::rngs::StdRng::seed_from_u64(seed);
            let mut m = FieldMatrix::<Gf2m16>::zeros(rows, cols);
            for r in 0..rows {
                for c in 0..cols {
                    m.set(r, c, Gf2m16::new([rng.gen::<u64>() & 0xFFFF]));
                }
            }
            m
        };
        for (m, k, n) in [(1, 1, 1), (3, 5, 2), (7, 11, 5)] {
            let a = mk_mat(m, k, 0xAAu64 ^ (m * k) as u64);
            let b = mk_mat(k, n, 0xBBu64 ^ (k * n) as u64);
            let got: FieldMatrix<Gf2m16> = (&a * &b).into();
            assert_eq!(got, naive_gemm(&a, &b), "{}x{}x{}", m, k, n);
        }
    }

    #[test]
    fn test_gf2m_batch_gemm_matches_scalar_for_supported_degrees_and_boundaries() {
        require_gemm_kernel();
        struct MatGf2m16Cfg;
        impl crate::gf2m::Gf2mWideConfig<1> for MatGf2m16Cfg {
            const M: usize = 16;
            const MODULUS: [u64; 1] = [0x100B];
            const NAME: &'static str = "MatGf2m16Cfg";
        }
        type Gf2m16 = crate::gf2m::Gf2mWide<1, MatGf2m16Cfg>;
        impl FromGf2mU64 for Gf2m16 {
            fn from_gf2m_u64(value: u64) -> Self {
                Gf2m16::from_u64(value)
            }
        }

        struct MatGf2m32Cfg;
        impl crate::gf2m::Gf2mWideConfig<1> for MatGf2m32Cfg {
            const M: usize = 32;
            const MODULUS: [u64; 1] = [0x0040_0007];
            const NAME: &'static str = "MatGf2m32Cfg";
        }
        type Gf2m32 = crate::gf2m::Gf2mWide<1, MatGf2m32Cfg>;
        impl FromGf2mU64 for Gf2m32 {
            fn from_gf2m_u64(value: u64) -> Self {
                Gf2m32::from_u64(value)
            }
        }

        fn check<F>(label: &str, mask: u64)
        where
            F: crate::field::ConstField + FromGf2mU64,
        {
            for (m, k, n) in [
                (31, 8, 63),
                (32, 8, 64),
                (33, 8, 65),
                (17, 32, 65),
                (65, 32, 17),
            ] {
                let seed = 0x577B_9E7Fu64 ^ ((m as u64) << 32) ^ ((k as u64) << 16) ^ n as u64;
                let a = random_gf2m_wide1_matrix::<F>(m, k, seed, mask);
                let b = random_gf2m_wide1_matrix::<F>(k, n, seed.rotate_left(17), mask);
                let got = gemm(&a, &b);
                assert_eq!(got, naive_gemm(&a, &b), "{label}: {m}x{k}x{n}");
            }
        }

        check::<Gf2m8>("GF(2^8)", 0xFF);
        check::<Gf2m16>("GF(2^16)", 0xFFFF);
        check::<Gf2m32>("GF(2^32)", 0xFFFF_FFFF);
    }

    #[test]
    fn test_runtime_gf2m_batch_gemm_matches_scalar_for_rectangular_shapes() {
        require_gemm_kernel();
        for (field, mask) in [
            (crate::gf2m::Gf2mField::gf256(), 0xFF),
            (crate::gf2m::Gf2mField::gf65536(), 0xFFFF),
        ] {
            for (m, k, n) in [(9, 8, 7), (7, 32, 9), (33, 8, 11)] {
                let a =
                    random_gf2m_matrix_with_mask(&field, m, k, 0xABCDu64 ^ (m * k) as u64, mask);
                let b =
                    random_gf2m_matrix_with_mask(&field, k, n, 0xDCBAu64 ^ (k * n) as u64, mask);
                let got = gemm(&a, &b);
                assert_eq!(got, naive_gemm(&a, &b), "{}x{}x{}", m, k, n);
            }
        }
    }

    #[test]
    fn test_gf2m_batch_gemm_covers_rectangular_shapes() {
        require_gemm_kernel();
        struct RectGf2m16Cfg;
        impl crate::gf2m::Gf2mWideConfig<1> for RectGf2m16Cfg {
            const M: usize = 16;
            const MODULUS: [u64; 1] = [0x100B];
            const NAME: &'static str = "RectGf2m16Cfg";
        }
        type RectGf2m16 = crate::gf2m::Gf2mWide<1, RectGf2m16Cfg>;
        impl FromGf2mU64 for RectGf2m16 {
            fn from_gf2m_u64(value: u64) -> Self {
                RectGf2m16::from_u64(value)
            }
        }

        fn check<F>(label: &str, mask: u64)
        where
            F: crate::field::ConstField + FromGf2mU64,
        {
            for (rows, cols) in [(1024usize, 8usize), (1024, 32)] {
                let mut left = FieldMatrix::<F>::zeros(rows, rows);
                let mut right = FieldMatrix::<F>::zeros(rows, cols);
                let mut expected = FieldMatrix::<F>::zeros(rows, cols);

                for i in 0..rows {
                    let diagonal = F::from_gf2m_u64((((i as u64) * 13 + 1) & mask).max(1));
                    left.set(i, i, diagonal);
                    for j in 0..cols {
                        let value = F::from_gf2m_u64(
                            (((i as u64) * 17) ^ ((j as u64) * 29) ^ 0x577B_9E7F) & mask,
                        );
                        right.set(i, j, value);
                        expected.set(i, j, diagonal * value);
                    }
                }

                let got = gemm(&left, &right);
                assert_eq!(got, expected, "{label}: 1024x1024x{cols}");
            }
        }

        check::<Gf2m8>("GF(2^8)", 0xFF);
        check::<RectGf2m16>("GF(2^16)", 0xFFFF);
    }

    #[test]
    fn test_gemm_matches_naive_gf2m_element_runtime() {
        let field = gf16();
        for (m, k, n) in [(1, 1, 1), (2, 3, 4), (5, 5, 5)] {
            let a = random_gf16_matrix(&field, m, k, 0x42u64 ^ (m * k) as u64);
            let b = random_gf16_matrix(&field, k, n, 0x43u64 ^ (k * n) as u64);
            let got = crate::field::matrix::gemm(&a, &b);
            assert_eq!(got, naive_gemm(&a, &b), "{}x{}x{}", m, k, n);
        }
    }

    #[test]
    fn test_gemm_block_boundary_crossing_fp7() {
        // An inner dimension that makes the structural side four, so the
        // dims straddle tile boundaries.
        let k = crate::tuning::host_caches().l2 / (4 * size_of::<Fp<7>>() * 4);
        let t = gemm_tiles::<Fp<7>>(usize::MAX, k, usize::MAX).0;
        let cases = [
            (t - 1, k, t + 1),
            (t, k, t),
            (t + 1, k, t - 1),
            (2 * t + 1, k, 2 * t - 1),
            (35, 7, 70),
        ];
        for (m, k, n) in cases {
            let a = random_fp::<7>(m, k, 0x77u64 ^ (m * n) as u64);
            let b = random_fp::<7>(k, n, 0x88u64 ^ (k * n) as u64);
            let got: FieldMatrix<Fp<7>> = (&a * &b).into();
            assert_eq!(got, naive_gemm(&a, &b), "{}x{}x{}", m, k, n);
        }
    }

    #[test]
    fn test_gemm_rectangular_extremes_fp7() {
        let m = 2;
        let k = 1001;
        let n = 2;
        let a = random_fp::<7>(m, k, 0x5A);
        let b = random_fp::<7>(k, n, 0xA5);
        let got: FieldMatrix<Fp<7>> = (&a * &b).into();
        assert_eq!(got, naive_gemm(&a, &b));
    }

    #[test]
    fn test_gemm_kmax_boundary_reduction_chunking() {
        // For this prime near 2^63, `kmax` is small enough for the inner
        // dimension to cross it. With all-ones operands, `out[0,0]` equals
        // the inner dimension only if no term is dropped.
        const P: u64 = 9_223_372_036_854_775_783;
        type Fpx = Fp<P>;
        let kmax = <Fpx as FiniteField>::max_unreduced_additions();
        assert!(kmax >= 1, "sanity: kmax must permit at least one product");
        assert!(
            kmax < 100,
            "sanity: this field should have a small kmax for the chunking path"
        );
        // Just above 2·kmax: three chunks, the last of size 1, covering the
        // `remaining.min(kmax)` clamp.
        let k_inner = 2 * kmax + 1;
        let mut a = FieldMatrix::<Fpx>::zeros(1, k_inner);
        let mut b = FieldMatrix::<Fpx>::zeros(k_inner, 1);
        for i in 0..k_inner {
            a.set(0, i, Fpx::new(1));
            b.set(i, 0, Fpx::new(1));
        }
        let out: FieldMatrix<Fpx> = (&a * &b).into();
        let expected = Fpx::new(k_inner as u64 % P);
        assert_eq!(out.get(0, 0), expected);

        // Exactly kmax products: the single-chunk path.
        let k_inner = kmax;
        let mut a = FieldMatrix::<Fpx>::zeros(1, k_inner);
        let mut b = FieldMatrix::<Fpx>::zeros(k_inner, 1);
        for i in 0..k_inner {
            a.set(0, i, Fpx::new(1));
            b.set(i, 0, Fpx::new(1));
        }
        let out: FieldMatrix<Fpx> = (&a * &b).into();
        assert_eq!(out.get(0, 0), Fpx::new(k_inner as u64 % P));
    }

    #[test]
    fn test_gemm_all_four_owned_ref_combos_agree() {
        let a = random_fp::<7>(3, 3, 0xABCD);
        let b = random_fp::<7>(3, 3, 0xDCBA);
        let r1: FieldMatrix<Fp<7>> = (&a * &b).into();
        let r2 = a.clone() * &b;
        let r3 = &a * b.clone();
        let r4 = a.clone() * b.clone();
        assert_eq!(r1, r2);
        assert_eq!(r1, r3);
        assert_eq!(r1, r4);
    }

    #[test]
    fn test_sub_all_four_owned_ref_combos_agree() {
        let a = random_fp::<7>(3, 4, 0x11);
        let b = random_fp::<7>(3, 4, 0x22);
        let r1: FieldMatrix<Fp<7>> = &a - &b;
        let r2 = a.clone() - &b;
        let r3 = &a - b.clone();
        let r4 = a.clone() - b.clone();
        assert_eq!(r1, r2);
        assert_eq!(r1, r3);
        assert_eq!(r1, r4);
    }

    #[test]
    fn test_add_all_four_owned_ref_combos_agree() {
        let a = random_fp::<7>(3, 4, 0x33);
        let b = random_fp::<7>(3, 4, 0x44);
        let r1: FieldMatrix<Fp<7>> = (&a + &b).into();
        let r2 = a.clone() + &b;
        let r3 = &a + b.clone();
        let r4 = a.clone() + b.clone();
        assert_eq!(r1, r2);
        assert_eq!(r1, r3);
        assert_eq!(r1, r4);
    }

    #[test]
    fn test_neg_owned_and_ref_agree() {
        let a = random_fp::<7>(3, 4, 0x55);
        let r_owned: FieldMatrix<Fp<7>> = (-a.clone()).into();
        let r_ref: FieldMatrix<Fp<7>> = (-&a).into();
        assert_eq!(r_owned, r_ref);
        let twice_neg: FieldMatrix<Fp<7>> = {
            let n1: FieldMatrix<Fp<7>> = (-&a).into();
            (-&n1).into()
        };
        assert_eq!(twice_neg, a);
    }

    #[test]
    fn test_indexing_matches_get() {
        let a = random_fp::<7>(3, 4, 0x66);
        for r in 0..3 {
            for c in 0..4 {
                assert_eq!(a[(r, c)], a.get(r, c));
            }
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(16))]

        #[test]
        fn prop_gemm_matches_naive_fp65521(
            m in 1usize..=6,
            k in 1usize..=10,
            n in 1usize..=6,
            seed_a in any::<u64>(),
            seed_b in any::<u64>(),
        ) {
            let a = random_fp::<65521>(m, k, seed_a);
            let b = random_fp::<65521>(k, n, seed_b);
            let got: FieldMatrix<Fp<65521>> = (&a * &b).into();
            prop_assert_eq!(got, naive_gemm(&a, &b));
        }

        #[test]
        fn prop_mul_is_associative_fp7(
            m in 1usize..=4,
            k in 1usize..=4,
            n in 1usize..=4,
            p in 1usize..=4,
            seed_a in any::<u64>(),
            seed_b in any::<u64>(),
            seed_c in any::<u64>(),
        ) {
            let a = random_fp::<7>(m, k, seed_a);
            let b = random_fp::<7>(k, n, seed_b);
            let c = random_fp::<7>(n, p, seed_c);
            let ab: FieldMatrix<Fp<7>> = (&a * &b).into();
            let bc: FieldMatrix<Fp<7>> = (&b * &c).into();
            let lhs: FieldMatrix<Fp<7>> = (&ab * &c).into();
            let rhs: FieldMatrix<Fp<7>> = (&a * &bc).into();
            prop_assert_eq!(lhs, rhs);
        }

        #[test]
        fn prop_mul_right_distributes_fp7(
            m in 1usize..=4,
            k in 1usize..=4,
            n in 1usize..=4,
            seed_a in any::<u64>(),
            seed_b in any::<u64>(),
            seed_c in any::<u64>(),
        ) {
            let a = random_fp::<7>(m, k, seed_a);
            let b = random_fp::<7>(m, k, seed_b);
            let c = random_fp::<7>(k, n, seed_c);
            let apb: FieldMatrix<Fp<7>> = (&a + &b).into();
            let lhs: FieldMatrix<Fp<7>> = (&apb * &c).into();
            let ac: FieldMatrix<Fp<7>> = (&a * &c).into();
            let bc: FieldMatrix<Fp<7>> = (&b * &c).into();
            let rhs: FieldMatrix<Fp<7>> = (&ac + &bc).into();
            prop_assert_eq!(lhs, rhs);
        }

        #[test]
        fn prop_gemm_matches_naive_gf2_8(
            m in 1usize..=5,
            k in 1usize..=8,
            n in 1usize..=5,
            seed_a in any::<u64>(),
            seed_b in any::<u64>(),
        ) {
            let a = random_gf2m_wide_1::<Poly11b>(m, k, seed_a);
            let b = random_gf2m_wide_1::<Poly11b>(k, n, seed_b);
            let got: FieldMatrix<Gf2m8> = (&a * &b).into();
            prop_assert_eq!(got, naive_gemm(&a, &b));
        }
    }

    const MERSENNE_31: u64 = 2_147_483_647;

    /// `a` with its `[i, i]` cells overwritten by `F::one()`.
    fn materialise_unit_diag<F: FiniteField>(a: &FieldMatrix<F>) -> FieldMatrix<F> {
        let mut out = a.clone();
        let one = a.get(0, 0).one_like();
        let n = out.rows().min(out.cols());
        for i in 0..n {
            out.set(i, i, one.clone());
        }
        out
    }

    /// Axpy reference: `out ← α · A · B + β · out` computed via naive gemm.
    fn axpy_reference<F: FiniteField>(
        alpha: F,
        a: &FieldMatrix<F>,
        b: &FieldMatrix<F>,
        beta: F,
        out: &FieldMatrix<F>,
    ) -> FieldMatrix<F> {
        let prod = naive_gemm(a, b);
        let m = a.rows();
        let n = b.cols();
        let mut acc = out.clone();
        for i in 0..m {
            for j in 0..n {
                let v = alpha.clone() * prod.get(i, j) + beta.clone() * out.get(i, j);
                acc.set(i, j, v);
            }
        }
        acc
    }

    struct AxpyDiagCase<F> {
        m: usize,
        k: usize,
        n: usize,
        alpha: F,
        beta: F,
        diag_a: UnitDiag,
        diag_b: UnitDiag,
        seed: u64,
    }

    fn check_axpy_diag_fp<const P: u64>(case: AxpyDiagCase<Fp<P>>) {
        // Under `UnitDiag::Implicit` the diagonal is poisoned, to certify
        // that the kernel does not read those cells.
        let AxpyDiagCase {
            m,
            k,
            n,
            alpha,
            beta,
            diag_a,
            diag_b,
            seed,
        } = case;
        let mut a = random_fp::<P>(m, k, seed);
        let mut b = random_fp::<P>(k, n, seed.wrapping_add(11));
        let out0 = random_fp::<P>(m, n, seed.wrapping_add(23));
        if diag_a == UnitDiag::Implicit {
            for d in 0..m.min(k) {
                a.set(
                    d,
                    d,
                    Fp::<P>::new((seed.wrapping_add(d as u64) % P).wrapping_add(2) % P),
                );
            }
        }
        if diag_b == UnitDiag::Implicit {
            for d in 0..k.min(n) {
                b.set(
                    d,
                    d,
                    Fp::<P>::new((seed.wrapping_add(d as u64 + 7) % P).wrapping_add(2) % P),
                );
            }
        }
        let mut got = out0.clone();
        gemm_axpy_into_view_diag(
            Routes::AUTOMATIC,
            diag_a,
            alpha,
            &a,
            diag_b,
            &b,
            beta,
            got.submat_mut(.., ..),
            None,
        );
        let a_ref = if diag_a == UnitDiag::Implicit {
            materialise_unit_diag(&a)
        } else {
            a.clone()
        };
        let b_ref = if diag_b == UnitDiag::Implicit {
            materialise_unit_diag(&b)
        } else {
            b.clone()
        };
        let want = axpy_reference(alpha, &a_ref, &b_ref, beta, &out0);
        assert_eq!(
            got, want,
            "gemm_axpy_into_view_diag m={} k={} n={}",
            m, k, n
        );
    }

    /// Whether the field's classical SIMD kernel accepts the product
    /// `a · b`, as `gemm_axpy_into_view` probes it.
    fn classical_kernel_accepts<F: FiniteField>(a: &FieldMatrix<F>, b: &FieldMatrix<F>) -> bool {
        let (m, k, n) = (a.rows(), a.cols(), b.cols());
        if !a
            .get(0, 0)
            .gemm_capability_for(Routes::AUTOMATIC, m, k, n)
            .classical
            || gemm_axpy_route(m, k, n) != GemmAxpyRoute::WholeGemm
        {
            return false;
        }
        let b_t = b.transpose();
        let mut out = vec![a.get(0, 0).zero_like(); m * n];
        let ran = F::try_simd_gemm_classical(
            Routes::AUTOMATIC,
            a.as_data_slice(),
            b_t.as_data_slice(),
            m,
            k,
            n,
            &mut out,
            None,
        );
        let mut lent = vec![a.get(0, 0).zero_like(); m * n];
        assert_eq!(
            F::try_simd_gemm_classical(
                Routes::AUTOMATIC,
                a.as_data_slice(),
                b_t.as_data_slice(),
                m,
                k,
                n,
                &mut lent,
                Some(&mut WorkspacePart::default()),
            ),
            ran,
        );
        assert_eq!(lent, out);
        ran
    }

    /// Strided whole-GEMM updates with the elimination coefficients
    /// `α = −1, β = 1` and with general coefficients agree with the naive
    /// reference.
    fn check_whole_gemm_axpy_strided<const P: u64>(m: usize, k: usize, n: usize, seed: u64) {
        let a = random_fp::<P>(m + 2, k + 1, seed);
        let b = random_fp::<P>(k + 1, n + 3, seed.wrapping_add(11));
        let out0 = random_fp::<P>(m + 1, n + 2, seed.wrapping_add(23));
        let a_view = a.submat(1..m + 1, 1..k + 1);
        let b_view = b.submat(..k, 2..n + 2);
        let (a_ref, b_ref) = (a_view.to_owned(), b_view.to_owned());
        let one = Fp::<P>::new(1);
        let expected_route = if P == 65_521 && !classical_kernel_accepts(&a_ref, &b_ref) {
            GemmAxpyRoute::PerCell
        } else {
            GemmAxpyRoute::WholeGemm
        };
        let window = out0.submat(1.., 2..).to_owned();
        super::super::ple::EliminationWorkspace::with_local(|_, updates| {
            for (alpha, beta) in [(-one, one), (Fp::<P>::new(2), Fp::<P>::new(3))] {
                let want = axpy_reference(alpha, &a_ref, &b_ref, beta, &window);
                for work in [None, Some(&mut *updates)] {
                    let mut got = out0.clone();
                    reset_last_gemm_axpy_dispatch_route();
                    gemm_axpy_with_workspace::<_, RecordObservations>(
                        Routes::AUTOMATIC,
                        alpha,
                        &a_view,
                        &b_view,
                        beta,
                        got.submat_mut(1.., 2..),
                        work,
                    );
                    assert_eq!(
                        last_gemm_axpy_dispatch_route(),
                        Some(expected_route),
                        "P={P} m={m} k={k} n={n}"
                    );
                    assert_eq!(
                        got.submat(1.., 2..).to_owned(),
                        want,
                        "P={P} m={m} k={k} n={n} alpha={alpha:?} beta={beta:?}"
                    );
                    assert_eq!(got.row(0), out0.row(0), "row outside the view changed");
                    for i in 1..=m {
                        assert_eq!(&got.row(i)[..2], &out0.row(i)[..2]);
                    }
                }
            }
        });
    }

    fn check_schur_views<const P: u64>(m: usize, k: usize, n: usize) {
        let a = random_fp::<P>(m + 2, k + 5, 113);
        let b = random_fp::<P>(k + 2, n + 4, 223);
        let c = random_fp::<P>(m + 3, n + 6, 331);
        let a = a.submat(1..=m, 3..3 + k);
        let b = b.submat(2.., 1..=n);
        let mut expected = c.clone();
        let one = Fp::<P>::new(1);
        gemm_axpy_into_view(-one, &a, &b, one, expected.submat_mut(2..2 + m, 3..3 + n));
        let mut actual = c.clone();
        let used = Fp::<P>::try_simd_schur_update(
            Routes::AUTOMATIC,
            &a,
            &b,
            &mut actual.submat_mut(2..2 + m, 3..3 + n),
            None,
        );
        #[cfg(feature = "simd")]
        {
            let available = crate::simd::maybe_fp_small_f32().is_some();
            assert_eq!(
                used,
                available
                    && crate::gfp::simd_ops::schur_depth::<P>(Routes::AUTOMATIC, m, k, n).is_some()
            );
        }
        #[cfg(not(feature = "simd"))]
        assert!(!used);
        assert_eq!(&actual, if used { &expected } else { &c });

        let mut actual = c;
        gemm_sub_into_view::<_, RecordObservations>(
            Routes::AUTOMATIC,
            &a,
            &b,
            actual.submat_mut(2..2 + m, 3..3 + n),
        );
        assert_eq!(actual, expected, "P={P} m={m} k={k} n={n}");
    }

    #[test]
    fn test_schur_update_strided_matches_existing_product() {
        fn sweep<const P: u64>(lane: usize) {
            for (m, k, n) in [(0, 7, 8), (9, 0, 3), (6, 8, 0), (1, 1, 1), (5, 269, 513)] {
                check_schur_views::<P>(m, k, n);
            }
            for width in [lane, 2 * lane] {
                for d in [0, 1, 63, 64, 65] {
                    check_schur_views::<P>(7, 65, width + d);
                }
            }
        }
        sweep::<7>(gf2_kernels_simd::fp_small_panel::KC);
        sweep::<31>(gf2_kernels_simd::fp_small_panel::KC);
        sweep::<241>(gf2_kernels_simd::fp_small_panel::KC);
        sweep::<251>(gf2_kernels_simd::fp_small_panel::KC);
        let (mr, nr) = (
            gf2_kernels_simd::fp_small_f32::M_R,
            gf2_kernels_simd::fp_small_f32::N_R,
        );
        for (m, n) in [
            (2 * mr - 1, nr),
            (2 * mr, nr - 1),
            (2 * mr, nr),
            (2 * mr + 1, nr + 1),
            (9, 128),
            (9, 256),
            (65, 1),
        ] {
            check_schur_views::<251>(m, 65, n);
        }
        sweep::<65521>(gf2_kernels_simd::fp_medium_ple::KC_U16);
    }

    #[test]
    fn test_gemm_axpy_into_view_whole_gemm_write_back_subtract_and_general_coefficients() {
        for &(m, k, n) in &[(1usize, 64, 65), (63, 64, 65), (65, 63, 64), (64, 65, 63)] {
            check_whole_gemm_axpy_strided::<7>(m, k, n, 0x5B00 + (m * k + n) as u64);
            check_whole_gemm_axpy_strided::<65521>(m, k, n, 0x5B01 + (m * k + n) as u64);
        }
        for &(m, k, n) in &[(1usize, 65, 513), (65, 64, 512), (63, 1, 575)] {
            check_whole_gemm_axpy_strided::<251>(m, k, n, 0x5B02 + (m * k + n) as u64);
        }
    }

    #[test]
    fn test_gemm_axpy_into_view_diag_stored_matches_axpy_fp7() {
        for &(m, k, n) in &[(2usize, 2, 2), (3, 4, 5), (5, 5, 5), (7, 3, 11)] {
            check_axpy_diag_fp::<7>(AxpyDiagCase {
                m,
                k,
                n,
                alpha: f(2),
                beta: f(3),
                diag_a: UnitDiag::Stored,
                diag_b: UnitDiag::Stored,
                seed: 0xA0 + (m * k * n) as u64,
            });
        }
    }

    #[test]
    fn test_gemm_axpy_into_view_diag_implicit_b_fp7() {
        for &(m, k, n) in &[(2usize, 2, 2), (3, 5, 4), (4, 7, 7), (1, 5, 5)] {
            check_axpy_diag_fp::<7>(AxpyDiagCase {
                m,
                k,
                n,
                alpha: f(1),
                beta: f(0),
                diag_a: UnitDiag::Stored,
                diag_b: UnitDiag::Implicit,
                seed: 0xB0 + (m * k * n) as u64,
            });
        }
    }

    #[test]
    fn test_gemm_axpy_into_view_diag_implicit_a_fp7() {
        for &(m, k, n) in &[(3usize, 3, 4), (5, 5, 3), (7, 7, 7), (2, 5, 5)] {
            check_axpy_diag_fp::<7>(AxpyDiagCase {
                m,
                k,
                n,
                alpha: f(1),
                beta: f(2),
                diag_a: UnitDiag::Implicit,
                diag_b: UnitDiag::Stored,
                seed: 0xC0 + (m * k * n) as u64,
            });
        }
    }

    #[test]
    fn test_gemm_axpy_into_view_diag_both_implicit_fp7() {
        for &(m, k, n) in &[(3usize, 3, 3), (5, 5, 5), (7, 7, 7), (4, 4, 4)] {
            check_axpy_diag_fp::<7>(AxpyDiagCase {
                m,
                k,
                n,
                alpha: f(1),
                beta: f(1),
                diag_a: UnitDiag::Implicit,
                diag_b: UnitDiag::Implicit,
                seed: 0xD0 + (m * k * n) as u64,
            });
        }
    }

    #[test]
    fn test_gemm_axpy_into_view_diag_implicit_b_mersenne31() {
        for &(m, k, n) in &[(2usize, 5, 7), (8, 8, 8), (3, 11, 4), (5, 5, 5)] {
            check_axpy_diag_fp::<MERSENNE_31>(AxpyDiagCase {
                m,
                k,
                n,
                alpha: Fp::<MERSENNE_31>::new(7),
                beta: Fp::<MERSENNE_31>::new(0),
                diag_a: UnitDiag::Stored,
                diag_b: UnitDiag::Implicit,
                seed: 0xE0 + (m * k * n) as u64,
            });
        }
    }

    #[test]
    fn test_gemm_axpy_into_view_diag_implicit_b_gf2m8() {
        let cases: &[(usize, usize, usize)] =
            &[(2, 2, 2), (3, 5, 4), (4, 7, 7), (5, 5, 5), (8, 8, 3)];
        for &(m, k, n) in cases {
            let mut rng = {
                use rand::SeedableRng;
                rand::rngs::StdRng::seed_from_u64(0xF0 + (m * k * n) as u64)
            };
            let a = random_gf2m_wide_1::<Poly11b>(m, k, 0xF0 + (m * k * n) as u64);
            let mut b = random_gf2m_wide_1::<Poly11b>(k, n, 0xF1 + (m * k * n) as u64);
            for d in 0..k.min(n) {
                use rand::Rng;
                b.set(d, d, Gf2m8::new([(rng.gen::<u64>() & 0xFF).max(2)]));
            }
            let out0 = random_gf2m_wide_1::<Poly11b>(m, n, 0xF2 + (m * k * n) as u64);
            let alpha = Gf2m8::new([3]);
            let beta = Gf2m8::new([5]);
            let mut got = out0.clone();
            gemm_axpy_into_view_diag(
                Routes::AUTOMATIC,
                UnitDiag::Stored,
                alpha,
                &a,
                UnitDiag::Implicit,
                &b,
                beta,
                got.submat_mut(.., ..),
                None,
            );
            let b_ref = materialise_unit_diag(&b);
            let want = axpy_reference(alpha, &a, &b_ref, beta, &out0);
            assert_eq!(
                got, want,
                "gemm_axpy_into_view_diag gf2m8 m={} k={} n={}",
                m, k, n
            );
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(32))]

        #[test]
        fn prop_gemm_axpy_into_view_diag_stored_fp7(
            m in 1usize..=5,
            k in 1usize..=6,
            n in 1usize..=5,
            seed in any::<u64>(),
        ) {
            check_axpy_diag_fp::<7>(AxpyDiagCase {
                m, k, n,
                alpha: f(1), beta: f(0),
                diag_a: UnitDiag::Stored, diag_b: UnitDiag::Stored,
                seed,
            });
        }

        #[test]
        fn prop_gemm_axpy_into_view_diag_implicit_b_fp7(
            m in 1usize..=5,
            k in 1usize..=6,
            n in 1usize..=5,
            alpha_v in 0u64..7,
            beta_v in 0u64..7,
            seed in any::<u64>(),
        ) {
            check_axpy_diag_fp::<7>(AxpyDiagCase {
                m, k, n,
                alpha: f(alpha_v), beta: f(beta_v),
                diag_a: UnitDiag::Stored, diag_b: UnitDiag::Implicit,
                seed,
            });
        }

        #[test]
        fn prop_gemm_axpy_into_view_diag_implicit_a_mersenne31(
            m in 1usize..=5,
            k in 1usize..=6,
            n in 1usize..=5,
            seed in any::<u64>(),
        ) {
            check_axpy_diag_fp::<MERSENNE_31>(AxpyDiagCase {
                m, k, n,
                alpha: Fp::<MERSENNE_31>::new(1),
                beta: Fp::<MERSENNE_31>::new(0),
                diag_a: UnitDiag::Implicit, diag_b: UnitDiag::Stored,
                seed,
            });
        }
    }

    #[test]
    fn test_gemm_axpy_into_view_diag_zero_inner_dim_only_betas_out() {
        let m = 3;
        let n = 4;
        let a = random_fp::<7>(m, 0, 1);
        let b = random_fp::<7>(0, n, 2);
        let out0 = random_fp::<7>(m, n, 3);
        let mut got = out0.clone();
        let beta = f(2);
        gemm_axpy_into_view_diag(
            Routes::AUTOMATIC,
            UnitDiag::Implicit,
            f(5),
            &a,
            UnitDiag::Implicit,
            &b,
            beta,
            got.submat_mut(.., ..),
            None,
        );
        let mut want = out0.clone();
        for r in 0..m {
            for c in 0..n {
                want.set(r, c, beta * out0.get(r, c));
            }
        }
        assert_eq!(got, want);
    }

    #[test]
    fn test_gemm_axpy_into_view_diag_empty_outer_dim() {
        let a = random_fp::<7>(0, 3, 1);
        let b = random_fp::<7>(3, 4, 2);
        let mut out = random_fp::<7>(0, 4, 3);
        gemm_axpy_into_view_diag(
            Routes::AUTOMATIC,
            UnitDiag::Stored,
            f(1),
            &a,
            UnitDiag::Stored,
            &b,
            f(1),
            out.submat_mut(.., ..),
            None,
        );
        assert_eq!(out.shape(), (0, 4));
    }

    /// `a · b` in `u64` arithmetic with one reduction per cell, for `P` small
    /// enough that no sum overflows.
    fn scalar_gemm_reference<const P: u64>(
        a: &FieldMatrix<Fp<P>>,
        b: &FieldMatrix<Fp<P>>,
    ) -> FieldMatrix<Fp<P>> {
        assert_eq!(a.cols, b.rows);
        let [x, y] = [a, b].map(|m| {
            m.as_data_slice()
                .iter()
                .map(|v| v.value())
                .collect::<Vec<u64>>()
        });
        let mut out = FieldMatrix::<Fp<P>>::zeros(a.rows, b.cols);
        for i in 0..a.rows {
            for j in 0..b.cols {
                let sum = (0..a.cols).map(|t| x[i * a.cols + t] * y[t * b.cols + j]);
                out.set(i, j, Fp::new(sum.sum()));
            }
        }
        out
    }

    fn check_small_prime_f32<const P: u64>() {
        const WORD_BOUNDARY_LENS: &[usize] = &[0, 1, 63, 64, 65, 127, 128, 129, 255, 256, 257];
        const F_PATH_EXTRA_LENS: &[usize] = &[32, 134, 268, 512, 1024];

        let lens: Vec<usize> = WORD_BOUNDARY_LENS
            .iter()
            .chain(F_PATH_EXTRA_LENS.iter())
            .copied()
            .collect();

        for &n in &lens {
            // Above n = 257, m and k shrink to n / 4 so the scalar reference
            // stays inside the per-test budget.
            let k = if n > 257 { n / 4 } else { n };
            let m = if n > 257 { n / 4 } else { n };

            let a = random_fp::<P>(m, k, 0xA5A5_A5A5 ^ n as u64);
            let b = random_fp::<P>(k, n, 0x5A5A_5A5A ^ n as u64);

            let got = gemm(&a, &b);
            let want = scalar_gemm_reference::<P>(&a, &b);

            assert_eq!(
                got.shape(),
                want.shape(),
                "F-path: shape mismatch P={P} n={n}",
            );
            for i in 0..m {
                for j in 0..n {
                    assert_eq!(
                        got.get(i, j),
                        want.get(i, j),
                        "F-path: cell mismatch P={P} n={n} i={i} j={j}",
                    );
                }
            }
        }
    }

    #[test]
    fn check_small_prime_f32_p7() {
        check_small_prime_f32::<7>();
    }

    #[test]
    fn check_small_prime_f32_p31() {
        check_small_prime_f32::<31>();
    }

    #[test]
    fn check_small_prime_f32_p251() {
        check_small_prime_f32::<251>();
    }

    /// Scalar oracle for `gemm_axpy_into_view`:
    /// `out[i, j] := α · Σ a[i, t] · b[t, j] + β · out[i, j]` through
    /// `FiniteField` operators only.
    fn scalar_axpy_reference<const P: u64>(
        alpha: Fp<P>,
        a: &FieldMatrix<Fp<P>>,
        b: &FieldMatrix<Fp<P>>,
        beta: Fp<P>,
        out: &mut FieldMatrix<Fp<P>>,
    ) {
        assert_eq!(a.cols, b.rows);
        assert_eq!(out.rows, a.rows);
        assert_eq!(out.cols, b.cols);
        let m = a.rows;
        let n = b.cols;
        let k = a.cols;
        for i in 0..m {
            for j in 0..n {
                let mut acc = Fp::<P>::new(0);
                for t in 0..k {
                    acc += a.get(i, t) * b.get(t, j);
                }
                let c_old = out.get(i, j);
                out.set(i, j, alpha * acc + beta * c_old);
            }
        }
    }

    #[test]
    fn test_gemm_axpy_into_view_fp251_small_prime_path() {
        const P: u64 = 251;
        for &n in &[16usize, 64, 256] {
            let m = n;
            let k = n;
            let a = random_fp::<P>(m, k, 0x4019_5C09 ^ n as u64);
            let b = random_fp::<P>(k, n, 0x5C09_4019 ^ n as u64);
            let c = random_fp::<P>(m, n, 0xCCCC_DDDD ^ n as u64);

            let alpha = Fp::<P>::new(3);
            let beta = Fp::<P>::new(5);

            let mut got = c.clone();
            gemm_axpy_into_view(
                alpha,
                &a.submat(.., ..),
                &b.submat(.., ..),
                beta,
                got.submat_mut(.., ..),
            );

            let mut want = c.clone();
            scalar_axpy_reference::<P>(alpha, &a, &b, beta, &mut want);

            for i in 0..m {
                for j in 0..n {
                    assert_eq!(
                        got.get(i, j),
                        want.get(i, j),
                        "Fp<251> gemm_axpy_into_view cell mismatch at n={n} \
                         i={i} j={j} alpha=3 beta=5"
                    );
                }
            }
        }
    }

    #[test]
    fn test_gemm_axpy_into_view_small_prime_boundary_lengths() {
        fn check<const P: u64>() {
            const LENS: &[usize] = &[0, 1, 15, 16, 17, 63, 64, 65];
            for &n in LENS {
                if n == 0 {
                    let a = random_fp::<P>(2, 3, 0xA000 ^ n as u64);
                    let b = random_fp::<P>(3, 0, 0xB000 ^ n as u64);
                    let mut got = FieldMatrix::<Fp<P>>::zeros(2, 0);
                    gemm_axpy_into_view(
                        Fp::<P>::new(1),
                        &a.submat(.., ..),
                        &b.submat(.., ..),
                        Fp::<P>::new(1),
                        got.submat_mut(.., ..),
                    );
                    assert_eq!(got.shape(), (2, 0), "P={P} n=0 empty out shape");
                    continue;
                }
                // (α, β) pairs: trsm submul = (−1, 1), addmul = (1, 1),
                // identity-update = (0, 1), copy-overwrite = (1, 0).
                let pairs: &[(u64, u64)] = &[(P - 1, 1), (1, 1), (0, 1), (1, 0), (3, 5)];
                let m = n;
                let k = n;
                let a = random_fp::<P>(m, k, 0xA1A1 ^ (n as u64 * 1031));
                let b = random_fp::<P>(k, n, 0xB2B2 ^ (n as u64 * 2069));
                let c = random_fp::<P>(m, n, 0xC3C3 ^ (n as u64 * 4093));
                for &(av, bv) in pairs {
                    let alpha = Fp::<P>::new(av);
                    let beta = Fp::<P>::new(bv);
                    let mut got = c.clone();
                    gemm_axpy_into_view(
                        alpha,
                        &a.submat(.., ..),
                        &b.submat(.., ..),
                        beta,
                        got.submat_mut(.., ..),
                    );
                    let mut want = c.clone();
                    scalar_axpy_reference::<P>(alpha, &a, &b, beta, &mut want);
                    for i in 0..m {
                        for j in 0..n {
                            assert_eq!(
                                got.get(i, j),
                                want.get(i, j),
                                "Fp<{P}> gemm_axpy_into_view mismatch at n={n} \
                                 alpha={av} beta={bv} i={i} j={j}"
                            );
                        }
                    }
                }
            }
        }
        check::<7>();
        check::<31>();
        check::<127>();
        check::<241>();
        check::<251>();
    }

    #[test]
    fn test_gemm_axpy_into_view_fp65521_medium_prime_boundary_lengths() {
        const P: u64 = 65521;
        const LENS: &[usize] = &[0, 1, 15, 16, 17, 63, 64, 65];
        for &n in LENS {
            if n == 0 {
                let a = random_fp::<P>(2, 3, 0xA0A0 ^ n as u64);
                let b = random_fp::<P>(3, 0, 0xB0B0 ^ n as u64);
                let mut got = FieldMatrix::<Fp<P>>::zeros(2, 0);
                gemm_axpy_into_view(
                    Fp::<P>::new(1),
                    &a.submat(.., ..),
                    &b.submat(.., ..),
                    Fp::<P>::new(1),
                    got.submat_mut(.., ..),
                );
                assert_eq!(got.shape(), (2, 0), "Fp<65521> n=0 empty out shape");
                continue;
            }
            let pairs: &[(u64, u64)] = &[(P - 1, 1), (1, 1), (0, 1), (1, 0), (7, 11)];
            let m = n;
            let k = n;
            let a = random_fp::<P>(m, k, 0xA9A9 ^ (n as u64 * 1031));
            let b = random_fp::<P>(k, n, 0xB8B8 ^ (n as u64 * 2069));
            let c = random_fp::<P>(m, n, 0xC7C7 ^ (n as u64 * 4093));
            for &(av, bv) in pairs {
                let alpha = Fp::<P>::new(av);
                let beta = Fp::<P>::new(bv);
                let mut got = c.clone();
                gemm_axpy_into_view(
                    alpha,
                    &a.submat(.., ..),
                    &b.submat(.., ..),
                    beta,
                    got.submat_mut(.., ..),
                );
                let mut want = c.clone();
                scalar_axpy_reference::<P>(alpha, &a, &b, beta, &mut want);
                for i in 0..m {
                    for j in 0..n {
                        assert_eq!(
                            got.get(i, j),
                            want.get(i, j),
                            "Fp<65521> gemm_axpy_into_view mismatch at n={n} \
                             alpha={av} beta={bv} i={i} j={j}"
                        );
                    }
                }
            }
        }
    }

    /// `A` is a strided sub-view whose parent holds non-zero values outside
    /// it; those must stay out of the product.
    #[test]
    fn test_gemm_axpy_into_view_fp251_strided_a() {
        const P: u64 = 251;
        let parent_a = random_fp::<P>(128, 128, 0xAB12_CD34);
        let a_view = parent_a.submat(32..96, 16..48);
        let m = a_view.rows();
        let k = a_view.cols();
        let n = 32;
        let b = random_fp::<P>(k, n, 0xDE56_F789);
        let c = random_fp::<P>(m, n, 0x9999_8888);
        let alpha = Fp::<P>::new(P - 1);
        let beta = Fp::<P>::new(1);
        let mut got = c.clone();
        gemm_axpy_into_view(
            alpha,
            &a_view,
            &b.submat(.., ..),
            beta,
            got.submat_mut(.., ..),
        );
        let mut a_contig = FieldMatrix::<Fp<P>>::zeros(m, k);
        for i in 0..m {
            for j in 0..k {
                a_contig.set(i, j, parent_a.get(32 + i, 16 + j));
            }
        }
        let mut want = c.clone();
        scalar_axpy_reference::<P>(alpha, &a_contig, &b, beta, &mut want);
        for i in 0..m {
            for j in 0..n {
                assert_eq!(
                    got.get(i, j),
                    want.get(i, j),
                    "strided A: cell mismatch at i={i} j={j} m={m} k={k} n={n}"
                );
            }
        }
    }

    proptest! {
        #[test]
        fn prop_gemm_axpy_into_view_fp251_matches_oracle(
            seed in 0u64..256,
            n_idx in 0usize..8,
            alpha_v in 0u64..251,
            beta_v in 0u64..251,
        ) {
            const P: u64 = 251;
            const LENS: &[usize] = &[0, 1, 15, 16, 17, 63, 64, 65];
            let n = LENS[n_idx];
            let m = n;
            let k = n;
            let a = random_fp::<P>(m, k, 0xA000 ^ seed);
            let b = random_fp::<P>(k, n, 0xB000 ^ seed);
            let c = random_fp::<P>(m, n, 0xC000 ^ seed);
            let alpha = Fp::<P>::new(alpha_v);
            let beta = Fp::<P>::new(beta_v);
            let mut got = c.clone();
            gemm_axpy_into_view(
                alpha,
                &a.submat(.., ..),
                &b.submat(.., ..),
                beta,
                got.submat_mut(.., ..),
            );
            let mut want = c.clone();
            scalar_axpy_reference::<P>(alpha, &a, &b, beta, &mut want);
            for i in 0..m {
                for j in 0..n {
                    prop_assert_eq!(got.get(i, j), want.get(i, j));
                }
            }
        }
    }

    proptest! {
        #[test]
        fn prop_gemm_axpy_into_view_fp7_matches_oracle(
            seed in 0u64..256,
            n_idx in 0usize..8,
            alpha_v in 0u64..7,
            beta_v in 0u64..7,
        ) {
            const P: u64 = 7;
            const LENS: &[usize] = &[0, 1, 15, 16, 17, 63, 64, 65];
            let n = LENS[n_idx];
            let m = n;
            let k = n;
            let a = random_fp::<P>(m, k, 0xA100 ^ seed);
            let b = random_fp::<P>(k, n, 0xB100 ^ seed);
            let c = random_fp::<P>(m, n, 0xC100 ^ seed);
            let alpha = Fp::<P>::new(alpha_v);
            let beta = Fp::<P>::new(beta_v);
            let mut got = c.clone();
            gemm_axpy_into_view(
                alpha,
                &a.submat(.., ..),
                &b.submat(.., ..),
                beta,
                got.submat_mut(.., ..),
            );
            let mut want = c.clone();
            scalar_axpy_reference::<P>(alpha, &a, &b, beta, &mut want);
            for i in 0..m {
                for j in 0..n {
                    prop_assert_eq!(got.get(i, j), want.get(i, j));
                }
            }
        }
    }

    proptest! {
        #[test]
        fn prop_gemm_axpy_into_view_fp31_matches_oracle(
            seed in 0u64..256,
            n_idx in 0usize..8,
            alpha_v in 0u64..31,
            beta_v in 0u64..31,
        ) {
            const P: u64 = 31;
            const LENS: &[usize] = &[0, 1, 15, 16, 17, 63, 64, 65];
            let n = LENS[n_idx];
            let m = n;
            let k = n;
            let a = random_fp::<P>(m, k, 0xA200 ^ seed);
            let b = random_fp::<P>(k, n, 0xB200 ^ seed);
            let c = random_fp::<P>(m, n, 0xC200 ^ seed);
            let alpha = Fp::<P>::new(alpha_v);
            let beta = Fp::<P>::new(beta_v);
            let mut got = c.clone();
            gemm_axpy_into_view(
                alpha,
                &a.submat(.., ..),
                &b.submat(.., ..),
                beta,
                got.submat_mut(.., ..),
            );
            let mut want = c.clone();
            scalar_axpy_reference::<P>(alpha, &a, &b, beta, &mut want);
            for i in 0..m {
                for j in 0..n {
                    prop_assert_eq!(got.get(i, j), want.get(i, j));
                }
            }
        }
    }

    proptest! {
        #[test]
        fn prop_gemm_axpy_into_view_fp127_matches_oracle(
            seed in 0u64..256,
            n_idx in 0usize..8,
            alpha_v in 0u64..127,
            beta_v in 0u64..127,
        ) {
            const P: u64 = 127;
            const LENS: &[usize] = &[0, 1, 15, 16, 17, 63, 64, 65];
            let n = LENS[n_idx];
            let m = n;
            let k = n;
            let a = random_fp::<P>(m, k, 0xA300 ^ seed);
            let b = random_fp::<P>(k, n, 0xB300 ^ seed);
            let c = random_fp::<P>(m, n, 0xC300 ^ seed);
            let alpha = Fp::<P>::new(alpha_v);
            let beta = Fp::<P>::new(beta_v);
            let mut got = c.clone();
            gemm_axpy_into_view(
                alpha,
                &a.submat(.., ..),
                &b.submat(.., ..),
                beta,
                got.submat_mut(.., ..),
            );
            let mut want = c.clone();
            scalar_axpy_reference::<P>(alpha, &a, &b, beta, &mut want);
            for i in 0..m {
                for j in 0..n {
                    prop_assert_eq!(got.get(i, j), want.get(i, j));
                }
            }
        }
    }

    proptest! {
        #[test]
        fn prop_gemm_axpy_into_view_fp241_matches_oracle(
            seed in 0u64..256,
            n_idx in 0usize..8,
            alpha_v in 0u64..241,
            beta_v in 0u64..241,
        ) {
            const P: u64 = 241;
            const LENS: &[usize] = &[0, 1, 15, 16, 17, 63, 64, 65];
            let n = LENS[n_idx];
            let m = n;
            let k = n;
            let a = random_fp::<P>(m, k, 0xA400 ^ seed);
            let b = random_fp::<P>(k, n, 0xB400 ^ seed);
            let c = random_fp::<P>(m, n, 0xC400 ^ seed);
            let alpha = Fp::<P>::new(alpha_v);
            let beta = Fp::<P>::new(beta_v);
            let mut got = c.clone();
            gemm_axpy_into_view(
                alpha,
                &a.submat(.., ..),
                &b.submat(.., ..),
                beta,
                got.submat_mut(.., ..),
            );
            let mut want = c.clone();
            scalar_axpy_reference::<P>(alpha, &a, &b, beta, &mut want);
            for i in 0..m {
                for j in 0..n {
                    prop_assert_eq!(got.get(i, j), want.get(i, j));
                }
            }
        }
    }

    proptest! {
        #[test]
        fn prop_gemm_axpy_into_view_fp65521_matches_oracle(
            seed in 0u64..256,
            n_idx in 0usize..8,
            alpha_v in 0u64..65521,
            beta_v in 0u64..65521,
        ) {
            const P: u64 = 65521;
            const LENS: &[usize] = &[0, 1, 15, 16, 17, 63, 64, 65];
            let n = LENS[n_idx];
            let m = n;
            let k = n;
            let a = random_fp::<P>(m, k, 0xA500 ^ seed);
            let b = random_fp::<P>(k, n, 0xB500 ^ seed);
            let c = random_fp::<P>(m, n, 0xC500 ^ seed);
            let alpha = Fp::<P>::new(alpha_v);
            let beta = Fp::<P>::new(beta_v);
            let mut got = c.clone();
            gemm_axpy_into_view(
                alpha,
                &a.submat(.., ..),
                &b.submat(.., ..),
                beta,
                got.submat_mut(.., ..),
            );
            let mut want = c.clone();
            scalar_axpy_reference::<P>(alpha, &a, &b, beta, &mut want);
            for i in 0..m {
                for j in 0..n {
                    prop_assert_eq!(got.get(i, j), want.get(i, j));
                }
            }
        }
    }

    #[test]
    fn test_gemm_axpy_into_view_mersenne31_simd_path() {
        #[cfg(feature = "simd")]
        gf2_kernels_simd::contract::require_detected("avx2", crate::simd::maybe_mersenne());
        const P: u64 = (1u64 << 31) - 1;
        // 16³ equals the conservative default of
        // `gemm.axpy_fast_path_min_volume`, which the inclusive dispatch
        // admits; no profile is installed in this binary.
        for &n in &[16usize, 64, 256] {
            let m = n;
            let k = n;
            let a = random_fp::<P>(m, k, 0x6A7D_4C8E ^ n as u64);
            let b = random_fp::<P>(k, n, 0x4C8E_6A7D ^ n as u64);
            let c = random_fp::<P>(m, n, 0x8E7D_4A6C ^ n as u64);

            let alpha = Fp::<P>::new(3);
            let beta = Fp::<P>::new(5);

            let mut got = c.clone();
            gemm_axpy_into_view(
                alpha,
                &a.submat(.., ..),
                &b.submat(.., ..),
                beta,
                got.submat_mut(.., ..),
            );

            let mut want = c.clone();
            scalar_axpy_reference::<P>(alpha, &a, &b, beta, &mut want);

            for i in 0..m {
                for j in 0..n {
                    assert_eq!(
                        got.get(i, j),
                        want.get(i, j),
                        "Fp<M31> gemm_axpy_into_view cell mismatch at n={n} \
                         i={i} j={j} alpha=3 beta=5"
                    );
                }
            }
        }
    }

    #[test]
    fn test_gemm_axpy_into_view_mersenne31_boundary_lengths() {
        const P: u64 = (1u64 << 31) - 1;
        // 8 is the AVX2 M31 lane width; boundary lengths around it.
        const LENS: &[usize] = &[0, 1, 7, 8, 9, 63, 64, 65];
        let pairs: &[(u64, u64)] = &[(P - 1, 1), (1, 1), (0, 1), (1, 0), (3, 5)];
        for &n in LENS {
            if n == 0 {
                let a = random_fp::<P>(2, 3, 0xBB00 ^ n as u64);
                let b = random_fp::<P>(3, 0, 0xCC00 ^ n as u64);
                let mut got = FieldMatrix::<Fp<P>>::zeros(2, 0);
                gemm_axpy_into_view(
                    Fp::<P>::new(1),
                    &a.submat(.., ..),
                    &b.submat(.., ..),
                    Fp::<P>::new(1),
                    got.submat_mut(.., ..),
                );
                assert_eq!(got.shape(), (2, 0), "M31 n=0 empty out shape");
                continue;
            }
            let m = n;
            let k = n;
            for &(av, bv) in pairs {
                let alpha = Fp::<P>::new(av);
                let beta = Fp::<P>::new(bv);
                let a = random_fp::<P>(m, k, 0xAA00 ^ n as u64 ^ av);
                let b = random_fp::<P>(k, n, 0xBB00 ^ n as u64 ^ av);
                let c = random_fp::<P>(m, n, 0xCC00 ^ n as u64 ^ av);
                let mut got = c.clone();
                gemm_axpy_into_view(
                    alpha,
                    &a.submat(.., ..),
                    &b.submat(.., ..),
                    beta,
                    got.submat_mut(.., ..),
                );
                let mut want = c.clone();
                scalar_axpy_reference::<P>(alpha, &a, &b, beta, &mut want);
                for i in 0..m {
                    for j in 0..n {
                        assert_eq!(
                            got.get(i, j),
                            want.get(i, j),
                            "M31 boundary: n={n} alpha={av} beta={bv} i={i} j={j}"
                        );
                    }
                }
            }
        }
    }

    proptest! {
        #[test]
        fn prop_gemm_axpy_into_view_mersenne31_matches_oracle(
            seed in 0u64..256,
            n_idx in 0usize..8,
            alpha_v in 0u64..((1u64 << 31) - 1),
            beta_v in 0u64..((1u64 << 31) - 1),
        ) {
            const P: u64 = (1u64 << 31) - 1;
            const LENS: &[usize] = &[0, 1, 7, 8, 9, 63, 64, 65];
            let n = LENS[n_idx];
            let m = n;
            let k = n;
            if n == 0 {
                return Ok(());
            }
            let a = random_fp::<P>(m, k, 0xA500 ^ seed);
            let b = random_fp::<P>(k, n, 0xB500 ^ seed);
            let c = random_fp::<P>(m, n, 0xC500 ^ seed);
            let alpha = Fp::<P>::new(alpha_v);
            let beta = Fp::<P>::new(beta_v);
            let mut got = c.clone();
            gemm_axpy_into_view(
                alpha,
                &a.submat(.., ..),
                &b.submat(.., ..),
                beta,
                got.submat_mut(.., ..),
            );
            let mut want = c.clone();
            scalar_axpy_reference::<P>(alpha, &a, &b, beta, &mut want);
            for i in 0..m {
                for j in 0..n {
                    prop_assert_eq!(got.get(i, j), want.get(i, j));
                }
            }
        }
    }

    #[test]
    fn test_transposed_rows_and_cols_methods() {
        let m = FieldMatrix::<F>::zeros(3, 7);
        let t = m.t();
        assert_eq!(t.rows(), 7);
        assert_eq!(t.cols(), 3);
    }

    #[test]
    fn test_row_range_and_col_range() {
        let m = FieldMatrix::<F>::identity(5);
        let rv = m.row_range(1..3);
        assert_eq!(rv.rows(), 2);
        assert_eq!(rv.cols(), 5);
        let cv = m.col_range(2..4);
        assert_eq!(cv.rows(), 5);
        assert_eq!(cv.cols(), 2);
    }

    #[test]
    fn test_swap_rows_same_row_is_noop() {
        let mut m = FieldMatrix::<F>::identity(3);
        m.swap_rows(1, 1);
        assert_eq!(m.get(1, 1), f(1));
    }

    #[test]
    fn test_axpy_row_zero_cols_is_noop() {
        let mut m = FieldMatrix::<F>::zeros(3, 0);
        m.axpy_row(0, 1, f(5));
        assert_eq!(m.shape(), (3, 0));
    }

    #[test]
    fn test_axpy_row_dst_eq_src_scales_in_place() {
        // row[dst] += factor * row[dst]  ⇔  row[dst] = (1 + factor) * row[dst].
        let mut m = FieldMatrix::<F>::zeros(2, 3);
        m.set(1, 0, f(2));
        m.set(1, 1, f(3));
        m.set(1, 2, f(1));
        // factor = 2, so row[1] = (1 + 2) * [2, 3, 1] = [6, 9, 3] mod 7 = [6, 2, 3]
        m.axpy_row(1, 1, f(2));
        assert_eq!(m.get(1, 0), f(6));
        assert_eq!(m.get(1, 1), f(2)); // 9 mod 7 = 2
        assert_eq!(m.get(1, 2), f(3));
    }

    #[test]
    fn test_axpy_row_dst_less_than_src_path() {
        let mut m = FieldMatrix::<F>::zeros(3, 2);
        m.set(0, 0, f(1));
        m.set(0, 1, f(2));
        m.set(2, 0, f(3));
        m.set(2, 1, f(4));
        // row[0] += 1 * row[2]  →  [1+3, 2+4] = [4, 6] mod 7
        m.axpy_row(0, 2, f(1));
        assert_eq!(m.get(0, 0), f(4));
        assert_eq!(m.get(0, 1), f(6));
    }

    #[test]
    fn test_is_square_non_square_returns_false() {
        let rect = FieldMatrix::<F>::zeros(2, 3);
        assert!(!rect.is_square());
        let sq = FieldMatrix::<F>::zeros(3, 3);
        assert!(sq.is_square());
    }

    #[test]
    fn test_is_symmetric_non_square_returns_false() {
        let m = FieldMatrix::<F>::zeros(2, 3);
        assert!(!m.is_symmetric());
    }

    #[test]
    fn test_is_symmetric_asymmetric_matrix_returns_false() {
        let mut m = FieldMatrix::<F>::zeros(3, 3);
        m.set(0, 1, f(1)); // m[0,1] = 1 but m[1,0] = 0 → asymmetric
        assert!(!m.is_symmetric());
    }

    #[cfg(feature = "rand")]
    #[test]
    fn test_random_seeded_is_deterministic() {
        let a = FieldMatrix::<F>::random_seeded(4, 5, 0xC0FFEE);
        let b = FieldMatrix::<F>::random_seeded(4, 5, 0xC0FFEE);
        assert_eq!(a, b);
        assert_eq!(a.shape(), (4, 5));
    }
}

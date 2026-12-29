//! Scoped algorithm choices for tests and comparisons.
//!
//! A forced route bypasses automatic selection while preserving its result.
//! Pass [`Routes`] to a free function here, [borrow](Routes::on) a matrix or
//! [move](Routes::own) it into a consuming call. The same choices apply
//! throughout nested operations. Other calls and tuning profiles are unaffected.
//!
//! Named reference algorithms also include
//! [Keller–Gehrig](crate::field::matrix::FieldMatrix::charpoly_keller_gehrig)
//! and [cubic characteristic polynomial](crate::field::matrix::FieldMatrix::charpoly_cubic),
//! [NTT multiplication](crate::field::FieldPoly::mul_ntt),
//! [fast division](crate::field::FieldPoly::div_rem_fast),
//! [series inversion](crate::field::FieldPoly::invert_series),
//! [subproduct evaluation](crate::field::poly::batch_evaluate_subproduct) and
//! [Horner evaluation](crate::field::FieldPoly::eval_batch).

use crate::alg::rref::Rref;
pub use crate::compute::row_strips::RowStrips;
use crate::field::{
    matrix::{self, FieldMatrix, MatView, MatViewMut},
    ple::Ple,
    sparse_matrix::SpFieldMatrix,
    triangular, FieldPoly, FieldVec, FiniteField,
};
use crate::matrix::BitMatrix;
use std::num::NonZeroUsize;

/// Presentation of a tower matrix operation. For tests and comparisons,
/// bypass automatic selection while preserving the field result.
/// Conversion costs O(d) coordinate moves per entry for a permutation
/// and O(d²) prime operations per entry for a general basis at degree d.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TowerPresentation {
    /// Follow ordinary dispatch.
    #[default]
    Automatic,
    /// Recurse in the tower's own basis.
    Native,
    /// Skip the shape and conversion budget tests. A carrier without a
    /// configured, usable flat map still runs in its own basis.
    Flat,
}

/// Reduction of an owned Karatsuba panel product. For tests and comparisons,
/// bypass automatic selection with the same result and O(d²) base operations
/// per output entry at relative degree d.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum KaratsubaFold {
    /// Follow ordinary dispatch, using signed additions when eligible.
    #[default]
    Automatic,
    /// Reduce by general multiply-adds, even for signed moduli. This
    /// leaves panel admission and the Karatsuba threshold unchanged.
    General,
}

/// Whole products over odd byte primes. For tests and comparisons, bypass
/// automatic scalar selection while preserving the result and O(m·k·n) work.
/// Vector kernels retain priority.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BytePrimeKernel {
    /// Follow ordinary dispatch: without a vector byte kernel, pack both
    /// operands to bytes and compute one output per dot (lane width 1).
    ///
    /// The register block shares each left load across its four block columns
    /// but reads both operands as 64-bit words. Bytes fit eight times as many
    /// coefficients in L1d and L2, and their products accumulate in 32-bit
    /// sums. An indication on fraktaali (32 KiB L1d, 512 KiB L2) favours
    /// packed bytes for primes 7 and 251 at orders 64 and 256, with one worker
    /// in a release build without `simd` (@/issue/d0c9e195).
    #[default]
    Automatic,
    /// Use the integer register block in place of packed scalar dots.
    PortableRegisterBlock,
}

/// Scheduling of concurrent coefficient products over byte primes.
/// The same byte row-panel kernel runs on either schedule. A single worker,
/// incompatible product widths or an unavailable kernel prevent row splitting.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BytePrimeBatch {
    /// Split only when whole products leave a partial wave and the
    /// batch has more L2-sized chunks of work than products.
    #[default]
    Automatic,
    /// Schedule one task per product.
    Products,
    /// Pack concurrently and divide the combined rows among the workers,
    /// even if whole products already fill the pool.
    SplitRows,
}

/// Sparse multiplication algorithm in the presentation selected by
/// [`SpFieldMatrix::matmul`], including a flat tower presentation.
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
    /// Skip packed powers and bounded convolution. The pair-count test then
    /// chooses between a decoded power table and carrier arithmetic.
    Unpacked,
}

/// Reference algorithms for forward [`SpFieldMatrix::matvec`] and
/// [`SpFieldMatrix::matmat`] products in the selected presentation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SparseForward {
    /// Follow ordinary dispatch.
    #[default]
    Automatic,
    /// Skip packed convolution, including that of a flat tower presentation.
    /// This preserves any packed-power route. A one-byte
    /// [table budget](Routes::with_table_budget) also excludes packed powers.
    Native,
}

/// Leading columns eligible for the shortest pivot row in sparse RREF.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PivotWindow {
    /// Follow ordinary dispatch, which admits all columns.
    #[default]
    Automatic,
    /// Search from the leftmost lead through that column plus the given
    /// offset, inclusive. Zero limits each pivot to the leftmost lead.
    Within(usize),
}

/// Matrix inversion from the factors of one elimination. For tests and
/// comparisons, bypass automatic selection with the same result and O(n³) work.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DenseInverse {
    /// Follow ordinary dispatch: solve on the identity, or keep the factors
    /// of an admitted prime field in f64 panels. Against the other route it
    /// needs the same leading number of products and inverts one pivot per
    /// row instead of one per cell of a leaf.
    #[default]
    Automatic,
    /// Invert both triangular factors and multiply the inverses.
    TriangularFactors,
}

/// Inversion of a bit matrix. For tests and comparisons, bypass the order test
/// of [`invert_route`](crate::alg::gauss::invert_route) with the same result
/// and O(n³/64) word operations.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BitInverse {
    /// Follow ordinary dispatch.
    #[default]
    Automatic,
    /// Eliminate one column at a time.
    Scalar,
    /// Eliminate blocks of columns through combination tables.
    M4ri,
}

/// Largest order a triangular solve, product or inversion finishes by direct
/// loops. For tests and comparisons, bypass automatic selection with the same
/// result and the same order of field operations.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TriangularLeaf {
    /// Follow ordinary dispatch, including the wider leaves of
    /// [`triangular_route`](triangular::triangular_route).
    #[default]
    Automatic,
    /// Recurse above this order in every field and for every right-hand side.
    MaxDim(NonZeroUsize),
}

/// Rows per panel of a dense solve, whose lower and upper triangles are
/// solved panel by panel. The same extent groups the identity columns of an
/// inverse and the multiplier rows that binary64 elimination packs together.
/// For tests and comparisons, bypass automatic selection with the same result
/// and the same order of field operations.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TriangularPanel {
    /// Follow ordinary dispatch, described at
    /// [`trsm_route`](triangular::trsm_route).
    #[default]
    Automatic,
    /// Solve in panels of this many rows for every number of right-hand sides.
    /// A triangle of lower order is solved recursively, and so is every
    /// triangle over a field without a classical whole-matrix kernel.
    Rows(NonZeroUsize),
}

/// Back substitution of a dense RREF with its transform. For tests and
/// comparisons, force either route with the same result.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BackSubstitution {
    /// Follow ordinary dispatch.
    #[default]
    Automatic,
    /// Clear the pivot columns one row operation at a time.
    Scalar,
    /// Solve with the pivot block, then multiply.
    Blocked,
}

/// Elimination updates of an extension field that admits both a logarithm
/// table and coefficient panels. For tests and comparisons, replace the
/// base-product limit with the same result. No limit admits an update that
/// ordinary dispatch would refuse.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EliminationUpdate {
    /// Follow ordinary dispatch.
    #[default]
    Automatic,
    /// Prefer panels to the table dot for each update that spends at most this
    /// many base products per extension product. Zero always prefers the
    /// table, `usize::MAX` the panels. In between, one elimination can use
    /// both, since the number of base products can depend on the shape.
    MaxBaseProducts(usize),
}

/// Admission of fused Schur updates, packed triangular operations and
/// their inner products. Backend, field and resource requirements still apply.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FusedAdmission {
    /// Follow ordinary dispatch.
    #[default]
    Automatic,
    /// Admit each eligible product of volume at least the given minimum.
    /// A triangle of order `m` with `n` right-hand sides counts as `m × m × n`.
    /// Its updates use their own dimensions.
    MinVolume(NonZeroUsize),
}

#[cfg(not(verify_lean))]
impl FusedAdmission {
    #[inline]
    pub(crate) fn admits(
        self,
        (m, k, n): (usize, usize, usize),
        automatic: impl FnOnce() -> bool,
    ) -> bool {
        m != 0
            && k != 0
            && n != 0
            && match self {
                Self::Automatic => automatic(),
                Self::MinVolume(min) => m.saturating_mul(k).saturating_mul(n) >= min.get(),
            }
    }
}

/// Per-call algorithm choices for tests and comparisons.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Routes {
    pub(crate) tower: TowerPresentation,
    pub(crate) karatsuba_fold: KaratsubaFold,
    pub(crate) byte_prime_kernel: BytePrimeKernel,
    pub(crate) byte_prime_batch: BytePrimeBatch,
    pub(crate) sparse_product: SparseProduct,
    pub(crate) sparse_forward: SparseForward,
    /// Zero selects structural admission.
    pub(crate) table_budget: usize,
    pub(crate) pivot_window: PivotWindow,
    pub(crate) row_strips: RowStrips,
    pub(crate) dense_inverse: DenseInverse,
    pub(crate) bit_inverse: BitInverse,
    pub(crate) triangular_leaf: TriangularLeaf,
    pub(crate) triangular_panel: TriangularPanel,
    pub(crate) back_substitution: BackSubstitution,
    pub(crate) elimination_update: EliminationUpdate,
    pub(crate) fused_admission: FusedAdmission,
}

impl Routes {
    /// Reproduce the ordinary methods without forcing any algorithm.
    pub const AUTOMATIC: Self = Self {
        tower: TowerPresentation::Automatic,
        karatsuba_fold: KaratsubaFold::Automatic,
        byte_prime_kernel: BytePrimeKernel::Automatic,
        byte_prime_batch: BytePrimeBatch::Automatic,
        sparse_product: SparseProduct::Automatic,
        sparse_forward: SparseForward::Automatic,
        table_budget: 0,
        pivot_window: PivotWindow::Automatic,
        row_strips: RowStrips::Automatic,
        dense_inverse: DenseInverse::Automatic,
        bit_inverse: BitInverse::Automatic,
        triangular_leaf: TriangularLeaf::Automatic,
        triangular_panel: TriangularPanel::Automatic,
        back_substitution: BackSubstitution::Automatic,
        elimination_update: EliminationUpdate::Automatic,
        fused_admission: FusedAdmission::Automatic,
    };

    /// Select the tower presentation, including nested products.
    #[must_use]
    pub const fn with_tower(mut self, route: TowerPresentation) -> Self {
        self.tower = route;
        self
    }

    /// Select the owned Karatsuba fold, including nested products.
    #[must_use]
    pub const fn with_karatsuba_fold(mut self, route: KaratsubaFold) -> Self {
        self.karatsuba_fold = route;
        self
    }

    /// Select the scalar kernel for byte primes, including nested products.
    #[must_use]
    pub const fn with_byte_prime_kernel(mut self, route: BytePrimeKernel) -> Self {
        self.byte_prime_kernel = route;
        self
    }

    /// Select how concurrent products over byte primes share the pool,
    /// including nested products. This leaves batch admission unchanged.
    #[must_use]
    pub const fn with_byte_prime_batch(mut self, route: BytePrimeBatch) -> Self {
        self.byte_prime_batch = route;
        self
    }

    /// Select the sparse-times-sparse product algorithm.
    #[must_use]
    pub const fn with_sparse_product(mut self, route: SparseProduct) -> Self {
        self.sparse_product = route;
        self
    }

    /// Select the algorithm of forward sparse times dense products.
    #[must_use]
    pub const fn with_sparse_forward(mut self, route: SparseForward) -> Self {
        self.sparse_forward = route;
        self
    }

    /// Set a reference budget for packed powers and logarithms of extension
    /// fields across sparse, dense and tower operations.
    ///
    /// `None` and `Some(0)` keep structural admission. A nonzero cap replaces
    /// private L2 under Ordinary and bounds Prepare. One byte excludes packed
    /// powers without excluding polynomial convolution.
    /// The decoded powers of [`SpFieldMatrix::matmul`] count towards the
    /// cap. In [`SpFieldMatrix::matmat`] the bytes that the table leaves,
    /// up to the L1 data cache, also bound the block of columns summed at once.
    /// A field under [`Prohibit`](crate::field::resources::ResourcePolicy::Prohibit)
    /// uses no table under any budget.
    #[must_use]
    pub const fn with_table_budget(mut self, bytes: Option<usize>) -> Self {
        self.table_budget = match bytes {
            Some(bytes) => bytes,
            None => 0,
        };
        self
    }

    /// Select the sparse RREF pivot window.
    #[must_use]
    pub const fn with_pivot_window(mut self, window: PivotWindow) -> Self {
        self.pivot_window = window;
        self
    }

    /// Select how a dense inverse is formed from its factors.
    #[must_use]
    pub const fn with_dense_inverse(mut self, route: DenseInverse) -> Self {
        self.dense_inverse = route;
        self
    }

    /// Select the elimination that inverts a bit matrix.
    #[must_use]
    pub const fn with_bit_inverse(mut self, route: BitInverse) -> Self {
        self.bit_inverse = route;
        self
    }

    /// Select the largest directly solved triangle, including nested ones.
    #[must_use]
    pub const fn with_triangular_leaf(mut self, leaf: TriangularLeaf) -> Self {
        self.triangular_leaf = leaf;
        self
    }

    /// Select the rows per panel of dense solves, including nested ones.
    #[must_use]
    pub const fn with_triangular_panel(mut self, panel: TriangularPanel) -> Self {
        self.triangular_panel = panel;
        self
    }

    /// Select the back substitution of an RREF with its transform.
    #[must_use]
    pub const fn with_back_substitution(mut self, route: BackSubstitution) -> Self {
        self.back_substitution = route;
        self
    }

    /// Select between the table dot and panels in elimination updates.
    #[must_use]
    pub const fn with_elimination_update(mut self, route: EliminationUpdate) -> Self {
        self.elimination_update = route;
        self
    }

    /// Select fused admission throughout this operation, including nested updates.
    #[must_use]
    pub const fn with_fused_admission(mut self, route: FusedAdmission) -> Self {
        self.fused_admission = route;
        self
    }

    /// Selects the threads of [`SpFieldMatrix::matvec`] and [`SpFieldMatrix::matmat`].
    /// Other operations ignore this choice.
    #[must_use]
    pub const fn with_row_strips(mut self, strips: RowStrips) -> Self {
        self.row_strips = strips;
        self
    }

    /// Move a matrix into a view for consuming operations without a clone.
    pub fn own<M>(self, matrix: M) -> Owned<M> {
        Owned {
            matrix,
            routes: self,
        }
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

impl<M> std::fmt::Debug for Reference<'_, M> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Reference")
            .field("routes", &self.routes)
            .finish_non_exhaustive()
    }
}

/// A matrix moved into a reference operation for tests and comparisons.
pub struct Owned<M> {
    matrix: M,
    routes: Routes,
}

impl<M> std::fmt::Debug for Owned<M> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Owned")
            .field("routes", &self.routes)
            .finish_non_exhaustive()
    }
}

impl<F: FiniteField> Owned<FieldMatrix<F>> {
    /// Factor as in [`FieldMatrix::ple`], bypassing automatic selection
    /// under the chosen routes. Same factors, panics and O(m·n·min(m,n)) work.
    pub fn ple(self) -> Ple<FieldMatrix<F>> {
        self.matrix.ple_dispatch(self.routes)
    }
}

/// Multiply as in [`matrix::gemm`] for tests and comparisons, bypassing
/// automatic tower, fold or byte-prime selection under the chosen routes.
/// Same result and panics, with O(m·k·n) classical work at fixed degree.
pub fn gemm<F: FiniteField>(
    routes: Routes,
    a: &FieldMatrix<F>,
    b: &FieldMatrix<F>,
) -> FieldMatrix<F> {
    matrix::gemm_dispatch(&routes, a, b)
}

impl<F: FiniteField> std::ops::Mul<&FieldMatrix<F>> for Reference<'_, FieldMatrix<F>> {
    type Output = FieldMatrix<F>;

    /// Multiply under the same choices as [`gemm`].
    fn mul(self, rhs: &FieldMatrix<F>) -> Self::Output {
        gemm(self.routes, self.matrix, rhs)
    }
}

/// Dense operations for tests and comparisons. Forced choices bypass
/// automatic selection throughout the calculation, with the same results
/// and panics as the corresponding [`FieldMatrix`] methods.
impl<F: FiniteField> Reference<'_, FieldMatrix<F>> {
    /// [`FieldMatrix::ple`] on a clone, O(m·n·min(m,n)) field operations.
    pub fn ple(&self) -> Ple<FieldMatrix<F>> {
        self.routes.own(self.matrix.clone()).ple()
    }

    /// [`FieldMatrix::rank`] via [`Self::ple`] at the same cost.
    pub fn rank(&self) -> usize {
        self.matrix.rank_dispatch(self.routes)
    }

    /// Canonical [`FieldMatrix::rref`] and rank, O(m·n·min(m,n)) work.
    pub fn rref(&self) -> (FieldMatrix<F>, usize) {
        self.matrix.rref_dispatch(self.routes)
    }

    /// [`FieldMatrix::rref_with_metadata`], at the cost of [`Self::rref`].
    pub fn rref_with_metadata(&self) -> Rref<FieldMatrix<F>> {
        self.matrix.rref_with_metadata_dispatch(self.routes)
    }

    /// [`FieldMatrix::nullspace`], at the cost of [`Self::rref`].
    pub fn nullspace(&self) -> Vec<FieldVec<F>> {
        self.matrix.nullspace_dispatch(self.routes)
    }

    /// [`FieldMatrix::echelon_form`] and rank, O(m·n·min(m,n)) work.
    pub fn echelon_form(&self) -> (FieldMatrix<F>, usize) {
        self.matrix.echelon_form_dispatch(self.routes)
    }

    /// [`FieldMatrix::row_echelon`], O(m²·(m+n)) work.
    pub fn row_echelon(&self) -> (FieldMatrix<F>, FieldMatrix<F>) {
        self.matrix.row_echelon_dispatch(self.routes)
    }

    /// [`FieldMatrix::det`] via [`Self::ple`] at the same cost.
    pub fn det(&self) -> F {
        self.ple().det()
    }

    /// [`Self::ple`] without matrix route observations.
    #[cfg(any(test, feature = "test-support"))]
    pub fn ple_quiet_for_test(&self) -> Ple<FieldMatrix<F>> {
        self.matrix.clone().ple_quiet_dispatch(self.routes)
    }

    /// [`Self::solve_batch`] without matrix route observations.
    #[cfg(any(test, feature = "test-support"))]
    pub fn solve_batch_quiet_for_test(&self, b: &FieldMatrix<F>) -> Option<FieldMatrix<F>> {
        self.matrix.solve_batch_quiet_dispatch(self.routes, b)
    }

    /// [`FieldMatrix::rref_with_transform`], O(m²·(m+n)) work.
    pub fn rref_with_transform(&self) -> (FieldMatrix<F>, FieldMatrix<F>) {
        self.matrix.rref_with_transform_dispatch(self.routes)
    }

    /// [`FieldMatrix::inv`] by factorization, O(n³) work.
    pub fn inv(&self) -> Option<FieldMatrix<F>> {
        self.matrix.inv_dispatch(self.routes)
    }

    /// [`FieldMatrix::solve`] by factorization, O(n³) work.
    pub fn solve(&self, b: &FieldVec<F>) -> Option<FieldVec<F>> {
        self.matrix.solve_dispatch(self.routes, b)
    }

    /// [`FieldMatrix::solve_batch`], O(n³+n²·k) work for k right-hand sides.
    pub fn solve_batch(&self, b: &FieldMatrix<F>) -> Option<FieldMatrix<F>> {
        self.matrix.solve_batch_dispatch(self.routes, b)
    }

    /// [`FieldMatrix::charpoly`] via projection with O(n³) cubic fallback.
    pub fn charpoly(&self) -> FieldPoly<F> {
        self.matrix.charpoly_with_routes(self.routes)
    }

    /// [`FieldMatrix::minpoly`] via projection and cyclic decomposition.
    /// A degree-d candidate may take O(d·n³) operations to verify.
    pub fn minpoly(&self) -> FieldPoly<F> {
        self.matrix.minpoly_with_routes(self.routes)
    }
}

/// Solves on held factors for tests and comparisons, with the same results and
/// panics as the corresponding [`Ple`] methods.
impl<F: FiniteField> Reference<'_, Ple<FieldMatrix<F>>> {
    /// Solve for one right-hand side as in [`Ple::solve`], O(n²) work.
    pub fn solve(&self, b: &FieldVec<F>) -> Option<FieldVec<F>> {
        self.matrix.solve_dispatch(self.routes, b)
    }

    /// Solve for k right-hand sides as in [`Ple::solve_batch`], O(n²·k) work.
    pub fn solve_batch(&self, b: &FieldMatrix<F>) -> Option<FieldMatrix<F>> {
        self.matrix.solve_batch_dispatch(self.routes, b)
    }

    /// [`Self::solve_batch`] without matrix route observations.
    #[cfg(any(test, feature = "test-support"))]
    pub fn solve_batch_quiet_for_test(&self, b: &FieldMatrix<F>) -> Option<FieldMatrix<F>> {
        self.matrix.solve_batch_quiet_dispatch(self.routes, b)
    }

    /// Invert as in [`Ple::inv`], O(n³) work.
    pub fn inv(&self) -> Option<FieldMatrix<F>> {
        self.matrix.inv_dispatch(self.routes)
    }
}

/// Bit-matrix inversion for tests and comparisons.
impl Reference<'_, BitMatrix> {
    /// Invert as in [`BitMatrix::inv`] under the chosen [`BitInverse`], with
    /// the same result, panics and O(n³/64) word operations.
    pub fn inv(&self) -> Option<BitMatrix> {
        self.matrix.inv_dispatch(self.routes.bit_inverse)
    }
}

/// Sparse operations for tests and comparisons. Forced choices bypass
/// automatic selection, with the same results and panics as the corresponding
/// [`SpFieldMatrix`] methods.
impl<F: FiniteField> Reference<'_, SpFieldMatrix<F>> {
    /// [`SpFieldMatrix::matvec`] in the selected tower basis under the
    /// chosen [`SparseForward`] and table budget, O(nnz) multiply-adds.
    pub fn matvec(&self, x: &FieldVec<F>) -> FieldVec<F> {
        self.matrix.matvec_dispatch(self.routes, x)
    }

    /// [`SpFieldMatrix::matvec_transpose`] under the chosen table budget,
    /// O(nnz) multiply-adds.
    pub fn matvec_transpose(&self, x: &FieldVec<F>) -> FieldVec<F> {
        self.matrix.matvec_transpose_dispatch(self.routes, x)
    }

    /// [`SpFieldMatrix::matmat`] in the selected tower basis under the
    /// chosen [`SparseForward`] and table budget, O(nnz·k) multiply-adds for
    /// k columns.
    pub fn matmat(&self, b: &FieldMatrix<F>) -> FieldMatrix<F> {
        self.matrix.matmat_dispatch(self.routes, b)
    }

    /// Compute the same canonical CSR as [`SpFieldMatrix::matmul`],
    /// bypassing automatic product selection when [`SparseProduct`] is forced.
    /// The scatter visits each contributing pair once. The decoded table
    /// additionally stores and decodes q − 1 field elements for order q.
    ///
    /// # Panics
    ///
    /// Panics if the matrix column count differs from `other.rows()`.
    pub fn matmul(&self, other: &SpFieldMatrix<F>) -> SpFieldMatrix<F> {
        self.matrix.matmul_dispatch(other, self.routes)
    }

    /// Compute the same canonical CSR as [`SpFieldMatrix::rref`],
    /// bypassing automatic pivot scheduling with [`PivotWindow::Within`].
    /// Worst-case cost is `O(rows · cols · min(rows, cols))` field operations.
    pub fn rref(&self) -> SpFieldMatrix<F> {
        self.matrix.rref_dispatch(self.routes)
    }
}

/// Solve an upper triangular system as in [`triangular::trsm_upper`] for
/// tests and comparisons. Forced routes bypass automatic product selection
/// with the same result, panics and O(m²·n) work.
pub fn trsm_upper<F: FiniteField>(routes: Routes, a: MatView<'_, F>, b: MatViewMut<'_, F>) {
    triangular::trsm_upper_dispatch(routes, a, b);
}

/// Solve a lower triangular system as in [`triangular::trsm_lower`] for
/// tests and comparisons. Forced routes bypass automatic product selection
/// with the same result, panics and O(m²·n) work.
pub fn trsm_lower<F: FiniteField>(routes: Routes, a: MatView<'_, F>, b: MatViewMut<'_, F>) {
    triangular::trsm_lower_dispatch(routes, a, b);
}

/// Solve an upper triangular system as in [`triangular::trsm_upper_blocked`] for
/// tests and comparisons. Forced routes bypass automatic product selection
/// with the same result, panics and O(m²·n) work.
pub fn trsm_upper_blocked<F: FiniteField>(
    routes: Routes,
    a: MatView<'_, F>,
    b: MatViewMut<'_, F>,
    block_size: usize,
) {
    triangular::trsm_upper_blocked_dispatch(routes, a, b, block_size);
}

/// Solve a lower triangular system as in [`triangular::trsm_lower_blocked`] for
/// tests and comparisons. Forced routes bypass automatic product selection
/// with the same result, panics and O(m²·n) work.
pub fn trsm_lower_blocked<F: FiniteField>(
    routes: Routes,
    a: MatView<'_, F>,
    b: MatViewMut<'_, F>,
    block_size: usize,
) {
    triangular::trsm_lower_blocked_dispatch(routes, a, b, block_size);
}

/// Multiply by an upper triangle as in [`triangular::trmm_upper`] for tests
/// and comparisons, with the same result, panics and O(m²·n) work.
pub fn trmm_upper<F: FiniteField>(routes: Routes, a: MatView<'_, F>, b: MatViewMut<'_, F>) {
    triangular::trmm_upper_dispatch(routes, a, b);
}

/// Multiply by a lower triangle as in [`triangular::trmm_lower`] for tests
/// and comparisons, with the same result, panics and O(m²·n) work.
pub fn trmm_lower<F: FiniteField>(routes: Routes, a: MatView<'_, F>, b: MatViewMut<'_, F>) {
    triangular::trmm_lower_dispatch(routes, a, b);
}

/// Invert an upper triangle as in [`triangular::trtri_upper`] for tests and
/// comparisons, with the same result, panics and O(m³) work.
pub fn trtri_upper<F: FiniteField>(routes: Routes, a: MatViewMut<'_, F>) {
    triangular::trtri_upper_dispatch(routes, a);
}

/// Invert a lower triangle as in [`triangular::trtri_lower`] for tests and
/// comparisons, with the same result, panics and O(m³) work.
pub fn trtri_lower<F: FiniteField>(routes: Routes, a: MatViewMut<'_, F>) {
    triangular::trtri_lower_dispatch(routes, a);
}

/// Multiply two triangles as in [`triangular::trtrm`] for tests and
/// comparisons, with the same result, panics and O(m³) work.
pub fn trtrm<F: FiniteField>(routes: Routes, l: MatViewMut<'_, F>, u: MatView<'_, F>) {
    triangular::trtrm_dispatch(routes, l, u);
}

/// Run independent base GEMMs in the caller's pool for tests and comparisons.
/// Each product keeps the supplied choices, bypassing automatic kernel and
/// fold selection with the same result and classical O(m·k·n) work per pair.
/// Results and optional observations follow pair order. Field overrides can
/// return this function as their [`crate::field::panel_gemm::PanelProductBatch`].
/// Pass `None` for `parts` outside a field hook.
///
/// # Panics
///
/// As in [`crate::field::panel_gemm::parallel_base_products`], a pair must
/// have compatible fields and dimensions. Lent parts must match the pair count.
#[cfg(all(feature = "parallel", not(verify_lean)))]
pub fn parallel_base_products<B: FiniteField>(
    choice: Routes,
    products: &mut [crate::field::panel_gemm::PanelProduct<'_, B>],
    record_observations: bool,
    parts: Option<&mut [crate::field::panel_gemm::ProductParts]>,
) -> Vec<FieldMatrix<B>> {
    crate::field::panel_gemm::parallel_base_products_dispatch(
        choice,
        products,
        record_observations,
        parts,
    )
}

/// A prime field type whose GEMM route [`prime_gemm_route`] can predict:
/// [`Fp<P, M>`](crate::gfp::Fp) for every resource marker `M`.
#[cfg(feature = "simd")]
pub trait PrimeGemmField {
    #[doc(hidden)]
    fn gemm_route(
        routes: Routes,
        m: usize,
        k: usize,
        n: usize,
    ) -> crate::gfp::simd_ops::PrimeGemmRoute;
}

#[cfg(feature = "simd")]
impl<const P: u64, M: crate::field::resources::ResourceMarker> PrimeGemmField
    for crate::gfp::Fp<P, M>
{
    fn gemm_route(
        routes: Routes,
        m: usize,
        k: usize,
        n: usize,
    ) -> crate::gfp::simd_ops::PrimeGemmRoute {
        crate::gfp::simd_ops::prime_gemm_route_dispatch::<P>(routes, m, k, n)
    }
}

/// Predict the route a prime-field GEMM of `m × k` by `k × n` takes over `F`
/// for tests and comparisons, bypassing automatic scalar selection as in
/// [`gemm`]. `F` is [`Fp<P, M>`](crate::gfp::Fp): all resource markers
/// select the same product routes. The portable integer block is reported as deferred.
/// `crate::field::matrix::observe_gemm` under `test-support` records the
/// executed route of a product for comparison.
///
/// | Prime band | Default route on a supported host |
/// |---|---|
/// | 2 | Bitwise field arithmetic (deferred) |
/// | 3 through 251 | Byte lanes, integer panels on skinny outputs at 251, packed byte dots without vector kernels |
/// | 252 through 65535 | u16 panel, f64 cascade on wide outputs |
/// | Mersenne31 | Row-major strips or transposed dots |
/// | Other canonical Mersenne and Proth primes | Canonical field arithmetic (deferred) |
/// | Other Montgomery primes above 65536 | `Digits(D)` on admitted shapes, otherwise the portable integer block (deferred) |
///
/// `GoldilocksFp` has its own canonical carrier. The small and medium windows
/// use compile-time bounds. For full-length Montgomery digit products,
/// `D = ceil(bit_length(P−1)/s)` and `k · 2^(2s) ≤ 2^53`. One through four
/// digits take one, three, six and ten exact products. Centered inner chunks
/// report `Digits(1)`. Splitting only the right operand reports `Digits(2)`
/// for its two channels. AVX2/FMA, a full register tile and the private L2
/// footprint govern automatic admission (see [`crate::tuning::MontgomeryGemm`]).
/// Without a vector byte kernel, odd byte primes report
/// `ScalarByte` at nonempty shapes, and a forced register block defers to the
/// portable integer block. Constant work. Available with `simd`; the kernel
/// choice itself also applies to builds without `simd`.
#[cfg(feature = "simd")]
#[must_use]
pub fn prime_gemm_route<F: PrimeGemmField>(
    routes: Routes,
    m: usize,
    k: usize,
    n: usize,
) -> crate::gfp::simd_ops::PrimeGemmRoute {
    F::gemm_route(routes, m, k, n)
}

/// Predict the structural panel threshold for tests and comparisons under
/// the chosen byte-prime kernel, bypassing automatic scalar selection.
/// Constant work. Panics as in [`crate::field::panel_gemm::structural_min_volume`].
#[cfg(not(verify_lean))]
#[must_use]
pub fn structural_min_volume<B: FiniteField>(
    routes: Routes,
    d: usize,
    m: usize,
    k: usize,
    n: usize,
) -> usize {
    crate::field::panel_gemm::structural_min_volume_dispatch::<B>(routes, d, m, k, n)
}

/// Predict the panel route for tests and comparisons, bypassing automatic
/// byte-prime selection as in [`gemm`]. At most cubic work in the relative
/// degree. Panics as in [`crate::field::panel_gemm::panel_route`].
#[cfg(not(verify_lean))]
#[must_use]
pub fn panel_route<F: crate::field::panel_gemm::PanelCarrier>(
    routes: Routes,
    sample: &F,
    m: usize,
    k: usize,
    n: usize,
    threshold: crate::field::panel_gemm::PanelThreshold,
) -> crate::field::panel_gemm::PanelRoute {
    crate::field::panel_gemm::panel_route_with_policy(routes, sample, m, k, n, threshold, false)
}

#[cfg(all(test, not(verify_lean)))]
mod tests;

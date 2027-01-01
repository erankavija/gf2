//! Block-recursive triangular primitives over matrix views: `trsm`, `trmm`,
//! `trtri` and `trtrm` (`@/citation/DumasPernet2012` §2.1, alg. 2.1–2.4),
//! each operating in place as a reduction to the GEMM kernels of
//! [`crate::field::matrix`]. A small dimension takes the field's
//! triangular-leaf hook, or a direct loop where the field declines. Quartic
//! binary byte solves size the leaf from the private caches and byte kernel
//! width. Over a runtime binary field, operands within the private cache take a
//! direct loop of word sums at every dimension, and byte operands with enough
//! columns run on one packed copy. A forced [`TriangularLeaf`] overrides the
//! leaf of each. The blocked solves
//! [`trsm_upper_blocked`] and [`trsm_lower_blocked`] follow
//! `@/citation/Higham2002` §14.1.
//!
//! Runtime binary inputs resolve their [resource policy](super::resources::ResourcePolicy)
//! over the stored, participating entries. Mixed policies can require a
//! temporary `O(m²)` copy of a borrowed triangle of order `m`.

use crate::field::matrix::{
    gemm_axpy_into_view_diag, gemm_axpy_with_workspace, gemm_into_view_with_workspace,
    gemm_sub_with_workspace, FieldMatrix, MatView, MatViewMut, ObservationPolicy,
    RecordObservations, SchurProduct, UnitDiag, UpdateWorkspace,
};
use crate::field::panel_gemm::WorkspacePart;
use crate::field::resources::{
    assert_one_field, mixed_operands, one_handle, rebind_all, ResourcePolicy, StoredEntries,
};
use crate::field::vec::scale_slice;
use crate::field::FiniteField;
#[cfg(not(verify_lean))]
use crate::gf2m::elimination::admits_triangle;
use crate::matrix_like::MatrixLike;
use crate::reference::{Routes, TriangularLeaf, TriangularPanel};
use crate::tuning;

/// Rows per panel of a blocked triangular solve. The same extent groups the
/// identity columns of an inverse and the multiplier rows that binary64
/// elimination packs together.
///
/// This is a measured value (@/issue/8c868cbf). For example, runs on a Ryzen 9 5900X
/// over GF(251) favour 64 rows over 128 at order 129 and 128 rows at orders 193
/// and 257, but over GF(2^31 - 1) with four workers 128 rows took 1.12 to 1.14
/// times the time at order 256. With heap trimming off they took 0.99 times.
/// [`TriangularPanel`] forces another value for one call.
pub const TRSM_BLOCKED_PANEL_SIZE: usize = 64;

/// The selected arm of the triangular-solve dispatcher.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TrsmRoute {
    /// Use the recursive triangular solve.
    Recursive,
    /// Use the blocked triangular solve.
    Blocked,
}

/// Reports the triangular-solve arm for a matrix of dimension `n`.
///
/// Dimensions from [`TRSM_BLOCKED_PANEL_SIZE`] on take the blocked path. The
/// panel alone sets this bound: a triangle that fits in one panel leaves
/// nothing to block, and its panel is solved recursively. [`TriangularPanel`]
/// moves the bound together with the panel.
#[must_use]
pub fn trsm_route(n: usize) -> TrsmRoute {
    trsm_route_resolved(TRSM_BLOCKED_PANEL_SIZE, n)
}

/// The panel rows of a dense solve under `choice`.
pub(super) fn panel_rows(choice: Routes) -> usize {
    match choice.triangular_panel {
        TriangularPanel::Automatic => TRSM_BLOCKED_PANEL_SIZE,
        TriangularPanel::Rows(rows) => rows.get(),
    }
}

pub(super) fn trsm_route_resolved(panel_rows: usize, n: usize) -> TrsmRoute {
    if n >= panel_rows {
        TrsmRoute::Blocked
    } else {
        TrsmRoute::Recursive
    }
}

// The triangular records belong to the calling thread: every public
// operation records after its inner work, and nothing here runs in parallel.
#[cfg(any(test, feature = "test-support"))]
std::thread_local! {
    // Restored by field::matrix::observation_cells.
    pub(crate) static LAST_EFFECTIVE_TRSM_PANEL_ROWS: std::cell::Cell<Option<usize>> =
        const { std::cell::Cell::new(None) };
    // Restored by field::matrix::observation_cells.
    pub(crate) static LAST_EFFECTIVE_TRIANGULAR_ROUTE: std::cell::Cell<Option<(usize, TriangularRoute)>> =
        const { std::cell::Cell::new(None) };
    // Restored by field::matrix::observation_cells.
    pub(crate) static PACKED_TRIANGULAR_RUNS: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
}

/// Takes the number of triangular operations the calling thread has run on
/// packed rows since the last call. An equal result does not show that route.
#[cfg(any(test, feature = "test-support"))]
pub fn take_packed_triangular_runs() -> usize {
    PACKED_TRIANGULAR_RUNS.take()
}

/// Clears the calling thread's test-support observation of the last blocked
/// TRSM panel width.
#[cfg(any(test, feature = "test-support"))]
pub fn reset_last_effective_trsm_panel_rows() {
    LAST_EFFECTIVE_TRSM_PANEL_ROWS.set(None);
}

/// Returns the panel width the calling thread's last blocked TRSM observed at
/// its callee entry.
///
/// Route tests use it to verify that the selected panel reaches the blocked
/// callees, which an equal result does not show.
#[cfg(any(test, feature = "test-support"))]
#[must_use]
pub fn last_effective_trsm_panel_rows() -> Option<usize> {
    LAST_EFFECTIVE_TRSM_PANEL_ROWS.get()
}

/// The largest triangular dimension handled by a direct loop rather than
/// another recursive split.
///
/// This is a measured value (@/issue/8c868cbf). For example, on a Ryzen 9 5900X the
/// largest leaf whose half update stays below the whole-GEMM volume took 1.2
/// to 2.2 times the time, and the best leaf depends on the field.
/// [`TriangularLeaf`] forces another value for one call.
pub(crate) const TRI_BASE_MAX_DIM: usize = 8;

/// The selected arm of a triangular primitive's base-case dispatcher.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TriangularRoute {
    /// Use the direct base-case loop.
    BaseCase,
    /// Continue the recursive triangular algorithm.
    Recursive,
}

/// Reports the triangular base-case arm for dimension `m`.
///
/// Small dimensions take the direct base case; larger dimensions recurse.
/// Quartic binary solves with a byte kernel resolve their leaf from the matrix
/// shape and host caches at the solve entry. Over a runtime binary field of
/// one-word elements, a solve or product is direct at every dimension with one
/// right-hand side, and with several while both operands fit the private cache
/// and no byte kernel applies.
#[must_use]
pub fn triangular_route(m: usize) -> TriangularRoute {
    triangular_route_resolved(TRI_BASE_MAX_DIM, m)
}

/// The leaf of an operation without a wider automatic one.
pub(super) fn leaf_max_dim(choice: Routes) -> usize {
    match choice.triangular_leaf {
        TriangularLeaf::Automatic => TRI_BASE_MAX_DIM,
        TriangularLeaf::MaxDim(dim) => dim.get(),
    }
}

fn trsm_base_max_dim<F: FiniteField>(choice: Routes, a: &MatView<'_, F>, cols: usize) -> usize {
    let base = leaf_max_dim(choice);
    if F::simd_ple_panel_lane(choice.gf256_product, None) == Some(super::PlePanelLane::Byte)
        && F::cardinality_log2_hint() == Some(4)
        && a.rows() != 0
        && a.row_slice(0)[0].extension_degree() == 4
        && choice.triangular_leaf == TriangularLeaf::Automatic
    {
        // Keep the triangle's wide coefficients in L1 and the packed RHS in L2.
        let caches = tuning::host_caches();
        let rows = (caches.l1d / size_of::<F>().max(1))
            .isqrt()
            .min(caches.l2 / cols.max(1));
        let lanes = crate::gf256_region(false).gemm_strip;
        return base.max(rows / lanes * lanes);
    }
    base
}

pub(super) fn triangular_route_resolved(base_case_max_dim: usize, m: usize) -> TriangularRoute {
    if m <= base_case_max_dim {
        TriangularRoute::BaseCase
    } else {
        TriangularRoute::Recursive
    }
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn record_triangular_route(base_case_max_dim: usize, route: TriangularRoute) {
    LAST_EFFECTIVE_TRIANGULAR_ROUTE.set(Some((base_case_max_dim, route)));
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn record_trsm_panel_rows(rows: usize) {
    LAST_EFFECTIVE_TRSM_PANEL_ROWS.set(Some(rows));
}

/// Clears the calling thread's test-support observation of the last public
/// triangular route.
#[cfg(any(test, feature = "test-support"))]
pub fn reset_last_effective_triangular_route() {
    LAST_EFFECTIVE_TRIANGULAR_ROUTE.set(None);
}

/// Returns the resolved base-case threshold and top-level route observed by
/// the calling thread's most recent public triangular operation after the
/// last reset.
///
/// Route reporters remain pure. Each public operation publishes once at its
/// outer boundary, so recursive splits do not add candidate-dependent writes.
#[cfg(any(test, feature = "test-support"))]
#[must_use]
pub fn last_effective_triangular_route() -> Option<(usize, TriangularRoute)> {
    LAST_EFFECTIVE_TRIANGULAR_ROUTE.get()
}

/// In-place operation on the rows of `b` with a triangle `a`.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TriangularOp {
    /// `b ← a⁻¹ · b`.
    Solve,
    /// `b ← a · b`.
    Multiply,
    /// `b ← a · b` for a unit lower triangular `b`. Only the entries below its
    /// diagonal are read.
    MultiplyUnitLower,
}

/// The orders at which a packed operation divides its triangle.
#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub struct TriangularBlocks {
    /// Largest order of a direct loop.
    pub leaf: usize,
    /// Order of the diagonal blocks split off one by one before the halving
    /// starts, or 0 for halving alone.
    pub panel: usize,
}

impl TriangularBlocks {
    /// Whether a triangle of order `m` is divided by panels.
    #[inline]
    pub(crate) fn splits_panels(self, m: usize) -> bool {
        self.panel != 0 && m > self.panel
    }

    /// Whether a triangle of order `m` runs without updates.
    #[inline]
    pub(crate) fn is_direct(self, m: usize) -> bool {
        m <= self.leaf.max(1) && !self.splits_panels(m)
    }
}

// Only public entries need resolution. PLE and the recursive kernels
// already share one policy across all of their subproblems.
#[derive(Clone, Copy)]
enum Part {
    Upper,
    Lower,
    StrictLower,
    Full,
}

impl Part {
    fn columns(self, row: usize, cols: usize) -> std::ops::Range<usize> {
        match self {
            Self::Upper => row..cols,
            Self::Lower => 0..row + 1,
            Self::StrictLower => 0..row,
            Self::Full => 0..cols,
        }
    }

    fn rebind<F: FiniteField>(self, a: &mut MatViewMut<'_, F>, witness: &F) {
        for i in 0..a.rows() {
            let cols = self.columns(i, a.cols());
            rebind_all(&mut a.row_slice_mut(i)[cols], witness);
        }
    }

    #[inline]
    fn resolve<F: FiniteField>(self, a: &mut MatViewMut<'_, F>) {
        if F::zero_hint().is_none() && a.rows() == a.cols() {
            if let Some(w) = mixed_operands([(self, &a.as_view())]).cloned() {
                self.rebind(a, &w);
            }
        }
    }

    #[inline]
    fn with_rhs<F: FiniteField>(
        self,
        a: MatView<'_, F>,
        mut b: MatViewMut<'_, F>,
        rhs: Part,
        run: impl FnOnce(MatView<'_, F>, MatViewMut<'_, F>),
    ) {
        if F::zero_hint().is_some()
            || a.rows() == 0
            || b.cols() == 0
            || a.rows() != a.cols()
            || a.rows() != b.rows()
            || (matches!(rhs, Part::StrictLower) && b.cols() != a.rows())
        {
            return run(a, b);
        }
        let w = mixed_operands([(self, &a), (rhs, &b.as_view())]).cloned();
        if matches!(rhs, Part::StrictLower)
            && triangular_route(a.rows()) == TriangularRoute::Recursive
        {
            // TRTRM's dense updates use the implicit zeros above L's diagonal.
            let zero = w.as_ref().unwrap_or(&a.row_slice(0)[0]).zero_like();
            for i in 0..b.rows() {
                b.row_slice_mut(i)[i + 1..].fill(zero.clone());
            }
        }
        if let Some(w) = w {
            rhs.rebind(&mut b, &w);
            let mut resolved = FieldMatrix::new(a.rows(), a.cols(), w.zero_like());
            for i in 0..a.rows() {
                let cols = self.columns(i, a.cols());
                for (d, x) in resolved.row_mut(i)[cols.clone()]
                    .iter_mut()
                    .zip(&a.row_slice(i)[cols])
                {
                    *d = x.rebind_like(&w);
                }
            }
            run(resolved.submat(.., ..), b);
        } else {
            run(a, b);
        }
    }
}

impl<'a, F: FiniteField> StoredEntries<'a, F> for (Part, &'a MatView<'_, F>) {
    #[inline]
    fn first(self) -> Option<&'a F> {
        let (part, a) = self;
        let row = usize::from(matches!(part, Part::StrictLower));
        (row < a.rows() && a.cols() > 0).then(|| &a.row_slice(row)[0])
    }

    /// Compares row by row, with one loop per shape to keep the choice out of
    /// the rows.
    #[inline]
    fn share_handle(self, first: &F) -> bool {
        let (part, a) = self;
        let mut rows = 0..a.rows();
        match part {
            Part::Upper => rows.all(|i| one_handle(first, &a.row_slice(i)[i..])),
            Part::Lower => rows.all(|i| one_handle(first, &a.row_slice(i)[..i + 1])),
            Part::StrictLower => rows.all(|i| one_handle(first, &a.row_slice(i)[..i])),
            Part::Full if a.cols() == 1 => rows.all(|i| first.shares_handle(&a.row_slice(i)[0])),
            Part::Full => rows.all(|i| one_handle(first, a.row_slice(i))),
        }
    }

    fn entries(self) -> impl Iterator<Item = &'a F> {
        let (part, a) = self;
        (0..a.rows()).flat_map(move |i| &a.row_slice(i)[part.columns(i, a.cols())])
    }
}

/// Solves `a · x = b` for one entry on the handle of `a`, which settles both
/// field and policy.
#[inline]
fn try_solve_cell<F: FiniteField>(
    choice: Routes,
    op: &str,
    a: &MatView<'_, F>,
    b: &mut MatViewMut<'_, F>,
) -> bool {
    if F::zero_hint().is_some() || [a.rows(), a.cols(), b.rows(), b.cols()] != [1; 4] {
        return false;
    }
    let (pivot, x) = (&a.row_slice(0)[0], &mut b.row_slice_mut(0)[0]);
    if !pivot.shares_handle(x) {
        return false;
    }
    if !pivot.is_one() {
        let inv = pivot
            .inv()
            .unwrap_or_else(|| panic!("{op}: zero pivot at A[0, 0] = 0 — matrix is singular"));
        *x *= &inv;
    }
    let base = trsm_base_max_dim(choice, a, 1);
    RecordObservations::triangular_route(base, triangular_route_resolved(base, 1));
    true
}

/// Runs `op` on a copy of `b` that stores its columns one after another, `m`
/// entries each, and stores the copy when `op` returns true. Declines, leaving
/// `b` as it was, unless the shapes fit and the field has table-free word sums,
/// which compare the handles of their operands while reading them. Such a pass
/// over all entries needs no policy scan, provided `op` reads no table and
/// declines entries of several handles. `admits` declines before any entry of
/// `b` is read. A forced leaf below the order or a forced update route
/// declines as well, which leaves the recursion to it. So do several columns
/// when both operands exceed the private cache, since the recursion reuses it by
/// blocks and in parallel.
///
/// Under `Part::StrictLower`, `b` is unit lower triangular: the copy holds ones
/// on its diagonal and above.
#[inline]
fn try_columns<F: FiniteField>(
    choice: Routes,
    a: &MatView<'_, F>,
    b: &mut MatViewMut<'_, F>,
    part: Part,
    admits: impl FnOnce(&F) -> bool,
    op: impl FnOnce(&F, &mut [F]) -> bool,
) -> bool {
    let (m, n) = (a.rows(), b.cols());
    if F::zero_hint().is_some() || m == 0 || n == 0 || a.cols() != m || b.rows() != m {
        return false;
    }
    let unit_lower = matches!(part, Part::StrictLower);
    if unit_lower && (n != m || m == 1) {
        return false;
    }
    let first = &a.row_slice(0)[0];
    if !first.product_resolves_policy() || !admits(first) {
        return false;
    }
    let bytes = m
        .saturating_mul(m.saturating_add(n))
        .saturating_mul(size_of::<F>());
    if n > 1 && bytes > tuning::host_caches().l2 {
        return false;
    }
    let blocks = TriangularBlocks {
        leaf: leaf_max_dim(choice),
        panel: 0,
    };
    if matches!(choice.triangular_leaf, TriangularLeaf::MaxDim(dim) if m > dim.get())
        || update_route_is_forced(choice, first, m, blocks)
    {
        return false;
    }
    super::ple::EliminationWorkspace::<F>::with(|w, _| {
        let x = w.block.scratch_cells(n, m);
        // The workspace releases cells that own a handle after every call.
        x.clear();
        let view = b.as_view();
        if unit_lower {
            let one = view.row_slice(1)[0].one_like();
            for j in 0..n {
                x.extend((0..=j).map(|_| one.clone()));
                x.extend((j + 1..m).map(|i| view.row_slice(i)[j].clone()));
            }
        } else {
            for j in 0..n {
                x.extend((0..m).map(|i| view.row_slice(i)[j].clone()));
            }
        }
        let done = op(first, x);
        if done {
            for (j, column) in x.chunks_exact_mut(m).enumerate() {
                for (i, x) in column.iter_mut().enumerate() {
                    std::mem::swap(&mut b.row_slice_mut(i)[j], x);
                }
            }
        }
        done
    })
}

/// Solves with one word sum per entry of `b`, as [`try_columns`] describes.
fn try_solve_columns<F: FiniteField, const UPPER: bool>(
    choice: Routes,
    a: &MatView<'_, F>,
    b: &mut MatViewMut<'_, F>,
) -> bool {
    let (m, n) = (a.rows(), b.cols());
    // An inverse under Prepare reads a table. Later pivots share the handle of
    // the first, or the solve declines.
    let table_free = |first: &F| {
        first.resource_policy() != ResourcePolicy::Prepare
            || (0..m).all(|i| a.row_slice(i)[i].is_one())
    };
    // The sums compare the field of `a` with that of `b` from order two.
    let solved = m > 1
        && try_columns(choice, a, b, Part::Full, table_free, |first, x| {
            (0..m).all(|step| {
                let i = if UPPER { m - 1 - step } else { step };
                let known = if UPPER { i + 1..m } else { 0..i };
                let row = a.row_slice(i);
                let pivot = &row[i];
                if !first.shares_handle(pivot) {
                    return false;
                }
                let inv = if pivot.is_one() {
                    None
                } else if let Some(inv) = pivot.inv() {
                    Some(inv)
                } else {
                    return false;
                };
                let row = &row[known.clone()];
                x.chunks_exact_mut(m).all(|x| {
                    if !x[0].shares_handle(&x[i]) {
                        return false;
                    }
                    if step > 0 {
                        let known = &x[known.clone()];
                        let Some(sum) = F::try_one_policy_dot_product(first, &x[0], row, known)
                        else {
                            return false;
                        };
                        x[i] -= &sum;
                    }
                    if let Some(inv) = &inv {
                        x[i] *= inv;
                    }
                    true
                })
            })
        });
    if solved {
        RecordObservations::triangular_route(
            trsm_base_max_dim(choice, a, n),
            TriangularRoute::BaseCase,
        );
    }
    solved
}

/// Multiplies with one word sum per entry of `b`, as [`try_columns`]
/// describes.
fn try_multiply_columns<F: FiniteField, const UPPER: bool>(
    choice: Routes,
    a: &MatView<'_, F>,
    b: &mut MatViewMut<'_, F>,
    part: Part,
) -> bool {
    let m = a.rows();
    let unit_lower = matches!(part, Part::StrictLower);
    try_columns(
        choice,
        a,
        b,
        part,
        |_| true,
        |first, x| {
            x.chunks_exact_mut(m).enumerate().all(|(j, x)| {
                let right = x[0].clone();
                (0..m).all(|step| {
                    let i = if UPPER { step } else { m - 1 - step };
                    let read = match (UPPER, unit_lower) {
                        // The entries above the unit diagonal are zero.
                        (true, true) => i.max(j)..m,
                        (true, false) => i..m,
                        (false, _) => 0..i + 1,
                    };
                    let row = &a.row_slice(i)[read.clone()];
                    match F::try_one_policy_dot_product(first, &right, row, &x[read]) {
                        Some(sum) => x[i] = sum,
                        None => return false,
                    }
                    true
                })
            })
        },
    )
}

/// Whether a forced route takes the updates of a triangle of order `m`
/// from the byte product. The byte-packed fields read no other route selector
/// in an update, and only the recursion runs the forced kernel.
fn update_route_is_forced<F: FiniteField>(
    choice: Routes,
    sample: &F,
    m: usize,
    blocks: TriangularBlocks,
) -> bool {
    !blocks.is_direct(m)
        && tuning::skinny_output(choice).route == tuning::SkinnyOutputRoute::ForceSkinny
        && F::simd_ple_panel_lane(choice.gf256_product, Some(sample))
            == Some(super::PlePanelLane::Byte)
}

/// Runs `op` on packed rows of `b`. The passes over `a` and `b` decide the
/// policy, as [`FiniteField::try_packed_triangular`] describes. Returns the
/// route taken at the direct order of `blocks`.
#[cfg(not(verify_lean))]
fn try_packed<F: FiniteField, const UPPER: bool>(
    choice: Routes,
    op: TriangularOp,
    a: &MatView<'_, F>,
    b: &mut MatViewMut<'_, F>,
    blocks: TriangularBlocks,
) -> Option<TriangularRoute> {
    let (m, n) = (a.rows(), b.cols());
    if F::zero_hint().is_some() || m == 0 || n == 0 || a.cols() != m || b.rows() != m {
        return None;
    }
    if op == TriangularOp::MultiplyUnitLower && n != m
        || F::simd_ple_panel_lane(choice.gf256_product, Some(&a.row_slice(0)[0]))
            != Some(super::PlePanelLane::Byte)
        || !admits_triangle(choice.fused_admission, m, n)
        || update_route_is_forced(choice, &a.row_slice(0)[0], m, blocks)
    {
        return None;
    }
    let ran = super::ple::EliminationWorkspace::<F>::with(|_, u| {
        F::try_packed_triangular::<UPPER>(choice, op, a, b, Some(&mut *u.fields), blocks)
    });
    #[cfg(any(test, feature = "test-support"))]
    PACKED_TRIANGULAR_RUNS.set(PACKED_TRIANGULAR_RUNS.get() + usize::from(ran));
    ran.then(|| triangular_route_resolved(blocks.leaf, m))
}

/// The routes of a runtime field that need no policy scan. One column takes the
/// word sums, and several the packed rows when packing amortizes across columns.
fn try_solve_unscanned<F: FiniteField, const UPPER: bool>(
    choice: Routes,
    op: &str,
    a: &MatView<'_, F>,
    b: &mut MatViewMut<'_, F>,
) -> bool {
    if F::zero_hint().is_some() {
        return false;
    }
    if try_solve_cell(choice, op, a, b)
        || b.cols() == 1 && try_solve_columns::<F, UPPER>(choice, a, b)
    {
        return true;
    }
    #[cfg(not(verify_lean))]
    {
        let leaf = trsm_base_max_dim(choice, a, b.cols());
        if let Some(route) = try_packed::<F, UPPER>(
            choice,
            TriangularOp::Solve,
            a,
            b,
            TriangularBlocks { leaf, panel: 0 },
        ) {
            RecordObservations::triangular_route(leaf, route);
            return true;
        }
    }
    b.cols() > 1 && try_solve_columns::<F, UPPER>(choice, a, b)
}

/// [`try_solve_unscanned`] for a blocked solve. Only the packed rows follow a
/// block size below the order.
fn try_blocked_unscanned<F: FiniteField, const UPPER: bool>(
    choice: Routes,
    op: &str,
    a: &MatView<'_, F>,
    b: &mut MatViewMut<'_, F>,
    block_size: usize,
) -> bool {
    if F::zero_hint().is_some() {
        return false;
    }
    if block_size == 0 || a.rows() <= block_size {
        let solved = try_solve_unscanned::<F, UPPER>(choice, op, a, b);
        if solved {
            RecordObservations::trsm_panel_rows(block_size);
        }
        return solved;
    }
    #[cfg(not(verify_lean))]
    {
        let leaf = trsm_base_max_dim(choice, a, b.cols());
        let blocks = TriangularBlocks {
            leaf,
            panel: block_size,
        };
        if let Some(route) = try_packed::<F, UPPER>(choice, TriangularOp::Solve, a, b, blocks) {
            RecordObservations::trsm_panel_rows(block_size);
            RecordObservations::triangular_route(leaf, route);
            return true;
        }
    }
    false
}

/// [`try_solve_unscanned`] for a product with the entries `part` of `b`.
/// Returns the route taken at the direct order `leaf`.
fn try_multiply_unscanned<F: FiniteField, const UPPER: bool>(
    choice: Routes,
    a: &MatView<'_, F>,
    b: &mut MatViewMut<'_, F>,
    part: Part,
    leaf: usize,
) -> Option<TriangularRoute> {
    if F::zero_hint().is_some() {
        return None;
    }
    let columns = |b: &mut MatViewMut<'_, F>| {
        try_multiply_columns::<F, UPPER>(choice, a, b, part).then_some(TriangularRoute::BaseCase)
    };
    if b.cols() == 1 {
        if let Some(route) = columns(b) {
            return Some(route);
        }
    }
    #[cfg(not(verify_lean))]
    {
        let op = if matches!(part, Part::StrictLower) {
            TriangularOp::MultiplyUnitLower
        } else {
            TriangularOp::Multiply
        };
        if let Some(route) =
            try_packed::<F, UPPER>(choice, op, a, b, TriangularBlocks { leaf, panel: 0 })
        {
            return Some(route);
        }
    }
    #[cfg(verify_lean)]
    let _ = leaf;
    if b.cols() > 1 {
        columns(b)
    } else {
        None
    }
}

/// `dst[row] -= a[k, i] · src`. Each clone of a runtime element counts a
/// handle, so a runtime product takes one.
#[inline(always)]
fn subtract_multiple<F: FiniteField>(
    dst: &mut MatViewMut<'_, F>,
    row: usize,
    a: &MatView<'_, F>,
    (k, i): (usize, usize),
    src: &[F],
) {
    if F::zero_hint().is_some() {
        let aki = a.get(k, i);
        for (dst, x) in dst.row_slice_mut(row).iter_mut().zip(src) {
            *dst = dst.clone() - aki.clone() * x.clone();
        }
    } else {
        let aki = &a.row_slice(k)[i];
        for (dst, x) in dst.row_slice_mut(row).iter_mut().zip(src) {
            *dst -= &(aki.clone() * x);
        }
    }
}

/// Solves the upper-triangular system `A · X = B` in place, overwriting `b`
/// with `X` (`@/citation/DumasPernet2012` §2.1, alg. 2.1).
///
/// `a` is `m × m` and `b` is `m × n`. Cells strictly below the diagonal of
/// `a` are not read.
///
/// # Panics
///
/// * Panics if `a.rows() != a.cols()`.
/// * Panics if `a.rows() != b.rows()`.
/// * Panics on a zero diagonal element of `a` when `b` has at least one
///   column.
/// * Panics if operands it reads belong to different runtime fields, leaving
///   the destination's contents unspecified.
///
/// # Complexity
///
/// `O(m² · n)` field operations.
pub fn trsm_upper<F: FiniteField>(a: MatView<'_, F>, b: MatViewMut<'_, F>) {
    trsm_upper_dispatch(Routes::AUTOMATIC, a, b)
}

pub(crate) fn trsm_upper_dispatch<F: FiniteField>(
    choice: Routes,
    a: MatView<'_, F>,
    mut b: MatViewMut<'_, F>,
) {
    if try_solve_unscanned::<F, true>(choice, "trsm_upper", &a, &mut b) {
        return;
    }
    Part::Upper.with_rhs(a, b, Part::Full, |a, b| {
        super::ple::EliminationWorkspace::<F>::with(|_, u| {
            trsm_upper_with_policy::<F, RecordObservations>(choice, a, b, Some(u))
        });
    });
}

pub(super) fn trsm_upper_with_policy<F: FiniteField, O: ObservationPolicy>(
    choice: Routes,
    a: MatView<'_, F>,
    b: MatViewMut<'_, F>,
    updates: Option<&mut UpdateWorkspace<'_, F>>,
) {
    assert_eq!(
        a.rows(),
        a.cols(),
        "trsm_upper: A must be square ({}×{})",
        a.rows(),
        a.cols()
    );
    assert_eq!(
        a.rows(),
        b.rows(),
        "trsm_upper: A.rows ({}) must equal B.rows ({})",
        a.rows(),
        b.rows()
    );
    let base_case_max_dim = trsm_base_max_dim(choice, &a, b.cols());
    let route = triangular_route_resolved(base_case_max_dim, a.rows());
    trsm_upper_inner::<F, O>(choice, a, b, base_case_max_dim, updates);
    O::triangular_route(base_case_max_dim, route);
}

/// Solves the lower-triangular system `A · X = B` in place, overwriting `b`
/// with `X` (`@/citation/DumasPernet2012` §2.1, alg. 2.1).
///
/// `a` is `m × m` and `b` is `m × n`. Cells strictly above the diagonal of
/// `a` are not read.
///
/// # Panics
///
/// * Panics if `a.rows() != a.cols()`.
/// * Panics if `a.rows() != b.rows()`.
/// * Panics on a zero diagonal element of `a` when `b` has at least one
///   column.
/// * Panics if operands it reads belong to different runtime fields, leaving
///   the destination's contents unspecified.
///
/// # Complexity
///
/// `O(m² · n)` field operations.
pub fn trsm_lower<F: FiniteField>(a: MatView<'_, F>, b: MatViewMut<'_, F>) {
    trsm_lower_dispatch(Routes::AUTOMATIC, a, b)
}

pub(crate) fn trsm_lower_dispatch<F: FiniteField>(
    choice: Routes,
    a: MatView<'_, F>,
    mut b: MatViewMut<'_, F>,
) {
    if try_solve_unscanned::<F, false>(choice, "trsm_lower", &a, &mut b) {
        return;
    }
    Part::Lower.with_rhs(a, b, Part::Full, |a, b| {
        super::ple::EliminationWorkspace::<F>::with(|_, u| {
            trsm_lower_with_policy::<F, RecordObservations>(choice, a, b, Some(u))
        });
    });
}

pub(super) fn trsm_lower_with_policy<F: FiniteField, O: ObservationPolicy>(
    choice: Routes,
    a: MatView<'_, F>,
    b: MatViewMut<'_, F>,
    updates: Option<&mut UpdateWorkspace<'_, F>>,
) {
    trsm_lower_with_product::<F, O>(choice, a, b, SchurProduct::Fused, updates, UnitDiag::Stored);
}

pub(super) fn trsm_lower_with_product<F: FiniteField, O: ObservationPolicy>(
    choice: Routes,
    a: MatView<'_, F>,
    b: MatViewMut<'_, F>,
    product: SchurProduct,
    updates: Option<&mut UpdateWorkspace<'_, F>>,
    diagonal: UnitDiag,
) {
    assert_eq!(
        a.rows(),
        a.cols(),
        "trsm_lower: A must be square ({}×{})",
        a.rows(),
        a.cols()
    );
    assert_eq!(
        a.rows(),
        b.rows(),
        "trsm_lower: A.rows ({}) must equal B.rows ({})",
        a.rows(),
        b.rows()
    );
    let base_case_max_dim = trsm_base_max_dim(choice, &a, b.cols());
    let route = triangular_route_resolved(base_case_max_dim, a.rows());
    trsm_lower_inner::<F, O>(
        choice,
        a,
        b,
        base_case_max_dim,
        product,
        updates,
        diagonal,
        None,
    );
    O::triangular_route(base_case_max_dim, route);
}

/// Solves an implicit unit-lower system on an unpermuted identity.
pub(super) fn trsm_lower_identity<F: FiniteField>(
    choice: Routes,
    a: MatView<'_, F>,
    b: MatViewMut<'_, F>,
    updates: &mut UpdateWorkspace<'_, F>,
) {
    let n = a.rows();
    let panel = panel_rows(choice);
    let lanes = a.row_slice(0)[0]
        .gemm_capability_for(choice, n, n, n)
        .lane_width
        .clamp(1, panel);
    let base = trsm_base_max_dim(choice, &a, n);
    trsm_lower_inner::<F, RecordObservations>(
        choice,
        a,
        b,
        base,
        SchurProduct::Fused,
        Some(updates),
        UnitDiag::Implicit,
        Some(panel / lanes * lanes),
    );
    RecordObservations::triangular_route(base, triangular_route_resolved(base, n));
}

/// [`trsm_upper`] as a row-panel blocked solve (`@/citation/Higham2002`
/// §14.1): `a` is tiled into panels of `block_size` rows, processed last to
/// first; each diagonal block is solved recursively and the rows above it
/// are updated by one GEMM.
///
/// `block_size == 0` or `block_size >= m` runs the recursive solve.
/// [`FieldMatrix::solve_batch`] passes [`TRSM_BLOCKED_PANEL_SIZE`].
///
/// # Panics
///
/// Panics under the conditions of [`trsm_upper`].
///
/// # Complexity
///
/// `O(m² · n)` field operations.
pub fn trsm_upper_blocked<F: FiniteField>(
    a: MatView<'_, F>,
    b: MatViewMut<'_, F>,
    block_size: usize,
) {
    trsm_upper_blocked_dispatch(Routes::AUTOMATIC, a, b, block_size)
}

pub(crate) fn trsm_upper_blocked_dispatch<F: FiniteField>(
    choice: Routes,
    a: MatView<'_, F>,
    mut b: MatViewMut<'_, F>,
    block_size: usize,
) {
    if try_blocked_unscanned::<F, true>(choice, "trsm_upper", &a, &mut b, block_size) {
        return;
    }
    Part::Upper.with_rhs(a, b, Part::Full, |a, b| {
        super::ple::EliminationWorkspace::<F>::with(|_, u| {
            trsm_upper_blocked_with_policy::<F, RecordObservations>(
                choice,
                a,
                b,
                block_size,
                Some(u),
            );
        });
    });
}

pub(super) fn trsm_upper_blocked_with_policy<F: FiniteField, O: ObservationPolicy>(
    choice: Routes,
    a: MatView<'_, F>,
    b: MatViewMut<'_, F>,
    block_size: usize,
    updates: Option<&mut UpdateWorkspace<'_, F>>,
) {
    assert_eq!(
        a.rows(),
        a.cols(),
        "trsm_upper_blocked: A must be square ({}×{})",
        a.rows(),
        a.cols()
    );
    assert_eq!(
        a.rows(),
        b.rows(),
        "trsm_upper_blocked: A.rows ({}) must equal B.rows ({})",
        a.rows(),
        b.rows()
    );
    let base_case_max_dim = trsm_base_max_dim(choice, &a, b.cols());
    let route = triangular_route_resolved(base_case_max_dim, a.rows());
    trsm_upper_blocked_inner::<F, O>(choice, a, b, block_size, base_case_max_dim, updates);
    O::trsm_panel_rows(block_size);
    O::triangular_route(base_case_max_dim, route);
}

/// [`trsm_lower`] as a row-panel blocked solve (`@/citation/Higham2002`
/// §14.1): the mirror of [`trsm_upper_blocked`], processing the panels first
/// to last and updating the rows below each.
///
/// # Panics
///
/// Panics under the conditions of [`trsm_lower`].
///
/// # Complexity
///
/// `O(m² · n)` field operations.
pub fn trsm_lower_blocked<F: FiniteField>(
    a: MatView<'_, F>,
    b: MatViewMut<'_, F>,
    block_size: usize,
) {
    trsm_lower_blocked_dispatch(Routes::AUTOMATIC, a, b, block_size)
}

pub(crate) fn trsm_lower_blocked_dispatch<F: FiniteField>(
    choice: Routes,
    a: MatView<'_, F>,
    mut b: MatViewMut<'_, F>,
    block_size: usize,
) {
    if try_blocked_unscanned::<F, false>(choice, "trsm_lower", &a, &mut b, block_size) {
        return;
    }
    Part::Lower.with_rhs(a, b, Part::Full, |a, b| {
        super::ple::EliminationWorkspace::<F>::with(|_, u| {
            trsm_lower_blocked_with_policy::<F, RecordObservations>(
                choice,
                a,
                b,
                block_size,
                Some(u),
                UnitDiag::Stored,
            );
        });
    });
}

pub(super) fn trsm_lower_blocked_with_policy<F: FiniteField, O: ObservationPolicy>(
    choice: Routes,
    a: MatView<'_, F>,
    b: MatViewMut<'_, F>,
    block_size: usize,
    updates: Option<&mut UpdateWorkspace<'_, F>>,
    diagonal: UnitDiag,
) {
    assert_eq!(
        a.rows(),
        a.cols(),
        "trsm_lower_blocked: A must be square ({}×{})",
        a.rows(),
        a.cols()
    );
    assert_eq!(
        a.rows(),
        b.rows(),
        "trsm_lower_blocked: A.rows ({}) must equal B.rows ({})",
        a.rows(),
        b.rows()
    );
    let base_case_max_dim = trsm_base_max_dim(choice, &a, b.cols());
    let route = triangular_route_resolved(base_case_max_dim, a.rows());
    trsm_lower_blocked_inner::<F, O>(
        choice,
        a,
        b,
        block_size,
        base_case_max_dim,
        updates,
        diagonal,
    );
    O::trsm_panel_rows(block_size);
    O::triangular_route(base_case_max_dim, route);
}

/// Multiplies `B ← A · B` in place for upper-triangular `A`
/// (`@/citation/DumasPernet2012` §2.1, alg. 2.2).
///
/// `a` is `m × m` and `b` is `m × n`. Cells strictly below the diagonal of
/// `a` are not read.
///
/// # Panics
///
/// * Panics if `a.rows() != a.cols()`.
/// * Panics if `a.rows() != b.rows()`.
/// * Panics if operands it reads belong to different runtime fields, leaving
///   the destination's contents unspecified.
///
/// # Complexity
///
/// `O(m² · n)` field operations.
pub fn trmm_upper<F: FiniteField>(a: MatView<'_, F>, b: MatViewMut<'_, F>) {
    trmm_upper_dispatch(Routes::AUTOMATIC, a, b)
}

pub(crate) fn trmm_upper_dispatch<F: FiniteField>(
    choice: Routes,
    a: MatView<'_, F>,
    mut b: MatViewMut<'_, F>,
) {
    assert_eq!(
        a.rows(),
        a.cols(),
        "trmm_upper: A must be square ({}×{})",
        a.rows(),
        a.cols()
    );
    assert_eq!(
        a.rows(),
        b.rows(),
        "trmm_upper: A.rows ({}) must equal B.rows ({})",
        a.rows(),
        b.rows()
    );
    let base_case_max_dim = leaf_max_dim(choice);
    let unscanned =
        try_multiply_unscanned::<F, true>(choice, &a, &mut b, Part::Full, base_case_max_dim);
    let route = unscanned.unwrap_or_else(|| {
        let route = triangular_route_resolved(base_case_max_dim, a.rows());
        Part::Upper.with_rhs(a, b, Part::Full, |a, b| {
            super::ple::EliminationWorkspace::<F>::with(|_, u| {
                trmm_upper_inner(choice, a, b, base_case_max_dim, Some(u))
            });
        });
        route
    });
    RecordObservations::triangular_route(base_case_max_dim, route);
}

/// Multiplies `B ← A · B` in place for lower-triangular `A`
/// (`@/citation/DumasPernet2012` §2.1, alg. 2.2).
///
/// `a` is `m × m` and `b` is `m × n`. Cells strictly above the diagonal of
/// `a` are not read.
///
/// # Panics
///
/// * Panics if `a.rows() != a.cols()`.
/// * Panics if `a.rows() != b.rows()`.
/// * Panics if operands it reads belong to different runtime fields, leaving
///   the destination's contents unspecified.
///
/// # Complexity
///
/// `O(m² · n)` field operations.
pub fn trmm_lower<F: FiniteField>(a: MatView<'_, F>, b: MatViewMut<'_, F>) {
    trmm_lower_dispatch(Routes::AUTOMATIC, a, b)
}

pub(crate) fn trmm_lower_dispatch<F: FiniteField>(
    choice: Routes,
    a: MatView<'_, F>,
    mut b: MatViewMut<'_, F>,
) {
    assert_eq!(
        a.rows(),
        a.cols(),
        "trmm_lower: A must be square ({}×{})",
        a.rows(),
        a.cols()
    );
    assert_eq!(
        a.rows(),
        b.rows(),
        "trmm_lower: A.rows ({}) must equal B.rows ({})",
        a.rows(),
        b.rows()
    );
    let base_case_max_dim = leaf_max_dim(choice);
    let unscanned =
        try_multiply_unscanned::<F, false>(choice, &a, &mut b, Part::Full, base_case_max_dim);
    let route = unscanned.unwrap_or_else(|| {
        let route = triangular_route_resolved(base_case_max_dim, a.rows());
        Part::Lower.with_rhs(a, b, Part::Full, |a, b| {
            super::ple::EliminationWorkspace::<F>::with(|_, u| {
                trmm_lower_inner(choice, a, b, base_case_max_dim, u)
            });
        });
        route
    });
    RecordObservations::triangular_route(base_case_max_dim, route);
}

/// Inverts an upper-triangular matrix in place
/// (`@/citation/DumasPernet2012` §2.1, alg. 2.3). Cells strictly below the
/// diagonal are not touched.
///
/// # Panics
///
/// * Panics if `a.rows() != a.cols()`.
/// * Panics on a zero diagonal element of `a`.
/// * Panics if operands it reads belong to different runtime fields, leaving
///   the destination's contents unspecified.
///
/// # Complexity
///
/// `O(m³)` field operations.
pub fn trtri_upper<F: FiniteField>(a: MatViewMut<'_, F>) {
    trtri_upper_dispatch(Routes::AUTOMATIC, a)
}

pub(crate) fn trtri_upper_dispatch<F: FiniteField>(choice: Routes, mut a: MatViewMut<'_, F>) {
    Part::Upper.resolve(&mut a);
    super::ple::EliminationWorkspace::<F>::with(|w, u| {
        trtri_upper_with_scratch(choice, a, &mut w.block, Some(u))
    });
}

pub(super) fn trtri_upper_with_scratch<F: FiniteField>(
    choice: Routes,
    a: MatViewMut<'_, F>,
    scratch: &mut FieldMatrix<F>,
    updates: Option<&mut UpdateWorkspace<'_, F>>,
) {
    assert_eq!(
        a.rows(),
        a.cols(),
        "trtri_upper: A must be square ({}×{})",
        a.rows(),
        a.cols()
    );
    let base_case_max_dim = leaf_max_dim(choice);
    let route = triangular_route_resolved(base_case_max_dim, a.rows());
    trtri_upper_inner(choice, a, base_case_max_dim, scratch, updates);
    RecordObservations::triangular_route(base_case_max_dim, route);
}

/// Inverts a lower-triangular matrix in place
/// (`@/citation/DumasPernet2012` §2.1, alg. 2.3). Cells strictly above the
/// diagonal are not touched.
///
/// # Panics
///
/// * Panics if `a.rows() != a.cols()`.
/// * Panics on a zero diagonal element of `a`.
/// * Panics if operands it reads belong to different runtime fields, leaving
///   the destination's contents unspecified.
///
/// # Complexity
///
/// `O(m³)` field operations.
pub fn trtri_lower<F: FiniteField>(a: MatViewMut<'_, F>) {
    trtri_lower_dispatch(Routes::AUTOMATIC, a)
}

pub(crate) fn trtri_lower_dispatch<F: FiniteField>(choice: Routes, mut a: MatViewMut<'_, F>) {
    Part::Lower.resolve(&mut a);
    super::ple::EliminationWorkspace::<F>::with(|w, u| {
        trtri_lower_with_scratch(choice, a, &mut w.block, Some(u))
    });
}

pub(super) fn trtri_lower_with_scratch<F: FiniteField>(
    choice: Routes,
    a: MatViewMut<'_, F>,
    scratch: &mut FieldMatrix<F>,
    updates: Option<&mut UpdateWorkspace<'_, F>>,
) {
    assert_eq!(
        a.rows(),
        a.cols(),
        "trtri_lower: A must be square ({}×{})",
        a.rows(),
        a.cols()
    );
    let base_case_max_dim = leaf_max_dim(choice);
    let route = triangular_route_resolved(base_case_max_dim, a.rows());
    trtri_lower_inner(choice, a, base_case_max_dim, scratch, updates);
    RecordObservations::triangular_route(base_case_max_dim, route);
}

/// In-place product `U · L` of an upper-triangular `U` with a unit
/// lower-triangular `L` (`@/citation/DumasPernet2012` §2.1, alg. 2.4),
/// written over the `l` view.
///
/// `l` holds the strictly lower part of `L`: its diagonal is implicitly `1`
/// and is not read, and its strictly upper cells must be zero. Cells strictly
/// below the diagonal of `u` are not read.
///
/// # Panics
///
/// * Panics if `l.rows() != l.cols()`, `u.rows() != u.cols()`, or
///   `l.rows() != u.rows()`.
/// * Panics if operands it reads belong to different runtime fields, leaving
///   the destination's contents unspecified.
///
/// # Complexity
///
/// `O(m³)` field operations.
///
/// # Examples
///
/// ```
/// use gf2_core::field::matrix::{gemm, FieldMatrix};
/// use gf2_core::field::triangular::trtrm;
/// use gf2_core::gfp::Fp;
///
/// // L = [[1, 0], [4, 1]]  (unit lower; the diagonal is implicit so we
/// // store 0 in the cell — trtrm will not read it).
/// let mut l_compressed = FieldMatrix::<Fp<7>>::zeros(2, 2);
/// l_compressed.set(1, 0, Fp::<7>::new(4));
/// // U = [[2, 3], [0, 5]].
/// let mut u = FieldMatrix::<Fp<7>>::zeros(2, 2);
/// u.set(0, 0, Fp::<7>::new(2));
/// u.set(0, 1, Fp::<7>::new(3));
/// u.set(1, 1, Fp::<7>::new(5));
///
/// // Compute U · L the slow way for the cross-check.
/// let l_dense = {
///     let mut m = FieldMatrix::<Fp<7>>::identity(2);
///     m.set(1, 0, Fp::<7>::new(4));
///     m
/// };
/// let expected = gemm(&u, &l_dense);
///
/// trtrm(l_compressed.submat_mut(.., ..), u.submat(.., ..));
/// assert_eq!(l_compressed, expected);
/// ```
pub fn trtrm<F: FiniteField>(l: MatViewMut<'_, F>, u: MatView<'_, F>) {
    trtrm_dispatch(Routes::AUTOMATIC, l, u)
}

pub(crate) fn trtrm_dispatch<F: FiniteField>(
    choice: Routes,
    mut l: MatViewMut<'_, F>,
    u: MatView<'_, F>,
) {
    let leaf = leaf_max_dim(choice);
    let route = try_multiply_unscanned::<F, true>(choice, &u, &mut l, Part::StrictLower, leaf);
    if let Some(route) = route {
        RecordObservations::triangular_route(leaf, route);
        return;
    }
    Part::Upper.with_rhs(u, l, Part::StrictLower, |u, l| {
        super::ple::EliminationWorkspace::<F>::with(|_, updates| {
            trtrm_with_workspace(choice, l, u, Some(updates))
        });
    });
}

pub(super) fn trtrm_with_workspace<F: FiniteField>(
    choice: Routes,
    l: MatViewMut<'_, F>,
    u: MatView<'_, F>,
    updates: Option<&mut UpdateWorkspace<'_, F>>,
) {
    assert_eq!(
        l.rows(),
        l.cols(),
        "trtrm: L must be square ({}×{})",
        l.rows(),
        l.cols()
    );
    assert_eq!(
        u.rows(),
        u.cols(),
        "trtrm: U must be square ({}×{})",
        u.rows(),
        u.cols()
    );
    assert_eq!(
        l.rows(),
        u.rows(),
        "trtrm: L and U must have equal size ({} vs {})",
        l.rows(),
        u.rows()
    );
    let base_case_max_dim = leaf_max_dim(choice);
    let route = triangular_route_resolved(base_case_max_dim, l.rows());
    trtrm_inner(choice, l, u, base_case_max_dim, updates);
    RecordObservations::triangular_route(base_case_max_dim, route);
}

fn trsm_upper_inner<F: FiniteField, O: ObservationPolicy>(
    choice: Routes,
    a: MatView<'_, F>,
    b: MatViewMut<'_, F>,
    base_case_max_dim: usize,
    mut updates: Option<&mut UpdateWorkspace<'_, F>>,
) {
    let m = a.rows();
    let n = b.cols();
    if m == 0 || n == 0 {
        return;
    }
    if triangular_route_resolved(base_case_max_dim, m) == TriangularRoute::BaseCase {
        let mut b_mut = b;
        trsm_upper_base(choice, &a, &mut b_mut, updates.map(|u| &mut *u.fields));
        return;
    }
    let h = m / 2;
    let (mut b1_mut, mut b2_mut) = b.split_rows_mut(h);
    trsm_upper_inner::<F, O>(
        choice,
        a.submat(h..m, h..m),
        b2_mut.reborrow(),
        base_case_max_dim,
        updates.as_deref_mut(),
    );
    // B1 ← B1 − A12 · X2.
    {
        let a12 = a.submat(0..h, h..m);
        let b2 = b2_mut.as_view();
        gemm_sub_with_workspace::<F, O>(
            choice,
            &a12,
            &b2,
            b1_mut.reborrow(),
            updates.as_deref_mut(),
        );
    }
    trsm_upper_inner::<F, O>(
        choice,
        a.submat(0..h, 0..h),
        b1_mut,
        base_case_max_dim,
        updates,
    );
}

fn trsm_upper_base<F: FiniteField>(
    choice: Routes,
    a: &MatView<'_, F>,
    b: &mut MatViewMut<'_, F>,
    scratch: Option<&mut WorkspacePart>,
) {
    #[cfg(not(verify_lean))]
    if super::panel_gemm::with_lent_fields::<F, _>(scratch, |part| {
        F::try_triangular_leaf::<true>(choice, a, b, part, UnitDiag::Stored)
    }) {
        return;
    }
    #[cfg(verify_lean)]
    let _ = (choice, scratch);
    trsm_upper_cells(a, b);
}

/// The per-cell back substitution of [`trsm_upper_base`]. Out of line, so its
/// register allocation is independent of the leaf hook's dispatch.
#[inline(never)]
fn trsm_upper_cells<F: FiniteField>(a: &MatView<'_, F>, b: &mut MatViewMut<'_, F>) {
    let m = a.rows();
    for i in (0..m).rev() {
        let pivot = a.get(i, i);
        let inv = pivot.inv().unwrap_or_else(|| {
            panic!(
                "trsm_upper: zero pivot at A[{}, {}] = 0 — matrix is singular",
                i, i
            )
        });
        scale_slice(b.row_slice_mut(i), &inv);
        let (mut above, solved) = b.reborrow().split_rows_mut(i);
        let src = solved.as_view();
        let src = src.row_slice(0);
        for k in 0..i {
            subtract_multiple(&mut above, k, a, (k, i), src);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn trsm_lower_inner<F: FiniteField, O: ObservationPolicy>(
    choice: Routes,
    a: MatView<'_, F>,
    b: MatViewMut<'_, F>,
    base_case_max_dim: usize,
    product: SchurProduct,
    mut updates: Option<&mut UpdateWorkspace<'_, F>>,
    diagonal: UnitDiag,
    identity_group_cols: Option<usize>,
) {
    let m = a.rows();
    let n = b.cols();
    if m == 0 || n == 0 {
        return;
    }
    if triangular_route_resolved(base_case_max_dim, m) == TriangularRoute::BaseCase {
        let mut b_mut = b;
        trsm_lower_base(
            choice,
            &a,
            &mut b_mut,
            updates.map(|u| &mut *u.fields),
            diagonal,
        );
        return;
    }
    // On identity RHS, columns in later groups are zero throughout the top
    // rows. The RHS view ends at the last column of the current row interval.
    let (h, active_cols) = match identity_group_cols {
        Some(group) if m > group => {
            let h = (m.div_ceil(group) / 2) * group;
            (h, n - m + h)
        }
        _ => (m / 2, n),
    };
    let (mut b1_mut, mut b2_mut) = b.split_rows_mut(h);
    let mut b1_mut = b1_mut.submat_mut(.., ..active_cols);
    trsm_lower_inner::<F, O>(
        choice,
        a.submat(0..h, 0..h),
        b1_mut.reborrow(),
        base_case_max_dim,
        product,
        updates.as_deref_mut(),
        diagonal,
        identity_group_cols,
    );
    // B2 ← B2 − A21 · X1.
    {
        let a21 = a.submat(h..m, 0..h);
        let b1 = b1_mut.as_view();
        product.subtract::<F, O>(
            choice,
            &a21,
            &b1,
            b2_mut.submat_mut(.., ..active_cols),
            updates.as_deref_mut(),
        );
    }
    trsm_lower_inner::<F, O>(
        choice,
        a.submat(h..m, h..m),
        b2_mut,
        base_case_max_dim,
        product,
        updates,
        diagonal,
        identity_group_cols,
    );
}

pub(super) fn trsm_lower_base<F: FiniteField>(
    choice: Routes,
    a: &MatView<'_, F>,
    b: &mut MatViewMut<'_, F>,
    scratch: Option<&mut WorkspacePart>,
    diagonal: UnitDiag,
) {
    #[cfg(not(verify_lean))]
    if super::panel_gemm::with_lent_fields::<F, _>(scratch, |part| {
        F::try_triangular_leaf::<false>(choice, a, b, part, diagonal)
    }) {
        return;
    }
    #[cfg(verify_lean)]
    let _ = (choice, scratch);
    let m = a.rows();
    for i in 0..m {
        let mut runtime_unit = None;
        if diagonal == UnitDiag::Stored {
            let fixed;
            let pivot = if F::zero_hint().is_some() {
                fixed = a.get(i, i);
                &fixed
            } else {
                &a.row_slice(i)[i]
            };
            if !pivot.is_one() {
                let inv = pivot.inv().unwrap_or_else(|| {
                    panic!(
                        "trsm_lower: zero pivot at A[{}, {}] = 0 — matrix is singular",
                        i, i
                    )
                });
                scale_slice(b.row_slice_mut(i), &inv);
            } else if F::zero_hint().is_none() {
                runtime_unit = Some(&a.row_slice(i)[i]);
            }
        }
        let (solved, mut below) = b.reborrow().split_rows_mut(i + 1);
        let src = solved.as_view();
        let src = src.row_slice(i);
        if let Some(pivot) = runtime_unit {
            // Scaling would have checked the row against the pivot's field.
            // From order two on, `subtract_multiple` meets every entry of the
            // row with an entry of column 0 of `a`: row 0 as a factor, and a
            // later row as the minuend of a product with row 0. A carrier with
            // handles compares fields there even for zeros, as `shares_handle`
            // requires, so the row lies in one field and its first entry
            // settles the pivot. Other carriers promise no such comparison.
            match src {
                [x, rest @ ..] if (m > 1 || rest.is_empty()) && pivot.shares_handle(x) => {}
                _ => assert_one_field(pivot, src),
            }
        }
        for k in (i + 1)..m {
            subtract_multiple(&mut below, k - i - 1, a, (k, i), src);
        }
    }
}

fn trsm_upper_blocked_inner<F: FiniteField, O: ObservationPolicy>(
    choice: Routes,
    a: MatView<'_, F>,
    mut b: MatViewMut<'_, F>,
    block_size: usize,
    base_case_max_dim: usize,
    mut updates: Option<&mut UpdateWorkspace<'_, F>>,
) {
    let m = a.rows();
    let n = b.cols();
    if m == 0 || n == 0 {
        return;
    }
    if block_size == 0 || m <= block_size {
        trsm_upper_inner::<F, O>(choice, a, b, base_case_max_dim, updates);
        return;
    }
    let bs = block_size;
    let num_blocks = m.div_ceil(bs);
    for k in (0..num_blocks).rev() {
        let row_start = k * bs;
        let row_end = m.min((k + 1) * bs);
        let bs_k = row_end - row_start;
        let (mut b_top, mut b_bot) = b.reborrow().split_rows_mut(row_start);
        trsm_upper_inner::<F, O>(
            choice,
            a.submat(row_start..row_end, row_start..row_end),
            b_bot.submat_mut(0..bs_k, ..),
            base_case_max_dim,
            updates.as_deref_mut(),
        );
        // B_top -= A[0..row_start, row_start..row_end] · X_panel.
        if row_start > 0 {
            let a_off = a.submat(0..row_start, row_start..row_end);
            let x_panel = b_bot.submat(0..bs_k, ..);
            gemm_sub_with_workspace::<F, O>(
                choice,
                &a_off,
                &x_panel,
                b_top.reborrow(),
                updates.as_deref_mut(),
            );
        }
    }
}

fn trsm_lower_blocked_inner<F: FiniteField, O: ObservationPolicy>(
    choice: Routes,
    a: MatView<'_, F>,
    mut b: MatViewMut<'_, F>,
    block_size: usize,
    base_case_max_dim: usize,
    mut updates: Option<&mut UpdateWorkspace<'_, F>>,
    diagonal: UnitDiag,
) {
    let m = a.rows();
    let n = b.cols();
    if m == 0 || n == 0 {
        return;
    }
    if block_size == 0 || m <= block_size {
        trsm_lower_inner::<F, O>(
            choice,
            a,
            b,
            base_case_max_dim,
            SchurProduct::Fused,
            updates,
            diagonal,
            None,
        );
        return;
    }
    let bs = block_size;
    let num_blocks = m.div_ceil(bs);
    for k in 0..num_blocks {
        let row_start = k * bs;
        let row_end = m.min((k + 1) * bs);
        let (mut b_top, mut b_bot) = b.reborrow().split_rows_mut(row_end);
        trsm_lower_inner::<F, O>(
            choice,
            a.submat(row_start..row_end, row_start..row_end),
            b_top.submat_mut(row_start..row_end, ..),
            base_case_max_dim,
            SchurProduct::Fused,
            updates.as_deref_mut(),
            diagonal,
            None,
        );
        // B_bot -= A[row_end..m, row_start..row_end] · X_panel.
        if row_end < m {
            let a_off = a.submat(row_end..m, row_start..row_end);
            let x_panel = b_top.submat(row_start..row_end, ..);
            gemm_sub_with_workspace::<F, O>(
                choice,
                &a_off,
                &x_panel,
                b_bot.reborrow(),
                updates.as_deref_mut(),
            );
        }
    }
}

fn trmm_upper_inner<F: FiniteField>(
    choice: Routes,
    a: MatView<'_, F>,
    b: MatViewMut<'_, F>,
    base_case_max_dim: usize,
    mut updates: Option<&mut UpdateWorkspace<'_, F>>,
) {
    let m = a.rows();
    let n = b.cols();
    if m == 0 || n == 0 {
        return;
    }
    if triangular_route_resolved(base_case_max_dim, m) == TriangularRoute::BaseCase {
        let mut b_mut = b;
        trmm_upper_base(&a, &mut b_mut);
        return;
    }
    let h = m / 2;
    // B2 stays unmodified until the final recursion, so the fold reads its
    // original value.
    let (mut b1_mut, b2_mut) = b.split_rows_mut(h);
    trmm_upper_inner(
        choice,
        a.submat(0..h, 0..h),
        b1_mut.reborrow(),
        base_case_max_dim,
        updates.as_deref_mut(),
    );
    // B1 ← B1 + A12 · B2.
    {
        let a12 = a.submat(0..h, h..m);
        let b2 = b2_mut.as_view();
        let one = a.get(0, 0).one_like();
        gemm_axpy_with_workspace::<F, RecordObservations>(
            choice,
            one.clone(),
            &a12,
            &b2,
            one,
            b1_mut.reborrow(),
            updates.as_deref_mut(),
        );
    }
    trmm_upper_inner(
        choice,
        a.submat(h..m, h..m),
        b2_mut,
        base_case_max_dim,
        updates,
    );
}

fn trmm_upper_base<F: FiniteField>(a: &MatView<'_, F>, b: &mut MatViewMut<'_, F>) {
    let m = a.rows();
    let n = b.cols();
    if m == 0 {
        return;
    }
    // For upper triangular A and B ← A·B in place: row i depends on
    // rows ≥ i, so rows must be processed top-down. For each (i, j) we
    // accumulate ∑_{k=i}^{m-1} A[i,k]·B[k,j] in a scalar, then write.
    let zero: F = a.get(0, 0).zero_like();
    for i in 0..m {
        for j in 0..n {
            let mut acc = zero.clone();
            for k in i..m {
                acc += a.get(i, k) * b.get(k, j);
            }
            b.set(i, j, acc);
        }
    }
}

fn trmm_lower_inner<F: FiniteField>(
    choice: Routes,
    a: MatView<'_, F>,
    b: MatViewMut<'_, F>,
    base_case_max_dim: usize,
    updates: &mut UpdateWorkspace<'_, F>,
) {
    let m = a.rows();
    let n = b.cols();
    if m == 0 || n == 0 {
        return;
    }
    if triangular_route_resolved(base_case_max_dim, m) == TriangularRoute::BaseCase {
        let mut b_mut = b;
        trmm_lower_base(&a, &mut b_mut);
        return;
    }
    let h = m / 2;
    // B1 stays unmodified until the final recursion, so the fold reads its
    // original value.
    let (b1_mut, mut b2_mut) = b.split_rows_mut(h);
    trmm_lower_inner(
        choice,
        a.submat(h..m, h..m),
        b2_mut.reborrow(),
        base_case_max_dim,
        updates,
    );
    // B2 ← B2 + A21 · B1.
    {
        let a21 = a.submat(h..m, 0..h);
        let b1 = b1_mut.as_view();
        let one = a.get(0, 0).one_like();
        gemm_axpy_with_workspace::<F, RecordObservations>(
            choice,
            one.clone(),
            &a21,
            &b1,
            one,
            b2_mut.reborrow(),
            Some(updates),
        );
    }
    trmm_lower_inner(
        choice,
        a.submat(0..h, 0..h),
        b1_mut,
        base_case_max_dim,
        updates,
    );
}

fn trmm_lower_base<F: FiniteField>(a: &MatView<'_, F>, b: &mut MatViewMut<'_, F>) {
    let m = a.rows();
    let n = b.cols();
    if m == 0 {
        return;
    }
    // Lower triangular A: row i depends on rows ≤ i, so process rows
    // bottom-up to keep in-place semantics correct.
    let zero: F = a.get(0, 0).zero_like();
    for i in (0..m).rev() {
        for j in 0..n {
            let mut acc = zero.clone();
            for k in 0..=i {
                acc += a.get(i, k) * b.get(k, j);
            }
            b.set(i, j, acc);
        }
    }
}

// The two diagonal blocks retain arbitrary data outside their triangles.
// Present zeros to both GEMM's panel gather and its scalar fallback.
struct Triangle<'a, F, const UPPER: bool>(MatView<'a, F>, &'a F);

impl<F: FiniteField, const UPPER: bool> MatrixLike<F> for Triangle<'_, F, UPPER> {
    type Owned = FieldMatrix<F>;

    fn rows(&self) -> usize {
        self.0.rows()
    }

    fn cols(&self) -> usize {
        self.0.cols()
    }

    #[inline]
    fn get(&self, row: usize, col: usize) -> F {
        let active = if UPPER { row <= col } else { row >= col };
        if active {
            self.0.get(row, col)
        } else {
            assert!(row < self.rows() && col < self.cols());
            self.1.clone()
        }
    }

    fn transpose(&self) -> Self::Owned {
        let mut out = FieldMatrix::empty_scratch();
        out.transpose_from(Routes::AUTOMATIC, self);
        out
    }
}

fn trtri_upper_inner<F: FiniteField>(
    choice: Routes,
    a: MatViewMut<'_, F>,
    base_case_max_dim: usize,
    scratch: &mut FieldMatrix<F>,
    mut updates: Option<&mut UpdateWorkspace<'_, F>>,
) {
    let m = a.rows();
    if m == 0 {
        return;
    }
    if triangular_route_resolved(base_case_max_dim, m) == TriangularRoute::BaseCase {
        let mut a_mut = a;
        trtri_upper_base(&mut a_mut, scratch);
        return;
    }
    let h = m / 2;
    // Split A horizontally at row h. `top` holds rows 0..h (containing
    // A11 in the left h columns and A12 in the right m-h columns).
    // `bot` holds rows h..m (containing A22 in the right m-h columns).
    let (mut top, mut bot) = a.split_rows_mut(h);
    trtri_upper_inner(
        choice,
        top.submat_mut(0..h, 0..h),
        base_case_max_dim,
        scratch,
        updates.as_deref_mut(),
    );
    trtri_upper_inner(
        choice,
        bot.submat_mut(0..(m - h), h..m),
        base_case_max_dim,
        scratch,
        updates.as_deref_mut(),
    );
    // A12 ← −A11⁻¹ · A12 · A22⁻¹, through one `h × (m − h)` scratch for the
    // intermediate `A11⁻¹ · A12`.
    let zero = top.as_view().row_slice(0)[0].zero_like();
    scratch.refill(h, m - h, zero.clone());
    {
        let a11_inv = Triangle::<_, true>(top.submat(0..h, 0..h), &zero);
        let a12_old = top.submat(0..h, h..m);
        gemm_into_view_with_workspace(
            choice,
            &a11_inv,
            &a12_old,
            scratch.submat_mut(.., ..),
            updates.as_deref_mut(),
        );
    }
    {
        let a22_inv = Triangle::<_, true>(bot.submat(0..(m - h), h..m), &zero);
        let a12_dst = top.submat_mut(0..h, h..m);
        gemm_into_view_with_workspace(choice, &*scratch, &a22_inv, a12_dst, updates);
    }
    let mut a12_dst = top.submat_mut(0..h, h..m);
    for r in 0..h {
        for c in 0..(m - h) {
            let v = a12_dst.get(r, c);
            a12_dst.set(r, c, -v);
        }
    }
}

fn trtri_upper_base<F: FiniteField>(a: &mut MatViewMut<'_, F>, inv: &mut FieldMatrix<F>) {
    let m = a.rows();
    if m == 0 {
        return;
    }
    // For an upper triangular A:
    //   A⁻¹[i, i] = 1 / A[i, i]
    //   A⁻¹[i, j] = − (1 / A[i, i]) · ∑_{k=i+1}^{j} A[i, k] · A⁻¹[k, j]   (i < j)
    // computed from the last column back, so each row's dependencies are
    // already in `inv`. `a` is written only in the final pass.
    let zero: F = a.get(0, 0).zero_like();
    inv.refill(m, m, zero.clone());

    // Validate diagonals up front for a clear panic message.
    for i in 0..m {
        if a.get(i, i).is_zero() {
            panic!(
                "trtri_upper: zero pivot at A[{}, {}] = 0 — matrix is singular",
                i, i
            );
        }
    }
    for j in (0..m).rev() {
        let pivot_inv = a.get(j, j).inv().unwrap_or_else(|| {
            panic!(
                "trtri_upper: zero pivot at A[{}, {}] = 0 — matrix is singular",
                j, j
            )
        });
        inv.set(j, j, pivot_inv.clone());
        for i in (0..j).rev() {
            let mut acc = zero.clone();
            for k in (i + 1)..=j {
                acc += a.get(i, k) * inv.get(k, j);
            }
            let aii_inv = a.get(i, i).inv().unwrap_or_else(|| {
                panic!(
                    "trtri_upper: zero pivot at A[{}, {}] = 0 — matrix is singular",
                    i, i
                )
            });
            inv.set(i, j, -(aii_inv * acc));
        }
    }
    for r in 0..m {
        for c in r..m {
            a.set(r, c, inv.get(r, c));
        }
    }
}

fn trtri_lower_inner<F: FiniteField>(
    choice: Routes,
    a: MatViewMut<'_, F>,
    base_case_max_dim: usize,
    scratch: &mut FieldMatrix<F>,
    mut updates: Option<&mut UpdateWorkspace<'_, F>>,
) {
    let m = a.rows();
    if m == 0 {
        return;
    }
    if triangular_route_resolved(base_case_max_dim, m) == TriangularRoute::BaseCase {
        let mut a_mut = a;
        trtri_lower_base(&mut a_mut, scratch);
        return;
    }
    let h = m / 2;
    // Split A horizontally at row h. `top` holds rows 0..h (containing
    // A11 in the left h columns). `bot` holds rows h..m (containing
    // A21 in the left h columns and A22 in the right m-h columns).
    let (mut top, mut bot) = a.split_rows_mut(h);
    trtri_lower_inner(
        choice,
        top.submat_mut(0..h, 0..h),
        base_case_max_dim,
        scratch,
        updates.as_deref_mut(),
    );
    trtri_lower_inner(
        choice,
        bot.submat_mut(0..(m - h), h..m),
        base_case_max_dim,
        scratch,
        updates.as_deref_mut(),
    );
    // A21 ← −A22⁻¹ · A21 · A11⁻¹, through one `(m − h) × h` scratch for the
    // intermediate `A22⁻¹ · A21`.
    let zero = bot.as_view().row_slice(0)[0].zero_like();
    scratch.refill(m - h, h, zero.clone());
    {
        let a22_inv = Triangle::<_, false>(bot.submat(0..(m - h), h..m), &zero);
        let a21_old = bot.submat(0..(m - h), 0..h);
        gemm_into_view_with_workspace(
            choice,
            &a22_inv,
            &a21_old,
            scratch.submat_mut(.., ..),
            updates.as_deref_mut(),
        );
    }
    {
        let a11_inv = Triangle::<_, false>(top.submat(0..h, 0..h), &zero);
        let a21_dst = bot.submat_mut(0..(m - h), 0..h);
        gemm_into_view_with_workspace(choice, &*scratch, &a11_inv, a21_dst, updates);
    }
    let mut a21_dst = bot.submat_mut(0..(m - h), 0..h);
    for r in 0..(m - h) {
        for c in 0..h {
            let v = a21_dst.get(r, c);
            a21_dst.set(r, c, -v);
        }
    }
}

fn trtri_lower_base<F: FiniteField>(a: &mut MatViewMut<'_, F>, inv: &mut FieldMatrix<F>) {
    let m = a.rows();
    if m == 0 {
        return;
    }
    // `inv` stages the result; `a` is written only in the final pass.
    let zero: F = a.get(0, 0).zero_like();
    inv.refill(m, m, zero.clone());
    for i in 0..m {
        if a.get(i, i).is_zero() {
            panic!(
                "trtri_lower: zero pivot at A[{}, {}] = 0 — matrix is singular",
                i, i
            );
        }
    }
    // Lower triangular inverse: build from the top-left corner down.
    //   A⁻¹[i, i] = 1 / A[i, i]
    //   A⁻¹[i, j] = − (1 / A[i, i]) · ∑_{k=j}^{i-1} A[i, k] · A⁻¹[k, j]   (i > j)
    for j in 0..m {
        let pivot_inv = a.get(j, j).inv().unwrap_or_else(|| {
            panic!(
                "trtri_lower: zero pivot at A[{}, {}] = 0 — matrix is singular",
                j, j
            )
        });
        inv.set(j, j, pivot_inv);
        for i in (j + 1)..m {
            let mut acc = zero.clone();
            for k in j..i {
                acc += a.get(i, k) * inv.get(k, j);
            }
            let aii_inv = a.get(i, i).inv().unwrap_or_else(|| {
                panic!(
                    "trtri_lower: zero pivot at A[{}, {}] = 0 — matrix is singular",
                    i, i
                )
            });
            inv.set(i, j, -(aii_inv * acc));
        }
    }
    for r in 0..m {
        for c in 0..=r {
            a.set(r, c, inv.get(r, c));
        }
    }
}

/// Body of [`trtrm`]. With
///
/// ```text
///     U = [[U11, U12],   L = [[L11,   0],
///          [  0, U22]]        [L21, L22]]
/// ```
///
/// the blocks of `A = U · L` are
///
/// ```text
///     A11 = U11 · L11 + U12 · L21
///     A12 = U12 · L22
///     A21 = U22 · L21
///     A22 = U22 · L22
/// ```
///
/// written in the order `A12 → A11 → A21 → A22`, so each step reads only
/// intact cells of `L`. `A21` overwrites its own operand `L21` through
/// [`trmm_upper`].
fn trtrm_inner<F: FiniteField>(
    choice: Routes,
    l: MatViewMut<'_, F>,
    u: MatView<'_, F>,
    base_case_max_dim: usize,
    mut updates: Option<&mut UpdateWorkspace<'_, F>>,
) {
    let m = l.rows();
    if m == 0 {
        return;
    }
    if triangular_route_resolved(base_case_max_dim, m) == TriangularRoute::BaseCase {
        let mut l_mut = l;
        trtrm_base(&mut l_mut, &u);
        return;
    }
    let h = m / 2;
    // Split L horizontally at row h. `top` carries L11 (left h cols)
    // and the to-be-written A12 (right m-h cols). `bot` carries L21
    // (left h cols, future A21) and L22 / future A22 (right m-h cols).
    let (mut top, mut bot) = l.split_rows_mut(h);

    // A12 = U12 · L22 with the diagonal of `L22` implicit; β = 0 overwrites
    // the destination.
    {
        let u12 = u.submat(0..h, h..m);
        let l22_view = bot.submat(0..(m - h), h..m);
        let one: F = u.get(0, 0).one_like();
        let zero: F = u.get(0, 0).zero_like();
        gemm_axpy_into_view_diag(
            choice,
            UnitDiag::Stored,
            one,
            &u12,
            UnitDiag::Implicit,
            &l22_view,
            zero,
            top.submat_mut(0..h, h..m),
            updates.as_deref_mut(),
        );
    }

    // A11 = U11 · L11 + U12 · L21: recurse, then fold `U12 · L21` in. `L21`
    // (in `bot`) is still intact.
    trtrm_inner(
        choice,
        top.submat_mut(0..h, 0..h),
        u.submat(0..h, 0..h),
        base_case_max_dim,
        updates.as_deref_mut(),
    );
    {
        let u12 = u.submat(0..h, h..m);
        let l21_view = bot.submat(0..(m - h), 0..h);
        let one = u.get(0, 0).one_like();
        gemm_axpy_with_workspace::<F, RecordObservations>(
            choice,
            one.clone(),
            &u12,
            &l21_view,
            one,
            top.submat_mut(0..h, 0..h),
            updates.as_deref_mut(),
        );
    }

    // A21 = U22 · L21 in place; `trmm_upper` reads only the upper triangle
    // of `U22`.
    trmm_upper_inner(
        choice,
        u.submat(h..m, h..m),
        bot.submat_mut(0..(m - h), 0..h),
        base_case_max_dim,
        updates.as_deref_mut(),
    );

    // A22 = U22 · L22; `L22` is still intact.
    trtrm_inner(
        choice,
        bot.submat_mut(0..(m - h), h..m),
        u.submat(h..m, h..m),
        base_case_max_dim,
        updates,
    );
}

fn trtrm_base<F: FiniteField>(l: &mut MatViewMut<'_, F>, u: &MatView<'_, F>) {
    let m = l.rows();
    if m == 0 {
        return;
    }
    // (U · L)[i, j] = ∑_{k=max(i,j)}^{m-1} U[i, k] · L[k, j] with L[j, j] = 1
    // implicit. Columns run left to right and rows top to bottom: column j is
    // unmodified on entry, and within it the read range k ≥ max(i, j) ≥ i
    // excludes the rows 0..i already written, so no snapshot is needed.
    let one: F = u.get(0, 0).one_like();
    let zero: F = u.get(0, 0).zero_like();
    for j in 0..m {
        for i in 0..m {
            let kmin = i.max(j);
            let mut acc = zero.clone();
            for k in kmin..m {
                let l_kj = if k == j { one.clone() } else { l.get(k, j) };
                acc += u.get(i, k) * l_kj;
            }
            l.set(i, j, acc);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::field::matrix::gemm;
    use crate::field::resources::{
        take_table_observations,
        ResourcePolicy::{Prepare, Prohibit},
    };
    use crate::field::runtime_prime::RuntimePrime;
    use crate::field::test_random_matrix::{random_fp, random_gf2m_wide_1};
    use crate::gf2m::{Gf2mElement, Gf2mField, Gf2mWide, Poly11b};
    use crate::gfp::Fp;
    use crate::reference::Gf256Product;
    use proptest::prelude::*;

    fn runtime_fields() -> (Gf2mField, Gf2mField, Gf2mField) {
        let field = Gf2mField::gf256().with_resources(Prepare);
        field.one().prepare_resources();
        (
            field,
            Gf2mField::gf256().with_resources(Prohibit),
            Gf2mField::new(8, crate::gf2m::POLY_11B).with_resources(Prohibit),
        )
    }

    #[test]
    fn mixed_runtime_triangular_products_and_solves_resolve_both_views() {
        let (field, prohibited, foreign) = runtime_fields();
        for upper in [true, false] {
            let mut a = FieldMatrix::new(3, 3, field.zero());
            for i in 0..3 {
                a.set(i, i, field.element(2));
            }
            if upper {
                a.set(2, 0, foreign.one());
            } else {
                a.set(0, 2, foreign.one());
            }
            let check =
                |expected, run: fn(MatView<'_, Gf2mElement>, MatViewMut<'_, Gf2mElement>)| {
                    for last_a in [false, true] {
                        let mut a = a.clone();
                        let mut b = FieldMatrix::new(3, 2, field.element(6));
                        if last_a {
                            a.set(2, 2, prohibited.element(2));
                        } else {
                            b.set(2, 1, prohibited.element(6));
                        }
                        take_table_observations();
                        run(a.submat(.., ..), b.submat_mut(.., ..));
                        assert_eq!(take_table_observations(), Default::default());
                        assert_eq!(b, FieldMatrix::new(3, 2, field.element(expected)));
                        assert!(b
                            .as_data_slice()
                            .iter()
                            .all(|v| v.resource_policy() == Prohibit));
                    }
                };
            if upper {
                check(3, trsm_upper);
                check(3, |a, b| trsm_upper_blocked(a, b, 1));
                check(12, trmm_upper);
            } else {
                check(3, trsm_lower);
                check(3, |a, b| trsm_lower_blocked(a, b, 1));
                check(12, trmm_lower);
            }
        }
    }

    /// One stricter entry decides the policy wherever it lies in a row: in a
    /// block of the handle comparison, in its tail, or on the diagonal. An
    /// operand that is stricter as a whole decides it too. Under Prepare,
    /// one-column solves take word sums with unit pivots only.
    #[test]
    fn a_single_stricter_entry_decides_triangular_operations() {
        let (field, prohibited, _) = runtime_fields();
        let n = 17;
        let strict = |v: &Gf2mElement| prohibited.element(v.value());
        for (upper, run) in RUNS {
            for (cols, unit) in [1, 9, 40].into_iter().flat_map(|c| [(c, false), (c, true)]) {
                let [a, b] = runtime_operands(&field, n, cols, unit);
                let mut expected = b.clone();
                run(a.submat(.., ..), expected.submat_mut(.., ..));
                let check = |a: &FieldMatrix<_>, mut b: FieldMatrix<_>, at: &str| {
                    take_table_observations();
                    run(a.submat(.., ..), b.submat_mut(.., ..));
                    assert_eq!(take_table_observations(), Default::default(), "{at}");
                    assert_eq!(b, expected, "{at}");
                    let strict = |v: &Gf2mElement| v.resource_policy() == Prohibit;
                    assert!(b.as_data_slice().iter().all(strict), "{at}");
                };
                for (i, j) in [(0, 0), (8, 3), (12, 8), (16, 0), (16, 15), (16, 16)] {
                    let (i, j) = if upper { (j, i) } else { (i, j) };
                    let mut a = a.clone();
                    a.set(i, j, strict(&a.get(i, j)));
                    check(&a, b.clone(), &format!("a {i} {j}, unit {unit}"));
                }
                for (i, j) in [(0, 0), (8, cols / 2), (16, cols - 1)] {
                    let mut b = b.clone();
                    b.set(i, j, strict(&b.get(i, j)));
                    check(&a, b, &format!("b {i} {j}, unit {unit}"));
                }
                let all = |m: &FieldMatrix<_>| m.map_entries(|m| m.iter().map(strict).collect());
                check(&a, all(&b), &format!("all of b, unit {unit}"));
                check(&all(&a), b, &format!("all of a, unit {unit}"));
            }
        }
    }

    type Run = fn(MatView<'_, Gf2mElement>, MatViewMut<'_, Gf2mElement>);

    /// The solves and products, each with whether it reads the upper triangle.
    const RUNS: [(bool, Run); 4] = [
        (true, trsm_upper),
        (true, trmm_upper),
        (false, trsm_lower),
        (false, trmm_lower),
    ];

    /// An `n × n` matrix and an `n × cols` one without zero entries.
    fn runtime_operands(
        field: &Gf2mField,
        n: usize,
        cols: usize,
        unit: bool,
    ) -> [FieldMatrix<Gf2mElement>; 2] {
        let fill = |rows: usize, cols: usize, salt: usize| {
            let mut m = FieldMatrix::new(rows, cols, field.zero());
            for i in 0..rows {
                for j in 0..cols {
                    let value = (i * 31 + j * 17 + salt) % 254 + 2;
                    m.set(i, j, field.element(value as u64));
                }
            }
            m
        };
        let mut a = fill(n, n, 0);
        for i in (0..n).filter(|_| unit) {
            a.set(i, i, field.one());
        }
        [a, fill(n, cols, 5)]
    }

    /// One column copies nothing but itself, and two are stored one after the other.
    #[test]
    fn one_column_agrees_with_a_column_of_two() {
        use crate::field::resources::ResourcePolicy::Ordinary;
        for (m, p) in [
            (8, crate::gf2m::POLY_11D),
            (16, crate::gf2m::POLY_DVB_T2_16),
        ] {
            for policy in [Prohibit, Ordinary, Prepare] {
                let field = Gf2mField::new(m, p).with_resources(policy);
                for n in [1, 2, 9, 63, 64, 65] {
                    for unit in [false, true] {
                        let [a, two] = runtime_operands(&field, n, 2, unit);
                        for (r, (_, run)) in RUNS.into_iter().enumerate() {
                            let mut one = two.submat(.., 0..1).to_owned();
                            let mut two = two.clone();
                            // The column lies in a wider matrix, whose cells stay.
                            let mut wide = FieldMatrix::new(n, 3, field.element(9));
                            for i in 0..n {
                                wide.set(i, 1, one.get(i, 0));
                            }
                            run(a.submat(.., ..), one.submat_mut(.., ..));
                            run(a.submat(.., ..), two.submat_mut(.., ..));
                            run(a.submat(.., ..), wide.submat_mut(.., 1..2));
                            let at = format!("run {r}, degree {m}, {policy:?}, order {n}");
                            assert_eq!(one, two.submat(.., 0..1).to_owned(), "{at}");
                            assert_eq!(one, wide.submat(.., 1..2).to_owned(), "{at}");
                            for i in 0..n {
                                assert_eq!(wide.get(i, 0), field.element(9), "{at}");
                                assert_eq!(wide.get(i, 2), field.element(9), "{at}");
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn solves_and_products_reject_foreign_entries_and_zero_pivots() {
        use std::panic::{catch_unwind, AssertUnwindSafe};
        let (field, foreign) = (Gf2mField::gf256(), Gf2mField::new(8, crate::gf2m::POLY_11B));
        let n = 11;
        for (unit, cols) in [(false, 1), (true, 1), (false, 40), (true, 40)] {
            let [a, b] = runtime_operands(&field, n, cols, unit);
            for (r, (upper, run)) in RUNS.into_iter().enumerate() {
                let rejects = |a: &FieldMatrix<_>, b: &FieldMatrix<_>, at: &str| {
                    let mut b = b.clone();
                    let call = || run(a.submat(.., ..), b.submat_mut(.., ..));
                    let result = catch_unwind(AssertUnwindSafe(call));
                    assert!(
                        result.is_err(),
                        "run {r}, unit {unit}, {cols} columns: {at} accepted"
                    );
                };
                for value in [foreign.zero(), foreign.element(3)] {
                    for (i, j) in [(1, 0), (6, 6), (10, 4), (10, 9)] {
                        let (i, j) = if upper { (j, i) } else { (i, j) };
                        let mut a = a.clone();
                        a.set(i, j, value.clone());
                        rejects(&a, &b, &format!("entry {i} {j}"));
                    }
                    for i in [0, 5, 10] {
                        let mut b = b.clone();
                        b.set(i, cols - 1, value.clone());
                        rejects(&a, &b, &format!("right-hand side {i}"));
                    }
                }
                if r % 2 == 0 {
                    for i in [0, 5, 10] {
                        let mut a = a.clone();
                        a.set(i, i, field.zero());
                        rejects(&a, &b, &format!("zero pivot {i}"));
                    }
                }
            }
        }
    }

    #[test]
    fn solves_of_order_one_divide_by_the_pivot() {
        use crate::field::resources::ResourcePolicy::Ordinary;
        use std::panic::{catch_unwind, AssertUnwindSafe};
        for (m, p) in [(8, crate::gf2m::POLY_11D), (16, 0x1100b)] {
            for policy in [Prohibit, Ordinary, Prepare] {
                let field = Gf2mField::new(m, p).with_resources(policy);
                for solve in [trsm_lower, trsm_upper] {
                    let run = |pivot: u64| {
                        let a = FieldMatrix::new(1, 1, field.element(pivot));
                        let mut b = FieldMatrix::new(1, 1, field.element(6));
                        solve(a.submat(.., ..), b.submat_mut(.., ..));
                        b.get(0, 0)
                    };
                    assert_eq!(run(1), field.element(6));
                    assert_eq!(run(3) * field.element(3), field.element(6));
                    assert!(catch_unwind(AssertUnwindSafe(|| run(0))).is_err());
                }
            }
        }
    }

    /// The elements `v` of the quadratic extension by `x² + x + 1` of the field
    /// of eight elements that `modulus` defines.
    fn quadratic_over_eight(
        modulus: u64,
        policy: ResourcePolicy,
    ) -> impl Fn(u64) -> crate::gfpn::QuotientElement<Gf2mElement> {
        let base = Gf2mField::new(3, modulus).with_resources(policy);
        let polynomial = crate::field::FieldPoly::new(vec![base.one(); 3]);
        let field = crate::gfpn::QuotientField::new(base.zero(), polynomial).unwrap();
        move |v| {
            let coordinates = vec![base.element(v % 8), base.element(v / 8 % 8)];
            field.element(coordinates).unwrap()
        }
    }

    #[test]
    fn quotient_solves_of_order_one_divide_and_check_the_field() {
        use crate::field::resources::ResourcePolicy::Ordinary;
        use std::panic::{catch_unwind, AssertUnwindSafe};
        type Element = crate::gfpn::QuotientElement<Gf2mElement>;
        let solves: [fn(MatView<'_, Element>, MatViewMut<'_, Element>); 2] =
            [trsm_lower, trsm_upper];
        for policy in [Prohibit, Ordinary, Prepare] {
            let element = quadratic_over_eight(0b1011, policy);
            let strict = quadratic_over_eight(0b1011, Prohibit);
            let foreign = quadratic_over_eight(0b1101, policy);
            for solve in solves {
                let run = |pivot: Element, entry: Element| {
                    let a = FieldMatrix::new(1, 1, pivot);
                    let mut b = FieldMatrix::new(1, 1, entry);
                    solve(a.submat(.., ..), b.submat_mut(.., ..));
                    b.get(0, 0)
                };
                assert_eq!(run(element(1), element(44)), element(44));
                assert_eq!(run(element(19), element(44)) * element(19), element(44));
                let mixed = run(element(19), strict(44));
                assert_eq!(mixed, run(element(19), element(44)));
                assert_eq!(mixed.resource_policy(), Prohibit);
                for (pivot, entry) in [
                    (element(0), element(44)),
                    (element(1), foreign(44)),
                    (element(1), foreign(0)),
                ] {
                    assert!(catch_unwind(AssertUnwindSafe(|| run(pivot, entry))).is_err());
                }
            }
        }
    }

    /// `trtrm` reads the triangle of `u` and the entries of `l` below its
    /// diagonal: one of those decides the policy or the field, others neither.
    #[test]
    fn unit_lower_products_resolve_the_entries_they_read() {
        use std::panic::{catch_unwind, AssertUnwindSafe};
        let (field, prohibited, _) = runtime_fields();
        let foreign = Gf2mField::new(8, crate::gf2m::POLY_11B).with_resources(Prepare);
        for n in [2, 9, 17, 33] {
            let [u, l] = runtime_operands(&field, n, n, false);
            let mut expected = l.clone();
            trtrm(expected.submat_mut(.., ..), u.submat(.., ..));
            for (i, j) in [
                (1, 0),
                (n - 1, 0),
                (n - 1, n - 2),
                (0, 0),
                (0, n - 1),
                (n - 1, n - 1),
            ] {
                let below = i > j;
                let mut strict = l.clone();
                strict.set(i, j, prohibited.element(l.get(i, j).value()));
                take_table_observations();
                trtrm(strict.submat_mut(.., ..), u.submat(.., ..));
                let observed = take_table_observations();
                assert_eq!(strict, expected, "{n}: {i} {j}");
                if below {
                    assert_eq!(observed, Default::default(), "{n}: {i} {j}");
                }
                let policy = if below { Prohibit } else { Prepare };
                let carries = |v: &Gf2mElement| v.resource_policy() == policy;
                assert!(strict.as_data_slice().iter().all(carries), "{n}: {i} {j}");

                let mut other = l.clone();
                other.set(i, j, foreign.element(3));
                let run = || trtrm(other.submat_mut(.., ..), u.submat(.., ..));
                assert_eq!(
                    catch_unwind(AssertUnwindSafe(run)).is_err(),
                    below,
                    "{n}: {i} {j}"
                );
            }
        }
    }

    /// The orders surround the direct leaf, packed row admission
    /// and a kernel strip. The expected entries come from the definition.
    #[test]
    fn unscanned_products_agree_with_the_definition() {
        use crate::field::resources::ResourcePolicy::Ordinary;
        for (m, p) in [
            (8, crate::gf2m::POLY_11D),
            (16, crate::gf2m::POLY_DVB_T2_16),
        ] {
            for policy in [Prohibit, Ordinary, Prepare] {
                let field = Gf2mField::new(m, p).with_resources(policy);
                for n in [1, 2, 7, 8, 9, 16, 17, 33, 65] {
                    for cols in [2, 9, n] {
                        let [a, b] = runtime_operands(&field, n, cols, false);
                        let sum = |upper: bool, right: &dyn Fn(usize, usize) -> Gf2mElement| {
                            let entry = |at: usize| {
                                let (i, j) = (at / cols, at % cols);
                                let read = if upper { i..n } else { 0..i + 1 };
                                read.fold(field.zero(), |sum, k| sum + a.get(i, k) * right(k, j))
                            };
                            FieldMatrix::from_row_major(n, cols, (0..n * cols).map(entry).collect())
                        };
                        let at = format!("degree {m}, {policy:?}, {n}x{cols}");
                        for (upper, run) in [(true, trmm_upper as Run), (false, trmm_lower)] {
                            let mut x = b.clone();
                            run(a.submat(.., ..), x.submat_mut(.., ..));
                            assert_eq!(x, sum(upper, &|k, j| b.get(k, j)), "{at} upper {upper}");
                        }
                        if cols == n {
                            let unit_lower = |k: usize, j: usize| match k.cmp(&j) {
                                std::cmp::Ordering::Less => field.zero(),
                                std::cmp::Ordering::Equal => field.one(),
                                std::cmp::Ordering::Greater => b.get(k, j),
                            };
                            let mut x = b.clone();
                            trtrm(x.submat_mut(.., ..), a.submat(.., ..));
                            assert_eq!(x, sum(true, &unit_lower), "{at} trtrm");
                        }
                    }
                }
            }
        }
    }

    /// The scalar request turns the packed solve off. The orders surround the
    /// substitution leaf and its halvings, the widths a kernel strip.
    #[test]
    fn packed_solves_agree_with_scalar_ones() {
        for policy in [
            Prohibit,
            crate::field::resources::ResourcePolicy::Ordinary,
            Prepare,
        ] {
            let field = Gf2mField::gf256().with_resources(policy);
            let [twin, scalar] = [false, true].map(|scalar| {
                let field = Gf2mField::gf256().with_resources(policy);
                field.with_scalar_dispatch(scalar)
            });
            for n in [1, 7, 8, 9, 16, 17, 33, 65] {
                for cols in [2, 31, 64, 65, 130] {
                    for unit in [false, true] {
                        let [a, b] = runtime_operands(&field, n, cols, unit);
                        let [a_scalar, b_scalar] = runtime_operands(&scalar, n, cols, unit);
                        for (upper, run) in [(true, trsm_upper as Run), (false, trsm_lower)] {
                            let at = format!("{policy:?} {n}x{cols} upper {upper} unit {unit}");
                            let mut expected = b_scalar.clone();
                            run(a_scalar.submat(.., ..), expected.submat_mut(.., ..));
                            // The definition, on the outer columns.
                            for (i, j) in (0..n).flat_map(|i| [(i, 0), (i, cols - 1)]) {
                                let read = if upper { i..n } else { 0..i + 1 };
                                let row = read.fold(scalar.zero(), |sum, k| {
                                    sum + a_scalar.get(i, k) * expected.get(k, j)
                                });
                                assert_eq!(row, b_scalar.get(i, j), "{at}: residual {i} {j}");
                            }
                            // One entry on the handle of an equal field changes nothing.
                            for mixed in [false, true] {
                                let mut x = b.clone();
                                if mixed {
                                    let last = x.get(n - 1, cols - 1).value();
                                    x.set(n - 1, cols - 1, twin.element(last));
                                }
                                run(a.submat(.., ..), x.submat_mut(.., ..));
                                let same = x.as_data_slice().iter().zip(expected.as_data_slice());
                                assert!(
                                    same.into_iter().all(|(x, y)| x.value() == y.value()),
                                    "{at}"
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    /// Separately built equal fields under one policy need no rebinding, and
    /// each solution entry carries the handle of an operand.
    #[test]
    fn solves_over_equal_fields_carry_an_operand_handle() {
        for (m, p) in [(8, crate::gf2m::POLY_11D), (16, 0x1100b)] {
            let [field, twin] = [0, 1].map(|_| Gf2mField::new(m, p));
            for n in [1, 8, 17] {
                for cols in [1, 9, 80] {
                    let mut a = FieldMatrix::new(n, n, field.one());
                    for i in 0..n {
                        for j in (0..n).filter(|&j| j != i) {
                            a.set(i, j, field.element((i * 7 + j * 5) as u64 % 254 + 1));
                        }
                    }
                    for solve in [trsm_lower, trsm_upper] {
                        let mut expected = FieldMatrix::new(n, cols, field.element(6));
                        let mut b = FieldMatrix::new(n, cols, twin.element(6));
                        solve(a.submat(.., ..), expected.submat_mut(.., ..));
                        solve(a.submat(.., ..), b.submat_mut(.., ..));
                        assert_eq!(b, expected, "{n}x{cols}");
                        let known = |v: &Gf2mElement| {
                            [&field, &twin].iter().any(|f| v.shares_handle(&f.one()))
                        };
                        assert!(b.as_data_slice().iter().all(known), "{n}x{cols}");
                    }
                }
            }
        }
    }

    /// Packed rows run exactly where the field and reuse admit them. One
    /// column and a scalar request never take them.
    #[test]
    fn packed_rows_reuse_the_triangle_across_columns() {
        let field = Gf2mField::gf256();
        let lane = Gf2mElement::simd_ple_panel_lane(Gf256Product::Automatic, Some(&field.one()));
        #[cfg(all(feature = "simd", target_arch = "x86_64"))]
        if std::is_x86_feature_detected!("avx2") {
            assert_eq!(lane, Some(crate::field::PlePanelLane::Byte));
        }
        let expected = |packed: bool| usize::from(packed && lane.is_some());
        for (n, cols, packed) in [
            (8, 9, false),
            (8, 10, true),
            (8, 63, true),
            (8, 64, true),
            (15, 15, true),
            (16, 16, true),
            (17, 14, true),
            (17, 15, true),
            (64, 1, false),
            (65, 1, false),
            (64, 64, true),
        ] {
            for scalar in [false, true] {
                let field = field.clone().with_scalar_dispatch(scalar);
                let [a, b] = runtime_operands(&field, n, cols, false);
                for (r, (_, run)) in RUNS.into_iter().enumerate() {
                    take_packed_triangular_runs();
                    run(a.submat(.., ..), b.clone().submat_mut(.., ..));
                    let at = format!("run {r}, {n}x{cols}, scalar {scalar}");
                    let runs = take_packed_triangular_runs();
                    assert_eq!(runs, expected(packed && !scalar), "{at}");
                }
                if cols == n {
                    trtrm(b.clone().submat_mut(.., ..), a.submat(.., ..));
                    let runs = take_packed_triangular_runs();
                    assert_eq!(runs, expected(packed && !scalar), "trtrm {n}, {scalar}");
                }
            }
        }
    }

    /// A blocked solve packs once like the recursive one and still splits the
    /// triangle at the given order, which takes a product below the leaf order.
    #[test]
    fn blocked_solves_run_packed_rows_in_the_given_blocks() {
        use crate::gf2m::take_last_gf256_gemm_route;
        let field = Gf2mField::gf256();
        let lane =
            Gf2mElement::simd_ple_panel_lane(Gf256Product::Automatic, Some(&field.one())).is_some();
        type Blocked = fn(MatView<'_, Gf2mElement>, MatViewMut<'_, Gf2mElement>, usize);
        type Forced = fn(Routes, MatView<'_, Gf2mElement>, MatViewMut<'_, Gf2mElement>, usize);
        let solves: [(Run, Blocked, Forced); 2] = [
            (trsm_lower, trsm_lower_blocked, trsm_lower_blocked_dispatch),
            (trsm_upper, trsm_upper_blocked, trsm_upper_blocked_dispatch),
        ];
        for (n, cols) in [(8, 256), (17, 64), (33, 65), (64, 64)] {
            let [a, b] = runtime_operands(&field, n, cols, false);
            for (solve, blocked, forced) in solves {
                let mut expected = b.clone();
                solve(a.submat(.., ..), expected.submat_mut(.., ..));
                for block in [0, 1, 4, 7, 16, n - 1, n, n + 1] {
                    let mut x = b.clone();
                    take_packed_triangular_runs();
                    reset_last_effective_trsm_panel_rows();
                    take_last_gf256_gemm_route();
                    blocked(a.submat(.., ..), x.submat_mut(.., ..), block);
                    let at = format!("{n}x{cols}, blocks of {block}");
                    assert_eq!(x, expected, "{at}");
                    assert_eq!(take_packed_triangular_runs(), usize::from(lane), "{at}");
                    assert_eq!(last_effective_trsm_panel_rows(), Some(block), "{at}");
                    if n == 8 && [0, 4, 8].contains(&block) {
                        // The 4 × 4 × 256 update meets the default threshold exactly.
                        let product = lane && block == 4;
                        assert_eq!(take_last_gf256_gemm_route().is_some(), product, "{at}");
                        for (min, expected_product) in [(1, product), (n * n * cols, false)] {
                            let routes = Routes::AUTOMATIC.with_fused_admission(
                                crate::reference::FusedAdmission::MinVolume(
                                    std::num::NonZeroUsize::new(min).unwrap(),
                                ),
                            );
                            let mut y = b.clone();
                            forced(routes, a.submat(.., ..), y.submat_mut(.., ..), block);
                            assert_eq!(y, expected, "{at}, minimum {min}");
                            assert_eq!(take_packed_triangular_runs(), usize::from(lane), "{at}");
                            assert_eq!(
                                take_last_gf256_gemm_route().is_some(),
                                expected_product,
                                "{at}, minimum {min}"
                            );
                        }
                    }
                }
            }
        }
    }

    /// One stack frame per panel would exhaust this stack.
    #[cfg(not(verify_lean))]
    #[test]
    fn panels_of_order_one_run_on_a_small_stack() {
        let field = Gf2mField::gf256();
        let lane =
            Gf2mElement::simd_ple_panel_lane(Gf256Product::Automatic, Some(&field.one())).is_some();
        let [a, b] = runtime_operands(&field, 1024, 4, false);
        let [solved, multiplied] =
            [[trsm_lower, trsm_upper], [trmm_lower, trmm_upper]].map(|runs| {
                runs.map(|run: Run| {
                    let mut x = b.clone();
                    run(a.submat(.., ..), x.submat_mut(.., ..));
                    x
                })
            });
        let small = std::thread::Builder::new().stack_size(256 << 10);
        let work = move || {
            for (solve, expected) in [trsm_lower_blocked, trsm_upper_blocked].iter().zip(solved) {
                let mut x = b.clone();
                take_packed_triangular_runs();
                solve(a.submat(.., ..), x.submat_mut(.., ..), 1);
                assert_eq!(take_packed_triangular_runs(), usize::from(lane));
                assert!(x == expected);
            }
            let blocks = TriangularBlocks { leaf: 8, panel: 1 };
            let products = [
                Gf2mElement::try_packed_triangular::<false>,
                Gf2mElement::try_packed_triangular::<true>,
            ];
            for (multiply, expected) in products.iter().zip(multiplied) {
                let mut x = b.clone();
                let (a, mut out) = (a.submat(.., ..), x.submat_mut(.., ..));
                let ran = multiply(
                    Routes::AUTOMATIC,
                    TriangularOp::Multiply,
                    &a,
                    &mut out,
                    None,
                    blocks,
                );
                assert_eq!(ran, lane);
                assert!(!ran || x == expected);
            }
        };
        small.spawn(work).unwrap().join().unwrap();
    }

    /// Several columns take the word sums while both operands fit in the private
    /// cache, and the recursion, which reuses the cache by blocks, beyond it.
    #[test]
    fn word_sums_of_several_columns_stay_within_the_private_cache() {
        let field = Gf2mField::new(16, crate::gf2m::POLY_DVB_T2_16);
        let n = 2 * TRI_BASE_MAX_DIM;
        let entries = tuning::host_caches().l2 / size_of::<Gf2mElement>();
        let widest = entries / n - n;
        let sums = field.one().product_resolves_policy();
        for (cols, fits) in [(widest, true), (widest + 1, false)] {
            let [a, b] = runtime_operands(&field, n, cols, false);
            for (r, (_, run)) in RUNS.into_iter().enumerate() {
                reset_last_effective_triangular_route();
                run(a.submat(.., ..), b.clone().submat_mut(.., ..));
                let route = last_effective_triangular_route().map(|(_, route)| route);
                let expected = if fits && sums {
                    TriangularRoute::BaseCase
                } else {
                    TriangularRoute::Recursive
                };
                assert_eq!(route, Some(expected), "run {r}, {cols} columns");
            }
        }
    }

    /// The recursion would request them for each leaf and each update.
    #[test]
    fn a_packed_solve_requests_its_tables_once() {
        use crate::field::resources::TableKind::ByteRegistry;
        let field = Gf2mField::gf256();
        let lane = Gf2mElement::simd_ple_panel_lane(Gf256Product::Automatic, Some(&field.one()));
        let [a, b] = runtime_operands(&field, 64, 64, true);
        for solve in [trsm_lower, trsm_upper] {
            take_table_observations();
            solve(a.submat(.., ..), b.clone().submat_mut(.., ..));
            if lane.is_some() {
                assert_eq!(take_table_observations()[ByteRegistry].published, 1);
            }
        }
    }

    /// A runtime carrier whose product skips the field comparison on a zero,
    /// which [`FiniteField`] does not rule out.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    struct ZeroSkipping(RuntimePrime);

    macro_rules! zero_skipping_op {
        ($($trait:ident $method:ident |$a:ident, $b:ident| $body:expr;)*) => {$(
            impl std::ops::$trait for ZeroSkipping {
                type Output = Self;
                fn $method(self, rhs: Self) -> Self {
                    let ($a, $b) = (self.0, rhs.0);
                    Self($body)
                }
            }
            impl std::ops::$trait<&Self> for ZeroSkipping {
                type Output = Self;
                fn $method(self, rhs: &Self) -> Self {
                    std::ops::$trait::$method(self, *rhs)
                }
            }
        )*};
    }
    zero_skipping_op! {
        Add add |a, b| a + b;
        Sub sub |a, b| a - b;
        Mul mul |a, b| if a.is_zero() || b.is_zero() { a.zero_like() } else { a * b };
        Div div |a, b| a / b;
    }

    impl std::ops::Neg for ZeroSkipping {
        type Output = Self;
        fn neg(self) -> Self {
            Self(-self.0)
        }
    }
    impl std::ops::AddAssign for ZeroSkipping {
        fn add_assign(&mut self, rhs: Self) {
            *self = *self + rhs;
        }
    }
    impl std::ops::AddAssign<&Self> for ZeroSkipping {
        fn add_assign(&mut self, rhs: &Self) {
            *self = *self + rhs;
        }
    }
    impl std::ops::SubAssign<&Self> for ZeroSkipping {
        fn sub_assign(&mut self, rhs: &Self) {
            *self = *self - rhs;
        }
    }
    impl std::ops::MulAssign<&Self> for ZeroSkipping {
        fn mul_assign(&mut self, rhs: &Self) {
            *self = *self * rhs;
        }
    }

    impl FiniteField for ZeroSkipping {
        type Cells = crate::field::FieldVec<Self>;
        type Characteristic = u64;
        type Wide = Self;

        fn characteristic(&self) -> u64 {
            self.0.characteristic()
        }
        fn extension_degree(&self) -> usize {
            1
        }
        fn is_zero(&self) -> bool {
            self.0.is_zero()
        }
        fn is_one(&self) -> bool {
            self.0.is_one()
        }
        fn inv(&self) -> Option<Self> {
            self.0.inv().map(Self)
        }
        fn zero_like(&self) -> Self {
            Self(self.0.zero_like())
        }
        fn one_like(&self) -> Self {
            Self(self.0.one_like())
        }
        fn to_wide(&self) -> Self {
            *self
        }
        fn mul_to_wide(&self, rhs: &Self) -> Self {
            *self * rhs
        }
        fn reduce_wide(wide: &Self) -> Self {
            *wide
        }
        fn max_unreduced_additions() -> usize {
            usize::MAX
        }
    }

    /// The direct loop checks each row against its unit pivot. Each position of
    /// a row holds a foreign entry, zero or not, or an entry on another handle
    /// of the same field, with every factor below the diagonal zero or none.
    #[test]
    fn unit_pivots_settle_the_field_of_their_rows() {
        use std::panic::{catch_unwind, AssertUnwindSafe};

        fn check<F: FiniteField>(
            name: &str,
            widths: &[usize],
            element: &dyn Fn(u64) -> F,
            foreign: &dyn Fn(u64) -> F,
            rebuilt: Option<&dyn Fn(u64) -> F>,
        ) {
            let solve = |a: &FieldMatrix<F>, b: &mut FieldMatrix<F>| {
                let b = &mut b.submat_mut(.., ..);
                trsm_lower_base(
                    Routes::AUTOMATIC,
                    &a.submat(.., ..),
                    b,
                    None,
                    UnitDiag::Stored,
                );
            };
            let rejects = |a: &FieldMatrix<F>, b: &FieldMatrix<F>| {
                let mut b = b.clone();
                catch_unwind(AssertUnwindSafe(|| solve(a, &mut b))).is_err()
            };
            let value = |i: usize, j: usize| ((i * 7 + j * 5) % 11 + 1) as u64;
            for n in [1, 2, 7, 8, 9] {
                for (&cols, zeros) in widths.iter().flat_map(|c| [(c, false), (c, true)]) {
                    let mut a = FieldMatrix::new(n, n, element(0));
                    let mut b = FieldMatrix::new(n, cols, element(0));
                    for i in 0..n {
                        a.set(i, i, element(1));
                        for j in (0..i).filter(|_| !zeros) {
                            a.set(i, j, element(value(i, j)));
                        }
                        for j in 0..cols {
                            b.set(i, j, element(value(i, j)));
                        }
                    }
                    let mut expected = b.clone();
                    solve(&a, &mut expected);
                    let planted = if zeros { 0 } else { 3 };
                    for i in 0..n {
                        let at = format!("{name}, {n}x{cols}, zeros {zeros}, row {i}");
                        let mut mixed = a.clone();
                        mixed.set(i, i, foreign(1));
                        assert!(rejects(&mixed, &b), "{at}: foreign pivot");
                        if let Some(rebuilt) = rebuilt {
                            mixed.set(i, i, rebuilt(1));
                            let mut x = b.clone();
                            solve(&mixed, &mut x);
                            assert_eq!(x, expected, "{at}: rebuilt pivot");
                        }
                        for j in 0..cols {
                            let mut mixed = b.clone();
                            mixed.set(i, j, foreign(planted));
                            assert!(rejects(&a, &mixed), "{at}: foreign entry {j}");
                            if let Some(rebuilt) = rebuilt {
                                mixed.set(i, j, rebuilt(value(i, j)));
                                solve(&a, &mut mixed);
                                assert_eq!(mixed, expected, "{at}: rebuilt entry {j}");
                            }
                        }
                    }
                }
            }
        }

        let widths = [1, 63, 64, 65];
        for (m, p, q) in [
            (8, crate::gf2m::POLY_11D, crate::gf2m::POLY_11B),
            (16, 0x1100b, crate::gf2m::POLY_DVB_T2_16),
        ] {
            let [field, foreign] = [p, q].map(|p| Gf2mField::new(m, p));
            let strict = field.clone().with_resources(Prohibit);
            check(
                &format!("GF(2^{m})"),
                &widths,
                &|v| field.element(v),
                &|v| foreign.element(v),
                Some(&|v| strict.element(v)),
            );
        }
        let prime = |p: u64| move |v: u64| RuntimePrime::new(p, v).unwrap();
        check("runtime prime", &widths, &prime(13), &prime(17), None);
        let skipping = |p: u64| move |v: u64| ZeroSkipping(prime(p)(v));
        check("zero skipping", &widths, &skipping(13), &skipping(17), None);
        let quotient = |c: u64| {
            let modulus = [c, 0, 1].map(prime(13)).to_vec();
            let modulus = crate::field::FieldPoly::new(modulus);
            let field = crate::gfpn::QuotientField::new(prime(13)(0), modulus).unwrap();
            move |v: u64| field.element(vec![prime(13)(v)]).unwrap()
        };
        check(
            "quotient",
            &[1, 9],
            &quotient(2),
            &quotient(5),
            Some(&quotient(2)),
        );
        let ordinary = ResourcePolicy::Ordinary;
        check(
            "quotient over a binary field",
            &[1, 9],
            &quadratic_over_eight(0b1011, ordinary),
            &quadratic_over_eight(0b1101, ordinary),
            Some(&quadratic_over_eight(0b1011, Prohibit)),
        );
    }

    /// A unit pivot leaves its row unscaled, so only its field check can meet a
    /// foreign pivot, or a foreign right-hand side of a system of order one.
    #[test]
    fn unit_pivots_check_their_field() {
        use std::panic::{catch_unwind, AssertUnwindSafe};

        fn check<F: FiniteField>(field: F, foreign: F) {
            let solves: [fn(MatView<'_, F>, MatViewMut<'_, F>); 4] = [
                trsm_lower,
                |a, b| trsm_lower_blocked(a, b, 2),
                trsm_upper,
                |a, b| trsm_upper_blocked(a, b, 2),
            ];
            for (n, cols) in [(1, 1), (1, 9), (3, 1), (3, 9), (9, 1), (9, 9)] {
                let mut a = FieldMatrix::new(n, n, field.zero_like());
                for i in 0..n {
                    a.set(i, i, field.one_like());
                }
                let b = FieldMatrix::new(n, cols, field.one_like());
                let rejects = |a: &FieldMatrix<F>, b: &FieldMatrix<F>, at: &str| {
                    for (s, solve) in solves.iter().enumerate() {
                        let mut b = b.clone();
                        let run = || solve(a.submat(.., ..), b.submat_mut(.., ..));
                        let result = catch_unwind(AssertUnwindSafe(run));
                        assert!(result.is_err(), "solve {s} {n}x{cols}: {at} accepted");
                    }
                };
                for i in [0, n / 2, n - 1] {
                    let mut mixed = a.clone();
                    mixed.set(i, i, foreign.one_like());
                    rejects(&mixed, &b, &format!("pivot {i}"));
                    for j in [0, cols / 2, cols - 1] {
                        let mut b = b.clone();
                        b.set(i, j, foreign.one_like());
                        rejects(&a, &b, &format!("entry {i} {j}"));
                    }
                }
            }
        }
        for (m, p, q) in [
            (8, crate::gf2m::POLY_11D, crate::gf2m::POLY_11B),
            (16, 0x1100b, crate::gf2m::POLY_DVB_T2_16),
        ] {
            check(Gf2mField::new(m, p).one(), Gf2mField::new(m, q).one());
        }
        let quotient = |c| {
            let modulus = [c, 0, 1].map(Fp::<13>::new).to_vec();
            let field = crate::gfpn::QuotientField::new(
                Fp::<13>::new(0),
                crate::field::FieldPoly::new(modulus),
            );
            field.unwrap().element(vec![Fp::new(1)]).unwrap()
        };
        check(quotient(2), quotient(5));
    }

    #[test]
    fn mixed_runtime_trtri_ignores_the_opposite_triangle() {
        let (field, prohibited, foreign) = runtime_fields();
        for n in [3, TRI_BASE_MAX_DIM + 1] {
            for upper in [true, false] {
                let mut a = FieldMatrix::new(n, n, field.zero());
                for i in 0..n {
                    a.set(i, i, field.element(2));
                }
                let (i, j) = if upper { (n - 1, 0) } else { (0, n - 1) };
                a.set(i, j, foreign.one());
                a.set(n - 1, n - 1, prohibited.element(2));
                take_table_observations();
                if upper {
                    trtri_upper(a.submat_mut(.., ..));
                } else {
                    trtri_lower(a.submat_mut(.., ..));
                }
                assert_eq!(take_table_observations(), Default::default());
                assert_eq!(a.get(i, j), foreign.one());
                assert_eq!(a.get(0, 0), prohibited.element(2).inv().unwrap());
                assert_eq!(a.get(0, 0).resource_policy(), Prohibit);
            }
        }
    }

    #[test]
    fn mixed_runtime_trtrm_ignores_implicit_diagonal() {
        let (field, prohibited, foreign) = runtime_fields();
        for n in [3, TRI_BASE_MAX_DIM + 1] {
            let mut l = FieldMatrix::new(n, n, foreign.zero());
            let mut u = FieldMatrix::new(n, n, field.zero());
            for i in 0..n {
                u.set(i, i, field.element(2));
                l.row_mut(i)[..i].fill(field.zero());
                l.set(i, i, foreign.one());
            }
            u.set(n - 1, 0, foreign.one());
            l.set(n - 1, n - 2, prohibited.element(3));
            take_table_observations();
            trtrm(l.submat_mut(.., ..), u.submat(.., ..));
            assert_eq!(take_table_observations(), Default::default());
            u.set(n - 1, 0, field.zero());
            u.set(n - 1, n - 2, field.element(6));
            assert_eq!(l, u);
            assert!(l
                .as_data_slice()
                .iter()
                .all(|v| v.resource_policy() == Prohibit));
        }
    }

    /// The strict lower operand and the upper one come whole from two handles.
    /// At order one the lower operand is an implicit diagonal, which is not read.
    #[test]
    fn trtrm_resolves_operands_of_two_policies() {
        use crate::field::resources::ResourcePolicy::Ordinary;
        let policies = [Prohibit, Ordinary, Prepare];
        for (upper, lower) in policies.iter().flat_map(|u| policies.map(|l| (*u, l))) {
            let [left, right] = [lower, upper].map(|p| Gf2mField::gf256().with_resources(p));
            for n in [1, 2, 9, 17] {
                let run = |left: &Gf2mField| {
                    let [u, _] = runtime_operands(&right, n, 1, false);
                    let [mut l, _] = runtime_operands(left, n, 1, false);
                    take_table_observations();
                    trtrm(l.submat_mut(.., ..), u.submat(.., ..));
                    (l, take_table_observations())
                };
                let (got, tables) = run(&left);
                let at = format!("upper {upper:?}, lower {lower:?}, order {n}");
                assert_eq!(got, run(&right).0, "{at}");
                let policy = if n == 1 { upper } else { upper.meet(lower) };
                if policy == Prohibit {
                    assert_eq!(tables, Default::default(), "{at}");
                }
                let carried = |v: &Gf2mElement| v.resource_policy() == policy;
                assert!(got.as_data_slice().iter().all(carried), "{at}");
            }
        }
    }

    /// A stored pivot that needs a table declines the word sums of a column
    /// before the first of them runs.
    #[test]
    fn one_column_declines_table_pivots_before_its_sums() {
        use crate::gf2m::WORD_DOT_RUNS;
        let field = Gf2mField::new(16, 0x1100b).with_resources(Prepare);
        let n = 8;
        for (solve, last) in [(trsm_lower as Run, n - 1), (trsm_upper, 0)] {
            let [mut a, b] = runtime_operands(&field, n, 1, true);
            let runs = |a: &FieldMatrix<_>| {
                let mut b = b.clone();
                WORD_DOT_RUNS.set(0);
                solve(a.submat(.., ..), b.submat_mut(.., ..));
                WORD_DOT_RUNS.get()
            };
            assert_eq!(runs(&a), n - 1);
            a.set(last, last, field.element(2));
            assert_eq!(runs(&a), 0);
        }
    }

    #[test]
    fn triangular_workspace_conformance() {
        use crate::field::ple::EliminationWorkspace;
        use crate::gf2m::Gf256;

        fn check<F: FiniteField>(zero: F) {
            let one = zero.one_like();
            for n in [0, 1, 63, 64, 65] {
                for (upper, diagonal) in [
                    (true, UnitDiag::Stored),
                    (false, UnitDiag::Stored),
                    (false, UnitDiag::Implicit),
                ] {
                    let mut a = FieldMatrix::new(n, n, zero.clone());
                    let mut rhs = a.clone();
                    let mut expected = a.clone();
                    for i in 0..n {
                        expected.set(i, i / 2, one.clone());
                        for k in 0..n {
                            if (upper && k >= i) || (!upper && k <= i) {
                                if i != k || diagonal == UnitDiag::Stored {
                                    a.set(i, k, one.clone());
                                }
                                let col = k / 2;
                                rhs.set(i, col, rhs.get(i, col) + one.clone());
                            }
                        }
                    }
                    EliminationWorkspace::<F>::with_local(|_, updates| {
                        for lend in [false, true] {
                            for blocked in [false, true] {
                                let mut actual = rhs.clone();
                                let input = a.submat(.., ..);
                                let output = actual.submat_mut(.., ..);
                                let work = lend.then_some(&mut *updates);
                                match (upper, blocked) {
                                    (true, false) => trsm_upper_inner::<F, RecordObservations>(
                                        Routes::AUTOMATIC,
                                        input,
                                        output,
                                        8,
                                        work,
                                    ),
                                    (true, true) => {
                                        trsm_upper_blocked_inner::<F, RecordObservations>(
                                            Routes::AUTOMATIC,
                                            input,
                                            output,
                                            16,
                                            8,
                                            work,
                                        )
                                    }
                                    (false, false) => trsm_lower_inner::<F, RecordObservations>(
                                        Routes::AUTOMATIC,
                                        input,
                                        output,
                                        8,
                                        SchurProduct::Fused,
                                        work,
                                        diagonal,
                                        None,
                                    ),
                                    (false, true) => {
                                        trsm_lower_blocked_inner::<F, RecordObservations>(
                                            Routes::AUTOMATIC,
                                            input,
                                            output,
                                            16,
                                            8,
                                            work,
                                            diagonal,
                                        )
                                    }
                                }
                                assert_eq!(actual, expected, "n={n} upper={upper} {diagonal:?}");
                            }
                        }
                    });
                }
            }

            let singular = FieldMatrix::new(1, 1, zero);
            EliminationWorkspace::<F>::with_local(|_, updates| {
                for lend in [false, true] {
                    let mut rhs = FieldMatrix::new(1, 1, one.clone());
                    for solve in [
                        trsm_upper_with_policy::<F, RecordObservations>,
                        trsm_lower_with_policy::<F, RecordObservations>,
                    ] {
                        let outcome =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                solve(
                                    Routes::AUTOMATIC,
                                    singular.submat(.., ..),
                                    rhs.submat_mut(.., ..),
                                    lend.then_some(&mut *updates),
                                );
                            }));
                        assert!(outcome.is_err());
                    }
                }
            });
        }

        let run = || {
            check(Fp::<251>::new(0));
            check(Fp::<65521>::new(0));
            check(Gf256::<Poly11b>::new(0));
        };
        run();
        #[cfg(feature = "parallel")]
        for workers in [1, 2, 3, 6] {
            rayon::ThreadPoolBuilder::new()
                .num_threads(workers)
                .build()
                .unwrap()
                .install(run);
        }
    }

    #[cfg(feature = "parallel")]
    #[test]
    fn library_pool_wait_preserves_triangular_observations() {
        crate::field::matrix::tests::assert_library_wait_preserves(
            || {
                record_trsm_panel_rows(4);
                record_triangular_route(8, TriangularRoute::BaseCase);
            },
            || {
                record_trsm_panel_rows(8);
                record_triangular_route(4, TriangularRoute::Recursive);
            },
            || {
                (
                    LAST_EFFECTIVE_TRSM_PANEL_ROWS.get(),
                    LAST_EFFECTIVE_TRIANGULAR_ROUTE.get(),
                )
            },
        );
    }

    type TriGf2m8 = Gf2mWide<1, Poly11b>;

    const MERSENNE_31: u64 = 2_147_483_647;

    fn random_gf2m8(rows: usize, cols: usize, seed: u64) -> FieldMatrix<TriGf2m8> {
        random_gf2m_wide_1::<Poly11b>(rows, cols, seed)
    }

    /// Returns an upper-triangular `m × m` matrix with non-zero diagonal.
    /// Cells strictly below the diagonal are zero.
    fn random_upper_fp<const P: u64>(m: usize, seed: u64) -> FieldMatrix<Fp<P>> {
        let mut mat = random_fp::<P>(m, m, seed);
        for r in 0..m {
            for c in 0..r {
                mat.set(r, c, Fp::<P>::new(0));
            }
            if mat.get(r, r) == Fp::<P>::new(0) {
                mat.set(r, r, Fp::<P>::new(1));
            }
        }
        mat
    }

    fn random_lower_fp<const P: u64>(m: usize, seed: u64) -> FieldMatrix<Fp<P>> {
        let mut mat = random_fp::<P>(m, m, seed);
        for r in 0..m {
            for c in (r + 1)..m {
                mat.set(r, c, Fp::<P>::new(0));
            }
            if mat.get(r, r) == Fp::<P>::new(0) {
                mat.set(r, r, Fp::<P>::new(1));
            }
        }
        mat
    }

    fn random_upper_gf2m8(m: usize, seed: u64) -> FieldMatrix<TriGf2m8> {
        let mut mat = random_gf2m8(m, m, seed);
        for r in 0..m {
            for c in 0..r {
                mat.set(r, c, TriGf2m8::new([0]));
            }
            if mat.get(r, r) == TriGf2m8::new([0]) {
                mat.set(r, r, TriGf2m8::new([1]));
            }
        }
        mat
    }

    fn random_lower_gf2m8(m: usize, seed: u64) -> FieldMatrix<TriGf2m8> {
        let mut mat = random_gf2m8(m, m, seed);
        for r in 0..m {
            for c in (r + 1)..m {
                mat.set(r, c, TriGf2m8::new([0]));
            }
            if mat.get(r, r) == TriGf2m8::new([0]) {
                mat.set(r, r, TriGf2m8::new([1]));
            }
        }
        mat
    }

    fn check_trsm_upper_fp<const P: u64>(m: usize, n: usize, seed: u64) {
        let a = random_upper_fp::<P>(m, seed);
        let b = random_fp::<P>(m, n, seed.wrapping_add(1));
        let mut x = b.clone();
        trsm_upper(a.submat(.., ..), x.submat_mut(.., ..));
        let recon = gemm(&a, &x);
        assert_eq!(recon, b, "trsm_upper round-trip m={} n={}", m, n);
    }

    fn check_trsm_lower_fp<const P: u64>(m: usize, n: usize, seed: u64) {
        let a = random_lower_fp::<P>(m, seed);
        let b = random_fp::<P>(m, n, seed.wrapping_add(2));
        let mut x = b.clone();
        trsm_lower(a.submat(.., ..), x.submat_mut(.., ..));
        let recon = gemm(&a, &x);
        assert_eq!(recon, b, "trsm_lower round-trip m={} n={}", m, n);
    }

    fn check_trsm_upper_gf2m(m: usize, n: usize, seed: u64) {
        let a = random_upper_gf2m8(m, seed);
        let b = random_gf2m8(m, n, seed.wrapping_add(3));
        let mut x = b.clone();
        trsm_upper(a.submat(.., ..), x.submat_mut(.., ..));
        let recon = gemm(&a, &x);
        assert_eq!(recon, b, "trsm_upper round-trip gf2m m={} n={}", m, n);
    }

    fn check_trsm_lower_gf2m(m: usize, n: usize, seed: u64) {
        let a = random_lower_gf2m8(m, seed);
        let b = random_gf2m8(m, n, seed.wrapping_add(4));
        let mut x = b.clone();
        trsm_lower(a.submat(.., ..), x.submat_mut(.., ..));
        let recon = gemm(&a, &x);
        assert_eq!(recon, b, "trsm_lower round-trip gf2m m={} n={}", m, n);
    }

    #[test]
    fn test_trsm_upper_small_fp7() {
        for &m in &[1usize, 3, 5, 7, 16, 32, 33, 64] {
            for &n in &[1usize, 3, 5] {
                check_trsm_upper_fp::<7>(m, n, 0x1000 + (m as u64) * 13 + n as u64);
            }
        }
    }

    #[test]
    fn test_trsm_lower_small_fp7() {
        for &m in &[1usize, 3, 5, 7, 16, 32, 33, 64] {
            for &n in &[1usize, 3, 5] {
                check_trsm_lower_fp::<7>(m, n, 0x2000 + (m as u64) * 13 + n as u64);
            }
        }
    }

    #[test]
    fn test_trsm_upper_mersenne_31() {
        for &m in &[16usize, 32, 33, 65] {
            check_trsm_upper_fp::<MERSENNE_31>(m, 8, 0x3000 + m as u64);
        }
    }

    #[test]
    fn test_trsm_lower_mixed_diagonal() {
        let mut l = FieldMatrix::<Fp<7>>::identity(3);
        l.set(1, 0, Fp::new(3));
        l.set(1, 1, Fp::new(2));
        l.set(2, 1, Fp::new(5));
        let expected = random_fp::<7>(3, 4, 0x2000);
        let mut rhs = gemm(&l, &expected);
        trsm_lower(l.submat(.., ..), rhs.submat_mut(.., ..));
        assert_eq!(rhs, expected);
    }

    #[test]
    fn test_trsm_lower_mersenne_31() {
        for &m in &[16usize, 32, 33, 65] {
            check_trsm_lower_fp::<MERSENNE_31>(m, 8, 0x4000 + m as u64);
        }
    }

    #[test]
    fn test_trsm_upper_gf2m8() {
        for &m in &[1usize, 3, 16, 33, 65] {
            check_trsm_upper_gf2m(m, 4, 0x5000 + m as u64);
        }
    }

    #[test]
    fn test_trsm_lower_gf2m8() {
        for &m in &[1usize, 3, 16, 33, 65] {
            check_trsm_lower_gf2m(m, 4, 0x6000 + m as u64);
        }
    }

    #[test]
    fn test_trsm_empty() {
        let a = FieldMatrix::<Fp<7>>::zeros(0, 0);
        let mut b = FieldMatrix::<Fp<7>>::zeros(0, 5);
        trsm_upper(a.submat(.., ..), b.submat_mut(.., ..));
        trsm_lower(a.submat(.., ..), b.submat_mut(.., ..));
        let a2 = random_upper_fp::<7>(4, 0x77);
        let mut b2 = FieldMatrix::<Fp<7>>::zeros(4, 0);
        trsm_upper(a2.submat(.., ..), b2.submat_mut(.., ..));
    }

    #[test]
    fn test_trsm_n_one() {
        let mut a = FieldMatrix::<Fp<7>>::zeros(1, 1);
        a.set(0, 0, Fp::<7>::new(3));
        let mut b = FieldMatrix::<Fp<7>>::zeros(1, 3);
        b.set(0, 0, Fp::<7>::new(6));
        b.set(0, 1, Fp::<7>::new(3));
        b.set(0, 2, Fp::<7>::new(1));
        trsm_upper(a.submat(.., ..), b.submat_mut(.., ..));
        // 6/3=2, 3/3=1, 1/3 = 1·3⁻¹ = 5 mod 7 (since 3·5=15≡1).
        assert_eq!(b.get(0, 0), Fp::<7>::new(2));
        assert_eq!(b.get(0, 1), Fp::<7>::new(1));
        assert_eq!(b.get(0, 2), Fp::<7>::new(5));
    }

    #[test]
    #[should_panic(expected = "trsm_upper: zero pivot")]
    fn test_trsm_upper_singular_panics() {
        let mut a = FieldMatrix::<Fp<7>>::zeros(2, 2);
        a.set(0, 0, Fp::<7>::new(1));
        a.set(0, 1, Fp::<7>::new(2));
        // a.set(1, 1, 0) — singular.
        let mut b = FieldMatrix::<Fp<7>>::zeros(2, 1);
        b.set(0, 0, Fp::<7>::new(1));
        b.set(1, 0, Fp::<7>::new(2));
        trsm_upper(a.submat(.., ..), b.submat_mut(.., ..));
    }

    #[test]
    #[should_panic(expected = "trsm_lower: zero pivot")]
    fn test_trsm_lower_singular_panics() {
        let mut a = FieldMatrix::<Fp<7>>::zeros(2, 2);
        // a.set(0, 0, 0) — singular.
        a.set(1, 0, Fp::<7>::new(2));
        a.set(1, 1, Fp::<7>::new(3));
        let mut b = FieldMatrix::<Fp<7>>::zeros(2, 1);
        b.set(0, 0, Fp::<7>::new(1));
        b.set(1, 0, Fp::<7>::new(2));
        trsm_lower(a.submat(.., ..), b.submat_mut(.., ..));
    }

    fn check_trmm_upper_fp<const P: u64>(m: usize, n: usize, seed: u64) {
        let a = random_upper_fp::<P>(m, seed);
        let b = random_fp::<P>(m, n, seed.wrapping_add(11));
        let expected = gemm(&a, &b);
        let mut got = b.clone();
        trmm_upper(a.submat(.., ..), got.submat_mut(.., ..));
        assert_eq!(got, expected, "trmm_upper m={} n={}", m, n);
    }

    fn check_trmm_lower_fp<const P: u64>(m: usize, n: usize, seed: u64) {
        let a = random_lower_fp::<P>(m, seed);
        let b = random_fp::<P>(m, n, seed.wrapping_add(13));
        let expected = gemm(&a, &b);
        let mut got = b.clone();
        trmm_lower(a.submat(.., ..), got.submat_mut(.., ..));
        assert_eq!(got, expected, "trmm_lower m={} n={}", m, n);
    }

    fn check_trmm_upper_gf2m(m: usize, n: usize, seed: u64) {
        let a = random_upper_gf2m8(m, seed);
        let b = random_gf2m8(m, n, seed.wrapping_add(15));
        let expected = gemm(&a, &b);
        let mut got = b.clone();
        trmm_upper(a.submat(.., ..), got.submat_mut(.., ..));
        assert_eq!(got, expected, "trmm_upper gf2m m={} n={}", m, n);
    }

    fn check_trmm_lower_gf2m(m: usize, n: usize, seed: u64) {
        let a = random_lower_gf2m8(m, seed);
        let b = random_gf2m8(m, n, seed.wrapping_add(17));
        let expected = gemm(&a, &b);
        let mut got = b.clone();
        trmm_lower(a.submat(.., ..), got.submat_mut(.., ..));
        assert_eq!(got, expected, "trmm_lower gf2m m={} n={}", m, n);
    }

    #[test]
    fn test_trmm_upper_small_fp7() {
        for &m in &[1usize, 3, 5, 7, 16, 32, 33, 64] {
            for &n in &[1usize, 3, 5] {
                check_trmm_upper_fp::<7>(m, n, 0x7000 + (m as u64) * 13 + n as u64);
            }
        }
    }

    #[test]
    fn test_trmm_lower_small_fp7() {
        for &m in &[1usize, 3, 5, 7, 16, 32, 33, 64] {
            for &n in &[1usize, 3, 5] {
                check_trmm_lower_fp::<7>(m, n, 0x8000 + (m as u64) * 13 + n as u64);
            }
        }
    }

    #[test]
    fn test_trmm_upper_mersenne_31() {
        for &m in &[16usize, 32, 33, 65] {
            check_trmm_upper_fp::<MERSENNE_31>(m, 4, 0x9000 + m as u64);
        }
    }

    #[test]
    fn test_trmm_lower_mersenne_31() {
        for &m in &[16usize, 32, 33, 65] {
            check_trmm_lower_fp::<MERSENNE_31>(m, 4, 0xA000 + m as u64);
        }
    }

    #[test]
    fn test_trmm_upper_gf2m8() {
        for &m in &[1usize, 3, 16, 33, 65] {
            check_trmm_upper_gf2m(m, 4, 0xB000 + m as u64);
        }
    }

    #[test]
    fn test_trmm_lower_gf2m8() {
        for &m in &[1usize, 3, 16, 33, 65] {
            check_trmm_lower_gf2m(m, 4, 0xC000 + m as u64);
        }
    }

    #[test]
    fn test_trmm_empty() {
        let a = FieldMatrix::<Fp<7>>::zeros(0, 0);
        let mut b = FieldMatrix::<Fp<7>>::zeros(0, 5);
        trmm_upper(a.submat(.., ..), b.submat_mut(.., ..));
        trmm_lower(a.submat(.., ..), b.submat_mut(.., ..));
    }

    fn check_trtri_upper_fp<const P: u64>(m: usize, seed: u64) {
        let a = random_upper_fp::<P>(m, seed);
        let mut a_inv = a.clone();
        trtri_upper(a_inv.submat_mut(.., ..));
        let prod = gemm(&a, &a_inv);
        let id = FieldMatrix::<Fp<P>>::identity(m);
        assert_eq!(prod, id, "trtri_upper A·A⁻¹ = I, m={}", m);
    }

    fn check_trtri_lower_fp<const P: u64>(m: usize, seed: u64) {
        let a = random_lower_fp::<P>(m, seed);
        let mut a_inv = a.clone();
        trtri_lower(a_inv.submat_mut(.., ..));
        let prod = gemm(&a, &a_inv);
        let id = FieldMatrix::<Fp<P>>::identity(m);
        assert_eq!(prod, id, "trtri_lower A·A⁻¹ = I, m={}", m);
    }

    fn check_trtri_upper_gf2m(m: usize, seed: u64) {
        let a = random_upper_gf2m8(m, seed);
        let mut a_inv = a.clone();
        trtri_upper(a_inv.submat_mut(.., ..));
        let prod = gemm(&a, &a_inv);
        let mut id = FieldMatrix::<TriGf2m8>::zeros(m, m);
        for i in 0..m {
            id.set(i, i, TriGf2m8::new([1]));
        }
        assert_eq!(prod, id, "trtri_upper A·A⁻¹ = I gf2m, m={}", m);
    }

    fn check_trtri_lower_gf2m(m: usize, seed: u64) {
        let a = random_lower_gf2m8(m, seed);
        let mut a_inv = a.clone();
        trtri_lower(a_inv.submat_mut(.., ..));
        let prod = gemm(&a, &a_inv);
        let mut id = FieldMatrix::<TriGf2m8>::zeros(m, m);
        for i in 0..m {
            id.set(i, i, TriGf2m8::new([1]));
        }
        assert_eq!(prod, id, "trtri_lower A·A⁻¹ = I gf2m, m={}", m);
    }

    #[test]
    fn test_trtri_upper_small_fp7() {
        for &m in &[1usize, 2, 3, 5, 7, 16, 32, 33, 64] {
            check_trtri_upper_fp::<7>(m, 0xD000 + m as u64);
        }
    }

    #[test]
    fn test_trtri_lower_small_fp7() {
        for &m in &[1usize, 2, 3, 5, 7, 16, 32, 33, 64] {
            check_trtri_lower_fp::<7>(m, 0xE000 + m as u64);
        }
    }

    #[test]
    fn test_trtri_upper_mersenne_31() {
        for &m in &[16usize, 32, 33, 65] {
            check_trtri_upper_fp::<MERSENNE_31>(m, 0xF000 + m as u64);
        }
    }

    #[test]
    fn test_trtri_lower_mersenne_31() {
        for &m in &[16usize, 32, 33, 65] {
            check_trtri_lower_fp::<MERSENNE_31>(m, 0x10000 + m as u64);
        }
    }

    #[test]
    fn test_trtri_upper_gf2m8() {
        for &m in &[1usize, 3, 16, 33, 65] {
            check_trtri_upper_gf2m(m, 0x11000 + m as u64);
        }
    }

    #[test]
    fn test_trtri_lower_gf2m8() {
        for &m in &[1usize, 3, 16, 33, 65] {
            check_trtri_lower_gf2m(m, 0x12000 + m as u64);
        }
    }

    #[test]
    fn test_trtri_empty() {
        let mut a = FieldMatrix::<Fp<7>>::zeros(0, 0);
        trtri_upper(a.submat_mut(.., ..));
        trtri_lower(a.submat_mut(.., ..));
    }

    #[test]
    fn trtri_ignores_opposite_triangle() {
        assert_eq!(triangular_route(9), TriangularRoute::Recursive);
        let mut upper = FieldMatrix::<Fp<7>>::identity(9);
        upper.set(0, 4, Fp::new(1));
        upper.set(1, 0, Fp::new(1));
        let mut lower = upper.transpose();
        let mut expected = upper.clone();
        expected.set(0, 4, Fp::new(6));
        trtri_upper(upper.submat_mut(.., ..));
        trtri_lower(lower.submat_mut(.., ..));
        assert_eq!(upper, expected);
        assert_eq!(lower, expected.transpose());
    }

    #[test]
    fn trtri_ignores_foreign_cells_in_strided_views() {
        use crate::gf2m::Gf2mField;

        let field = Gf2mField::new(4, 0b10011);
        let foreign = Gf2mField::new(4, 0b11001).element(2);
        for n in [TRI_BASE_MAX_DIM, 2 * TRI_BASE_MAX_DIM + 1] {
            let mut upper = FieldMatrix::new(n + 2, n + 3, foreign.clone());
            let mut expected = upper.clone();
            // The all-ones upper triangle inverts to a first difference.
            for i in 0..n {
                for j in i..n {
                    upper.set(i + 1, j + 2, field.one());
                    let value = match j - i {
                        0 => field.one(),
                        1 => -field.one(),
                        _ => field.zero(),
                    };
                    expected.set(i + 1, j + 2, value);
                }
            }
            let mut lower = upper.transpose();
            trtri_upper(upper.submat_mut(1..n + 1, 2..n + 2));
            trtri_lower(lower.submat_mut(2..n + 2, 1..n + 1));
            assert_eq!(upper, expected);
            assert_eq!(lower, expected.transpose());
        }
    }

    #[test]
    #[should_panic(expected = "trtri_upper: A must be square")]
    fn test_trtri_upper_rectangular_panics() {
        trtri_upper(FieldMatrix::<Fp<7>>::zeros(9, 8).submat_mut(.., ..));
    }

    #[test]
    #[should_panic(expected = "trtri_lower: A must be square")]
    fn test_trtri_lower_rectangular_panics() {
        trtri_lower(FieldMatrix::<Fp<7>>::zeros(8, 9).submat_mut(.., ..));
    }

    #[test]
    #[should_panic(expected = "trtri_upper: zero pivot")]
    fn test_trtri_upper_singular_panics() {
        let mut a = FieldMatrix::<Fp<7>>::zeros(2, 2);
        a.set(0, 0, Fp::<7>::new(1));
        a.set(0, 1, Fp::<7>::new(2));
        // a[1, 1] = 0 — singular.
        trtri_upper(a.submat_mut(.., ..));
    }

    #[test]
    #[should_panic(expected = "trtri_lower: zero pivot")]
    fn test_trtri_lower_singular_panics() {
        let mut a = FieldMatrix::<Fp<7>>::zeros(2, 2);
        // a[0, 0] = 0 — singular.
        a.set(1, 0, Fp::<7>::new(2));
        a.set(1, 1, Fp::<7>::new(3));
        trtri_lower(a.submat_mut(.., ..));
    }

    fn check_trtrm_fp<const P: u64>(m: usize, seed: u64) {
        let mut l = random_fp::<P>(m, m, seed);
        for r in 0..m {
            for c in r..m {
                l.set(r, c, Fp::<P>::new(0));
            }
        }
        let u = random_fp::<P>(m, m, seed.wrapping_add(7));
        let mut upper = u.clone();
        for r in 0..m {
            for c in 0..r {
                upper.set(r, c, Fp::<P>::new(0));
            }
        }
        let l_dense = {
            let mut tmp = l.clone();
            for d in 0..m {
                tmp.set(d, d, Fp::<P>::new(1));
            }
            tmp
        };
        let expected = gemm(&upper, &l_dense);
        let mut got = l.clone();
        trtrm(got.submat_mut(.., ..), u.submat(.., ..));
        assert_eq!(got, expected, "trtrm m={}", m);
    }

    fn check_trtrm_gf2m(m: usize, seed: u64) {
        let mut l = random_gf2m8(m, m, seed);
        for r in 0..m {
            for c in r..m {
                l.set(r, c, TriGf2m8::new([0]));
            }
        }
        let mut u = random_gf2m8(m, m, seed.wrapping_add(7));
        for r in 0..m {
            for c in 0..r {
                u.set(r, c, TriGf2m8::new([0]));
            }
        }
        let l_dense = {
            let mut tmp = l.clone();
            for d in 0..m {
                tmp.set(d, d, TriGf2m8::new([1]));
            }
            tmp
        };
        let expected = gemm(&u, &l_dense);
        let mut got = l.clone();
        trtrm(got.submat_mut(.., ..), u.submat(.., ..));
        assert_eq!(got, expected, "trtrm gf2m m={}", m);
    }

    #[test]
    fn test_trtrm_small_fp7() {
        for &m in &[1usize, 2, 3, 5, 7, 16, 32, 33, 64] {
            check_trtrm_fp::<7>(m, 0x13000 + m as u64);
        }
    }

    #[test]
    fn test_trtrm_mersenne_31() {
        for &m in &[16usize, 32, 33, 65] {
            check_trtrm_fp::<MERSENNE_31>(m, 0x14000 + m as u64);
        }
    }

    #[test]
    fn test_trtrm_gf2m8() {
        for &m in &[1usize, 3, 16, 33, 65] {
            check_trtrm_gf2m(m, 0x15000 + m as u64);
        }
    }

    #[test]
    fn test_trtrm_empty() {
        let mut l = FieldMatrix::<Fp<7>>::zeros(0, 0);
        let u = FieldMatrix::<Fp<7>>::zeros(0, 0);
        trtrm(l.submat_mut(.., ..), u.submat(.., ..));
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(8))]

        #[test]
        fn prop_trsm_upper_fp7(m in 1usize..40, n in 1usize..6, seed in 0u64..256) {
            let a = random_upper_fp::<7>(m, seed);
            let b = random_fp::<7>(m, n, seed.wrapping_add(0x71));
            let mut x = b.clone();
            trsm_upper(a.submat(.., ..), x.submat_mut(.., ..));
            let recon = gemm(&a, &x);
            prop_assert_eq!(recon, b);
        }

        #[test]
        fn prop_trsm_lower_fp7(m in 1usize..40, n in 1usize..6, seed in 0u64..256) {
            let a = random_lower_fp::<7>(m, seed);
            let b = random_fp::<7>(m, n, seed.wrapping_add(0x72));
            let mut x = b.clone();
            trsm_lower(a.submat(.., ..), x.submat_mut(.., ..));
            let recon = gemm(&a, &x);
            prop_assert_eq!(recon, b);
        }

        #[test]
        fn prop_trmm_upper_fp31(m in 1usize..40, n in 1usize..6, seed in 0u64..256) {
            let a = random_upper_fp::<MERSENNE_31>(m, seed);
            let b = random_fp::<MERSENNE_31>(m, n, seed.wrapping_add(0x73));
            let expected = gemm(&a, &b);
            let mut got = b.clone();
            trmm_upper(a.submat(.., ..), got.submat_mut(.., ..));
            prop_assert_eq!(got, expected);
        }

        #[test]
        fn prop_trmm_lower_fp31(m in 1usize..40, n in 1usize..6, seed in 0u64..256) {
            let a = random_lower_fp::<MERSENNE_31>(m, seed);
            let b = random_fp::<MERSENNE_31>(m, n, seed.wrapping_add(0x74));
            let expected = gemm(&a, &b);
            let mut got = b.clone();
            trmm_lower(a.submat(.., ..), got.submat_mut(.., ..));
            prop_assert_eq!(got, expected);
        }

        #[test]
        fn prop_trtri_upper_fp7(m in 1usize..40, seed in 0u64..256) {
            let a = random_upper_fp::<7>(m, seed);
            let mut a_inv = a.clone();
            trtri_upper(a_inv.submat_mut(.., ..));
            let prod = gemm(&a, &a_inv);
            let id = FieldMatrix::<Fp<7>>::identity(m);
            prop_assert_eq!(prod, id);
        }

        #[test]
        fn prop_trtri_lower_fp7(m in 1usize..40, seed in 0u64..256) {
            let a = random_lower_fp::<7>(m, seed);
            let mut a_inv = a.clone();
            trtri_lower(a_inv.submat_mut(.., ..));
            let prod = gemm(&a, &a_inv);
            let id = FieldMatrix::<Fp<7>>::identity(m);
            prop_assert_eq!(prod, id);
        }

        #[test]
        fn prop_trtrm_fp7(m in 1usize..40, seed in 0u64..256) {
            let mut l = random_fp::<7>(m, m, seed);
            for r in 0..m {
                for c in r..m {
                    l.set(r, c, Fp::<7>::new(0));
                }
            }
            let mut u = random_fp::<7>(m, m, seed.wrapping_add(0x75));
            for r in 0..m {
                for c in 0..r {
                    u.set(r, c, Fp::<7>::new(0));
                }
            }
            let l_dense = {
                let mut tmp = l.clone();
                for d in 0..m {
                    tmp.set(d, d, Fp::<7>::new(1));
                }
                tmp
            };
            let expected = gemm(&u, &l_dense);
            let mut got = l.clone();
            trtrm(got.submat_mut(.., ..), u.submat(.., ..));
            prop_assert_eq!(got, expected);
        }

        #[test]
        fn prop_trtrm_gf2m8(m in 1usize..30, seed in 0u64..128) {
            let mut l = random_gf2m8(m, m, seed);
            for r in 0..m {
                for c in r..m {
                    l.set(r, c, TriGf2m8::new([0]));
                }
            }
            let mut u = random_gf2m8(m, m, seed.wrapping_add(0x76));
            for r in 0..m {
                for c in 0..r {
                    u.set(r, c, TriGf2m8::new([0]));
                }
            }
            let l_dense = {
                let mut tmp = l.clone();
                for d in 0..m {
                    tmp.set(d, d, TriGf2m8::new([1]));
                }
                tmp
            };
            let expected = gemm(&u, &l_dense);
            let mut got = l.clone();
            trtrm(got.submat_mut(.., ..), u.submat(.., ..));
            prop_assert_eq!(got, expected);
        }
    }

    const TRSM_BOUNDARY_LENS: &[usize] = &[1, 15, 16, 17, 63, 64, 65];

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(8))]

        #[test]
        fn prop_blocked_trsm_upper_boundary_sweep_fp7(seed in 0u64..1_000_000) {
            for &m in TRSM_BOUNDARY_LENS {
                for &n_rhs in TRSM_BOUNDARY_LENS {
                    let mseed = seed
                        .wrapping_add((m as u64).wrapping_mul(0x9E37_79B9))
                        .wrapping_add((n_rhs as u64).wrapping_mul(0x517C_C1B7));
                    let a = random_upper_fp::<7>(m, mseed);
                    let b = random_fp::<7>(m, n_rhs, mseed.wrapping_add(0xB1));
                    let mut x_scalar = b.clone();
                    trsm_upper(a.submat(.., ..), x_scalar.submat_mut(.., ..));
                    let mut x_blocked = b.clone();
                    trsm_upper_blocked(a.submat(.., ..), x_blocked.submat_mut(.., ..), TRSM_BLOCKED_PANEL_SIZE);
                    proptest::prop_assert_eq!(&x_blocked, &x_scalar,
                        "upper Fp<7> mismatch m={} n_rhs={}", m, n_rhs);
                }
            }
        }

        #[test]
        fn prop_blocked_trsm_lower_boundary_sweep_fp7(seed in 0u64..1_000_000) {
            for &m in TRSM_BOUNDARY_LENS {
                for &n_rhs in TRSM_BOUNDARY_LENS {
                    let mseed = seed
                        .wrapping_add((m as u64).wrapping_mul(0x9E37_79B9))
                        .wrapping_add((n_rhs as u64).wrapping_mul(0x517C_C1B7));
                    let a = random_lower_fp::<7>(m, mseed);
                    let b = random_fp::<7>(m, n_rhs, mseed.wrapping_add(0xB2));
                    let mut x_scalar = b.clone();
                    trsm_lower(a.submat(.., ..), x_scalar.submat_mut(.., ..));
                    let mut x_blocked = b.clone();
                    trsm_lower_blocked(a.submat(.., ..), x_blocked.submat_mut(.., ..), TRSM_BLOCKED_PANEL_SIZE);
                    proptest::prop_assert_eq!(&x_blocked, &x_scalar,
                        "lower Fp<7> mismatch m={} n_rhs={}", m, n_rhs);
                }
            }
        }

        #[test]
        fn prop_blocked_trsm_upper_boundary_sweep_fp31(seed in 0u64..1_000_000) {
            for &m in TRSM_BOUNDARY_LENS {
                for &n_rhs in TRSM_BOUNDARY_LENS {
                    let mseed = seed
                        .wrapping_add((m as u64).wrapping_mul(0x9E37_79B9))
                        .wrapping_add((n_rhs as u64).wrapping_mul(0x517C_C1B7));
                    let a = random_upper_fp::<31>(m, mseed);
                    let b = random_fp::<31>(m, n_rhs, mseed.wrapping_add(0xB3));
                    let mut x_scalar = b.clone();
                    trsm_upper(a.submat(.., ..), x_scalar.submat_mut(.., ..));
                    let mut x_blocked = b.clone();
                    trsm_upper_blocked(a.submat(.., ..), x_blocked.submat_mut(.., ..), TRSM_BLOCKED_PANEL_SIZE);
                    proptest::prop_assert_eq!(&x_blocked, &x_scalar,
                        "upper Fp<31> mismatch m={} n_rhs={}", m, n_rhs);
                }
            }
        }

        #[test]
        fn prop_blocked_trsm_lower_boundary_sweep_fp31(seed in 0u64..1_000_000) {
            for &m in TRSM_BOUNDARY_LENS {
                for &n_rhs in TRSM_BOUNDARY_LENS {
                    let mseed = seed
                        .wrapping_add((m as u64).wrapping_mul(0x9E37_79B9))
                        .wrapping_add((n_rhs as u64).wrapping_mul(0x517C_C1B7));
                    let a = random_lower_fp::<31>(m, mseed);
                    let b = random_fp::<31>(m, n_rhs, mseed.wrapping_add(0xB4));
                    let mut x_scalar = b.clone();
                    trsm_lower(a.submat(.., ..), x_scalar.submat_mut(.., ..));
                    let mut x_blocked = b.clone();
                    trsm_lower_blocked(a.submat(.., ..), x_blocked.submat_mut(.., ..), TRSM_BLOCKED_PANEL_SIZE);
                    proptest::prop_assert_eq!(&x_blocked, &x_scalar,
                        "lower Fp<31> mismatch m={} n_rhs={}", m, n_rhs);
                }
            }
        }

        #[test]
        fn prop_blocked_trsm_upper_boundary_sweep_fp127(seed in 0u64..1_000_000) {
            for &m in TRSM_BOUNDARY_LENS {
                for &n_rhs in TRSM_BOUNDARY_LENS {
                    let mseed = seed
                        .wrapping_add((m as u64).wrapping_mul(0x9E37_79B9))
                        .wrapping_add((n_rhs as u64).wrapping_mul(0x517C_C1B7));
                    let a = random_upper_fp::<127>(m, mseed);
                    let b = random_fp::<127>(m, n_rhs, mseed.wrapping_add(0xB5));
                    let mut x_scalar = b.clone();
                    trsm_upper(a.submat(.., ..), x_scalar.submat_mut(.., ..));
                    let mut x_blocked = b.clone();
                    trsm_upper_blocked(a.submat(.., ..), x_blocked.submat_mut(.., ..), TRSM_BLOCKED_PANEL_SIZE);
                    proptest::prop_assert_eq!(&x_blocked, &x_scalar,
                        "upper Fp<127> mismatch m={} n_rhs={}", m, n_rhs);
                }
            }
        }

        #[test]
        fn prop_blocked_trsm_lower_boundary_sweep_fp127(seed in 0u64..1_000_000) {
            for &m in TRSM_BOUNDARY_LENS {
                for &n_rhs in TRSM_BOUNDARY_LENS {
                    let mseed = seed
                        .wrapping_add((m as u64).wrapping_mul(0x9E37_79B9))
                        .wrapping_add((n_rhs as u64).wrapping_mul(0x517C_C1B7));
                    let a = random_lower_fp::<127>(m, mseed);
                    let b = random_fp::<127>(m, n_rhs, mseed.wrapping_add(0xB6));
                    let mut x_scalar = b.clone();
                    trsm_lower(a.submat(.., ..), x_scalar.submat_mut(.., ..));
                    let mut x_blocked = b.clone();
                    trsm_lower_blocked(a.submat(.., ..), x_blocked.submat_mut(.., ..), TRSM_BLOCKED_PANEL_SIZE);
                    proptest::prop_assert_eq!(&x_blocked, &x_scalar,
                        "lower Fp<127> mismatch m={} n_rhs={}", m, n_rhs);
                }
            }
        }

        #[test]
        fn prop_blocked_trsm_upper_boundary_sweep_fp241(seed in 0u64..1_000_000) {
            for &m in TRSM_BOUNDARY_LENS {
                for &n_rhs in TRSM_BOUNDARY_LENS {
                    let mseed = seed
                        .wrapping_add((m as u64).wrapping_mul(0x9E37_79B9))
                        .wrapping_add((n_rhs as u64).wrapping_mul(0x517C_C1B7));
                    let a = random_upper_fp::<241>(m, mseed);
                    let b = random_fp::<241>(m, n_rhs, mseed.wrapping_add(0xB7));
                    let mut x_scalar = b.clone();
                    trsm_upper(a.submat(.., ..), x_scalar.submat_mut(.., ..));
                    let mut x_blocked = b.clone();
                    trsm_upper_blocked(a.submat(.., ..), x_blocked.submat_mut(.., ..), TRSM_BLOCKED_PANEL_SIZE);
                    proptest::prop_assert_eq!(&x_blocked, &x_scalar,
                        "upper Fp<241> mismatch m={} n_rhs={}", m, n_rhs);
                }
            }
        }

        #[test]
        fn prop_blocked_trsm_lower_boundary_sweep_fp241(seed in 0u64..1_000_000) {
            for &m in TRSM_BOUNDARY_LENS {
                for &n_rhs in TRSM_BOUNDARY_LENS {
                    let mseed = seed
                        .wrapping_add((m as u64).wrapping_mul(0x9E37_79B9))
                        .wrapping_add((n_rhs as u64).wrapping_mul(0x517C_C1B7));
                    let a = random_lower_fp::<241>(m, mseed);
                    let b = random_fp::<241>(m, n_rhs, mseed.wrapping_add(0xB8));
                    let mut x_scalar = b.clone();
                    trsm_lower(a.submat(.., ..), x_scalar.submat_mut(.., ..));
                    let mut x_blocked = b.clone();
                    trsm_lower_blocked(a.submat(.., ..), x_blocked.submat_mut(.., ..), TRSM_BLOCKED_PANEL_SIZE);
                    proptest::prop_assert_eq!(&x_blocked, &x_scalar,
                        "lower Fp<241> mismatch m={} n_rhs={}", m, n_rhs);
                }
            }
        }

        #[test]
        fn prop_blocked_trsm_upper_boundary_sweep_fp251(seed in 0u64..1_000_000) {
            for &m in TRSM_BOUNDARY_LENS {
                for &n_rhs in TRSM_BOUNDARY_LENS {
                    let mseed = seed
                        .wrapping_add((m as u64).wrapping_mul(0x9E37_79B9))
                        .wrapping_add((n_rhs as u64).wrapping_mul(0x517C_C1B7));
                    let a = random_upper_fp::<251>(m, mseed);
                    let b = random_fp::<251>(m, n_rhs, mseed.wrapping_add(0xB9));
                    let mut x_scalar = b.clone();
                    trsm_upper(a.submat(.., ..), x_scalar.submat_mut(.., ..));
                    let mut x_blocked = b.clone();
                    trsm_upper_blocked(a.submat(.., ..), x_blocked.submat_mut(.., ..), TRSM_BLOCKED_PANEL_SIZE);
                    proptest::prop_assert_eq!(&x_blocked, &x_scalar,
                        "upper Fp<251> mismatch m={} n_rhs={}", m, n_rhs);
                }
            }
        }

        #[test]
        fn prop_blocked_trsm_lower_boundary_sweep_fp251(seed in 0u64..1_000_000) {
            for &m in TRSM_BOUNDARY_LENS {
                for &n_rhs in TRSM_BOUNDARY_LENS {
                    let mseed = seed
                        .wrapping_add((m as u64).wrapping_mul(0x9E37_79B9))
                        .wrapping_add((n_rhs as u64).wrapping_mul(0x517C_C1B7));
                    let a = random_lower_fp::<251>(m, mseed);
                    let b = random_fp::<251>(m, n_rhs, mseed.wrapping_add(0xBA));
                    let mut x_scalar = b.clone();
                    trsm_lower(a.submat(.., ..), x_scalar.submat_mut(.., ..));
                    let mut x_blocked = b.clone();
                    trsm_lower_blocked(a.submat(.., ..), x_blocked.submat_mut(.., ..), TRSM_BLOCKED_PANEL_SIZE);
                    proptest::prop_assert_eq!(&x_blocked, &x_scalar,
                        "lower Fp<251> mismatch m={} n_rhs={}", m, n_rhs);
                }
            }
        }

        #[test]
        fn prop_blocked_trsm_upper_boundary_sweep_fp65521(seed in 0u64..1_000_000) {
            for &m in TRSM_BOUNDARY_LENS {
                for &n_rhs in TRSM_BOUNDARY_LENS {
                    let mseed = seed
                        .wrapping_add((m as u64).wrapping_mul(0x9E37_79B9))
                        .wrapping_add((n_rhs as u64).wrapping_mul(0x517C_C1B7));
                    let a = random_upper_fp::<65521>(m, mseed);
                    let b = random_fp::<65521>(m, n_rhs, mseed.wrapping_add(0xBB));
                    let mut x_scalar = b.clone();
                    trsm_upper(a.submat(.., ..), x_scalar.submat_mut(.., ..));
                    let mut x_blocked = b.clone();
                    trsm_upper_blocked(a.submat(.., ..), x_blocked.submat_mut(.., ..), TRSM_BLOCKED_PANEL_SIZE);
                    proptest::prop_assert_eq!(&x_blocked, &x_scalar,
                        "upper Fp<65521> mismatch m={} n_rhs={}", m, n_rhs);
                }
            }
        }

        #[test]
        fn prop_blocked_trsm_lower_boundary_sweep_fp65521(seed in 0u64..1_000_000) {
            for &m in TRSM_BOUNDARY_LENS {
                for &n_rhs in TRSM_BOUNDARY_LENS {
                    let mseed = seed
                        .wrapping_add((m as u64).wrapping_mul(0x9E37_79B9))
                        .wrapping_add((n_rhs as u64).wrapping_mul(0x517C_C1B7));
                    let a = random_lower_fp::<65521>(m, mseed);
                    let b = random_fp::<65521>(m, n_rhs, mseed.wrapping_add(0xBC));
                    let mut x_scalar = b.clone();
                    trsm_lower(a.submat(.., ..), x_scalar.submat_mut(.., ..));
                    let mut x_blocked = b.clone();
                    trsm_lower_blocked(a.submat(.., ..), x_blocked.submat_mut(.., ..), TRSM_BLOCKED_PANEL_SIZE);
                    proptest::prop_assert_eq!(&x_blocked, &x_scalar,
                        "lower Fp<65521> mismatch m={} n_rhs={}", m, n_rhs);
                }
            }
        }
    }

    #[test]
    fn test_view_helpers_roundtrip() {
        let m = FieldMatrix::<Fp<7>>::identity(3);
        let v = m.submat(.., ..);
        let owned = v.to_owned();
        assert_eq!(owned, m);
    }

    // Budgets hold with no tuning profile installed. A public entry runs on the
    // calling thread's retained elimination workspace. On that lent path the
    // counted buffers are the one transposed-operand buffer every GEMM fills
    // and, for `trtri`, its chain scratch. Each grows at most once per
    // recursion level with a GEMM node, since a level bounds the shapes it
    // requests; a warm call of the same shape allocates nothing.
    use crate::field::matrix::{fieldmatrix_new_count, reset_fieldmatrix_new_count};
    use serial_test::serial;

    /// The transposed-operand buffer of the lent GEMMs.
    const TRANSPOSE: u64 = 1;
    /// `trtri`'s transposed-operand buffer and chain scratch.
    const TRANSPOSE_AND_CHAIN: u64 = 2;
    /// GEMM levels for m = 65: nodes of sizes 65, 32/33, 16/17 and 8/9.
    const LEVELS_AT_65: u64 = 4;
    /// GEMM levels for m = 64: nodes of sizes 64, 32 and 16.
    const LEVELS_AT_64: u64 = 3;

    /// Asserts that a cold `run` makes between one and `buffers · levels`
    /// FieldMatrix-class allocations and a warm one none.
    fn assert_cold_budget_warm_free(buffers: u64, levels: u64, mut run: impl FnMut()) {
        crate::field::panel_gemm::release_thread_scratch();
        let [cold, warm] = [(); 2].map(|()| {
            reset_fieldmatrix_new_count();
            run();
            fieldmatrix_new_count()
        });
        let budget = buffers * levels;
        assert!((1..=budget).contains(&cold), "cold {cold} over {budget}");
        assert_eq!(warm, 0);
    }

    #[test]
    #[serial]
    fn test_trsm_zero_allocation() {
        let (m, n) = (65, 6);
        let b = random_fp::<MERSENNE_31>(m, n, 0xA0FD);
        let a = random_upper_fp::<MERSENNE_31>(m, 0xA0FC);
        let mut x = b.clone();
        assert_cold_budget_warm_free(TRANSPOSE, LEVELS_AT_65, || {
            trsm_upper(a.submat(.., ..), x.submat_mut(.., ..))
        });
        let a = random_lower_fp::<MERSENNE_31>(m, 0xA0FE);
        let mut x = b.clone();
        assert_cold_budget_warm_free(TRANSPOSE, LEVELS_AT_65, || {
            trsm_lower(a.submat(.., ..), x.submat_mut(.., ..))
        });
    }

    #[test]
    #[serial]
    fn test_trmm_zero_allocation() {
        let (m, n) = (65, 6);
        let b = random_fp::<MERSENNE_31>(m, n, 0xA1FD);
        let a = random_upper_fp::<MERSENNE_31>(m, 0xA1FC);
        let mut x = b.clone();
        assert_cold_budget_warm_free(TRANSPOSE, LEVELS_AT_65, || {
            trmm_upper(a.submat(.., ..), x.submat_mut(.., ..))
        });
        let a = random_lower_fp::<MERSENNE_31>(m, 0xA1FE);
        let mut x = b.clone();
        assert_cold_budget_warm_free(TRANSPOSE, LEVELS_AT_65, || {
            trmm_lower(a.submat(.., ..), x.submat_mut(.., ..))
        });
    }

    #[test]
    #[serial]
    fn test_trtri_allocation_budget() {
        let m = 64;
        let mut a = random_upper_fp::<MERSENNE_31>(m, 0xA2FC);
        assert_cold_budget_warm_free(TRANSPOSE_AND_CHAIN, LEVELS_AT_64, || {
            trtri_upper(a.submat_mut(.., ..))
        });
        let mut a = random_lower_fp::<MERSENNE_31>(m, 0xA2FD);
        assert_cold_budget_warm_free(TRANSPOSE_AND_CHAIN, LEVELS_AT_64, || {
            trtri_lower(a.submat_mut(.., ..))
        });
    }

    #[test]
    #[serial]
    fn test_trtri_at_threshold_one_allocation() {
        let m = TRI_BASE_MAX_DIM;
        let a = random_upper_fp::<MERSENNE_31>(m, 0xA3FC);
        let mut a_inv = a.clone();
        reset_fieldmatrix_new_count();
        trtri_upper(a_inv.submat_mut(.., ..));
        let allocs = fieldmatrix_new_count();
        assert_eq!(
            allocs, 1,
            "trtri_upper at base-case size (m={}) expected 1 FieldMatrix::new \
             (the inv buffer; column-by-column writes scalars in place); got {}",
            m, allocs
        );
    }

    #[test]
    #[serial]
    fn test_trtrm_allocation_budget() {
        let m = 64;
        let mut l = random_fp::<MERSENNE_31>(m, m, 0xA4FC);
        for r in 0..m {
            for c in r..m {
                l.set(r, c, Fp::<MERSENNE_31>::new(0));
            }
        }
        let mut u = random_fp::<MERSENNE_31>(m, m, 0xA4FD);
        for r in 0..m {
            for c in 0..r {
                u.set(r, c, Fp::<MERSENNE_31>::new(0));
            }
        }
        assert_cold_budget_warm_free(TRANSPOSE, LEVELS_AT_64, || {
            trtrm(l.submat_mut(.., ..), u.submat(.., ..))
        });
    }

    #[test]
    fn test_recursive_split_just_above_threshold() {
        let m = TRI_BASE_MAX_DIM + 1;
        check_trsm_upper_fp::<MERSENNE_31>(m, 4, 0xABCD);
        check_trsm_lower_fp::<MERSENNE_31>(m, 4, 0xABCE);
        check_trmm_upper_fp::<MERSENNE_31>(m, 4, 0xABCF);
        check_trmm_lower_fp::<MERSENNE_31>(m, 4, 0xABD0);
        check_trtri_upper_fp::<MERSENNE_31>(m, 0xABD1);
        check_trtri_lower_fp::<MERSENNE_31>(m, 0xABD2);
        check_trtrm_fp::<MERSENNE_31>(m, 0xABD3);
    }
}

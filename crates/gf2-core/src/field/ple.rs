//! PLE decomposition `P · L · E = A` over an arbitrary [`FiniteField`]
//! (`@/citation/DumasPernet2012` §2.2, alg. 2.5) and the row-echelon, RREF,
//! rank and nullspace operations derived from it.

use super::matrix::{SchurProduct, UpdateBuffers, UpdateWorkspace};
use super::panel_gemm::WorkspacePart;
use super::resources::resolve_in_place;
#[cfg(test)]
use super::resources::TableKind;
#[cfg(not(verify_lean))]
use super::FlatPresentation;
use crate::alg::rref::Rref;
#[cfg(test)]
use crate::field::matrix::gemm_sub_into_view;
use crate::field::matrix::{
    gemm_sub_with_workspace, FieldMatrix, MatView, MatViewMut, ObservationPolicy,
    RecordObservations,
};
use crate::field::triangular::{
    trsm_lower_with_policy, trsm_lower_with_product, trsm_upper_with_policy,
};
use crate::field::vec::{scale_slice, FieldVec};
use crate::field::{FiniteField, PlePanelLane};
use crate::reference::{BackSubstitution, Routes};
use crate::tuning;

/// Conservative default for `ple.scalar_base_max_cols()`: the widest column
/// window [`FieldMatrix::ple`]'s block-recursive driver hands to the direct
/// column-by-column base case.
pub(crate) const PLE_SCALAR_BASE_MAX_COLS_DEFAULT: usize = 1;

/// A held rank-revealing decomposition `A = P · L · E`.
///
/// The input buffer stores the echelon rows and the lower factor's
/// multipliers. Factoring once amortizes elimination across right-hand sides.
///
/// ```
/// use gf2_core::{BitMatrix, BitVec};
///
/// let mut a = BitMatrix::identity(3);
/// a.set(1, 0, true);
/// let factors = a.clone().ple();
/// for rhs in [BitVec::ones(3), BitVec::from_words(vec![1], 3)] {
///     let solution = factors.solve(&rhs).unwrap();
///     assert_eq!(&a * &solution, rhs);
/// }
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ple<M> {
    pub(crate) matrix: M,
    /// Row i in the working order came from this row of the input.
    pub(crate) rows: Permutation,
    pub(crate) pivots: Vec<usize>,
}

impl<M> Ple<M> {
    /// Returns the rank in constant time.
    pub fn rank(&self) -> usize {
        self.pivots.len()
    }
}

/// A row permutation produced by [`FieldMatrix::ple`], stored as a
/// destination → source index vector: applying it to `A` yields `B` with
/// `B[i, *] = A[perm[i], *]`, that is `B = P · A` for `P[i, perm[i]] = 1`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Permutation {
    perm: Vec<usize>,
}

impl Permutation {
    /// The identity on `n` rows, stored as the index vector `0..n`.
    pub fn identity(n: usize) -> Self {
        Self {
            perm: (0..n).collect(),
        }
    }

    /// Builds a permutation from a destination → source index vector.
    ///
    /// # Panics
    ///
    /// In debug builds, panics if `perm` is not a permutation of
    /// `0..perm.len()`; release builds trust the caller.
    pub fn from_indices(perm: Vec<usize>) -> Self {
        if cfg!(debug_assertions) {
            let n = perm.len();
            let mut seen = vec![false; n];
            for &i in &perm {
                assert!(
                    i < n,
                    "Permutation::from_indices: index {} out of bounds (len={})",
                    i,
                    n
                );
                assert!(!seen[i], "Permutation::from_indices: duplicate index {}", i);
                seen[i] = true;
            }
        }
        Self { perm }
    }

    /// `indices()[i]` is the source row that lands at destination row `i`.
    pub fn indices(&self) -> &[usize] {
        &self.perm
    }

    /// Number of rows the permutation acts on.
    pub fn len(&self) -> usize {
        self.perm.len()
    }

    /// Returns `true` if this permutation has length zero.
    pub fn is_empty(&self) -> bool {
        self.perm.is_empty()
    }

    /// The permutation `Q` with `Q.indices()[self.indices()[i]] == i`.
    pub fn inverse(&self) -> Permutation {
        let n = self.perm.len();
        let mut inv = vec![0usize; n];
        for (i, &j) in self.perm.iter().enumerate() {
            inv[j] = i;
        }
        Permutation { perm: inv }
    }

    /// Returns `P · m`: output row `i` is row `self.indices()[i]` of `m`.
    ///
    /// # Panics
    ///
    /// Panics if `m.rows() != self.len()`.
    pub fn apply<F: FiniteField>(&self, m: &FieldMatrix<F>) -> FieldMatrix<F> {
        assert_eq!(
            m.rows(),
            self.perm.len(),
            "Permutation::apply: rows ({}) must equal permutation length ({})",
            m.rows(),
            self.perm.len()
        );
        let (r, c) = m.shape();
        if r == 0 || c == 0 {
            return zero_matrix_like(r, c, m);
        }
        let mut out = zero_matrix_like(r, c, m);
        for (i, &src) in self.perm[..r].iter().enumerate() {
            for j in 0..c {
                out.set(i, j, m.get(src, j));
            }
        }
        out
    }
}

fn zero_matrix_like<F: FiniteField>(
    r: usize,
    c: usize,
    template: &FieldMatrix<F>,
) -> FieldMatrix<F> {
    if r == 0 || c == 0 {
        // Empty FieldMatrix: zero-storage, doesn't read any cell. Prefer
        // a template witness when present, then ConstField's zero hint,
        // otherwise build raw empty storage for runtime-context fields.
        let zero = if !template.is_empty() {
            template.get(0, 0).zero_like()
        } else if let Some(z) = F::zero_hint() {
            z
        } else {
            return FieldMatrix::from_raw_parts(r, c, FieldVec::new());
        };
        return FieldMatrix::new(r, c, zero);
    }
    let zero = template.get(0, 0).zero_like();
    FieldMatrix::new(r, c, zero)
}

/// The recursive TRSM and Schur update use disjoint storage.
struct PleUpdate<'a, 'p, F: FiniteField> {
    block: &'a mut FieldMatrix<F>,
    updates: &'a mut UpdateWorkspace<'p, F>,
}

/// Work shared by PLE and its echelon reductions.
pub(super) struct PleWorkspace<F: FiniteField> {
    pub(super) upper: FieldMatrix<F>,
    pub(super) block: FieldMatrix<F>,
    pub(super) perm: Vec<usize>,
    pivots: Vec<usize>,
}

impl<F: FiniteField> Default for PleWorkspace<F> {
    fn default() -> Self {
        Self {
            upper: FieldMatrix::empty_scratch(),
            block: FieldMatrix::empty_scratch(),
            perm: Vec::new(),
            pivots: Vec::new(),
        }
    }
}

pub(super) struct EliminationWorkspace<F: FiniteField> {
    pub(super) ple: PleWorkspace<F>,
    pub(super) updates: UpdateBuffers<F>,
}

impl<F: FiniteField> Default for EliminationWorkspace<F> {
    fn default() -> Self {
        Self {
            ple: PleWorkspace::default(),
            updates: UpdateBuffers::default(),
        }
    }
}

#[cfg(not(verify_lean))]
impl<F: FiniteField> super::panel_gemm::RetainedWorkspace for EliminationWorkspace<F> {
    fn idle_buffer_bytes(&mut self) -> usize {
        let ple = &mut self.ple;
        (ple.perm.capacity() + ple.pivots.capacity()) * size_of::<usize>()
            + ple.upper.idle_bytes()
            + ple.block.idle_bytes()
            + self.updates.idle_bytes()
    }
}

impl<F: FiniteField> EliminationWorkspace<F> {
    pub(super) fn with<R>(
        f: impl FnOnce(&mut PleWorkspace<F>, &mut UpdateWorkspace<'_, F>) -> R,
    ) -> R {
        #[cfg(not(verify_lean))]
        {
            super::panel_gemm::with_retained_workspace(
                tuning::active().gemm().panel_workspace_limit(),
                |w| {
                    let (elim, panels, fields) = w.elimination();
                    elim.run(panels, fields, f)
                },
            )
        }
        #[cfg(verify_lean)]
        Self::with_local(f)
    }

    pub(super) fn with_local<R>(
        f: impl FnOnce(&mut PleWorkspace<F>, &mut UpdateWorkspace<'_, F>) -> R,
    ) -> R {
        Self::default().run(
            &mut WorkspacePart::default(),
            &mut WorkspacePart::default(),
            f,
        )
    }

    fn run<R>(
        &mut self,
        panels: &mut WorkspacePart,
        fields: &mut WorkspacePart,
        f: impl FnOnce(&mut PleWorkspace<F>, &mut UpdateWorkspace<'_, F>) -> R,
    ) -> R {
        f(
            &mut self.ple,
            &mut UpdateWorkspace {
                buffers: &mut self.updates,
                panels,
                fields,
            },
        )
    }
}

#[inline]
fn scale_pivot_column<F: FiniteField>(a: &mut MatViewMut<'_, F>, rank: usize, col: usize, inv: &F) {
    let (data, stride, row_offset, col_offset, rows, _) = a.raw_parts_mut();
    if rank + 1 == rows {
        return;
    }
    let col = col_offset + col;
    let first = (row_offset + rank + 1) * stride + col;
    let last = (row_offset + rows - 1) * stride + col;
    // Ending at the last selected entry leaves full strides in the prefix.
    let (last, prefix) = data[first..=last].split_last_mut().unwrap();
    for row in prefix.chunks_exact_mut(stride) {
        row[0] *= inv;
    }
    *last *= inv;
}

#[inline]
fn scale_pivot_rows<F: FiniteField>(
    x: &mut FieldMatrix<F>,
    e: &mut FieldMatrix<F>,
    row: usize,
    inv: &F,
) {
    scale_slice(e.row_mut(row), inv);
    scale_slice(x.row_mut(row), inv);
}

/// Direct column-by-column elimination of the column window
/// `[col_lo, col_hi)`, the [`PleBaseRoute::ScalarBase`] arm, in the compact
/// storage of [`split_compact`]. Returns the number of pivots found.
fn ple_base_direct<F: FiniteField>(
    a: &mut MatViewMut<'_, F>,
    col_lo: usize,
    col_hi: usize,
    perm: &mut [usize],
    pivot_cols: &mut Vec<usize>,
    #[cfg_attr(verify_lean, allow(unused_variables))] buffers: Option<&UpdateBuffers<F>>,
) -> usize {
    let m = a.rows();
    let zero = a.get(0, col_lo).zero_like();
    let mut rank = 0usize; // next available pivot row

    for col in col_lo..col_hi {
        if rank >= m {
            break;
        }
        let mut pivot_row: Option<usize> = None;
        // Full equality, not `is_zero`: a zero of another field becomes the
        // pivot and panics below.
        for i in rank..m {
            if *a.entry(i, col) != zero {
                pivot_row = Some(i);
                break;
            }
        }
        let Some(p) = pivot_row else {
            continue;
        };

        // A full-row swap keeps the already-processed columns consistent
        // with `perm`.
        if p != rank {
            a.swap_rows(rank, p);
            perm.swap(rank, p);
        }

        // `a[rank, col]` keeps the pivot (E's entry); the rows below become
        // L's multipliers.
        let pivot = a.get(rank, col);
        #[cfg(not(verify_lean))]
        let inverse = buffers.and_then(|b| b.pivot_inverse(&pivot));
        #[cfg(verify_lean)]
        let inverse = None;
        let inv = inverse.or_else(|| pivot.inv()).unwrap_or_else(|| {
            panic!("ple_base_direct: pivot a[{rank}, {col}] failed to invert (zero pivot)")
        });
        scale_pivot_column(a, rank, col, &inv);

        for c in (col + 1)..col_hi {
            let pivot_c = a.get(rank, c);
            if pivot_c == zero {
                continue;
            }
            for k in (rank + 1)..m {
                let mult = a.get(k, col);
                let v = a.get(k, c) - mult.clone() * pivot_c.clone();
                a.set(k, c, v);
            }
        }

        // `split_compact` reads `pivot_cols` instead of rescanning for pivots.
        pivot_cols.push(col);
        rank += 1;
    }

    rank
}

// The PLE records belong to the calling thread, which runs the whole
// factorization, its panel walk included.
#[cfg(any(test, feature = "test-support"))]
std::thread_local! {
    /// Widest column window handed to the panel kernel since the last
    /// [`reset_max_effective_panel_dispatch_cols`] call. Zero means "none".
    /// Route-observation tests read this to prove the installed per-lane
    /// ceiling bounds every panel dispatch, including the sub-panels the
    /// recursive splitter produces — output equality cannot show that.
    // Restored by field::matrix::observation_cells.
    pub(crate) static MAX_EFFECTIVE_PANEL_DISPATCH_COLS: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
    /// Resolved `ple.scalar_base_max_cols()` and top-level route of the last
    /// factorization.
    // Restored by field::matrix::observation_cells.
    pub(crate) static LAST_EFFECTIVE_PLE_BASE_ROUTE: std::cell::Cell<Option<(usize, PleBaseRoute)>> =
        const { std::cell::Cell::new(None) };
}

/// Reads the widest panel-kernel dispatch window of the calling thread's
/// factorizations since the last reset.
#[cfg(any(test, feature = "test-support"))]
#[must_use]
pub fn max_effective_panel_dispatch_cols() -> Option<usize> {
    match MAX_EFFECTIVE_PANEL_DISPATCH_COLS.get() {
        0 => None,
        w => Some(w),
    }
}

/// Clears the calling thread's [`max_effective_panel_dispatch_cols`].
#[cfg(any(test, feature = "test-support"))]
pub fn reset_max_effective_panel_dispatch_cols() {
    MAX_EFFECTIVE_PANEL_DISPATCH_COLS.set(0);
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn record_ple_panel_cols(cols: usize) {
    MAX_EFFECTIVE_PANEL_DISPATCH_COLS.set(MAX_EFFECTIVE_PANEL_DISPATCH_COLS.get().max(cols));
}

/// A full-rank leading square contains the same first-available pivots as
/// the whole panel. Share the inverse of its upper factor across the remaining
/// rows. A missing pivot leaves the input untouched for the full scan.
fn try_tall_byte_panel<F: FiniteField, O: ObservationPolicy>(
    choice: Routes,
    a: &mut MatViewMut<'_, F>,
    cols: std::ops::Range<usize>,
    perm: &mut [usize],
    pivots: &mut Vec<usize>,
    work: &mut PleUpdate<'_, '_, F>,
) -> Option<usize> {
    use gf2_kernels_simd::{fp_small_f32::N_R, fp_small_ple::PANEL_SCRATCH_COLS};
    let n = cols.len();
    // Require a column tile and at least another square to amortize the solve.
    if !(N_R..=PANEL_SCRATCH_COLS).contains(&n) || a.rows() < 2 * n {
        return None;
    }
    let zero = a.get(0, cols.start).zero_like();
    let mut order = std::array::from_fn::<_, PANEL_SCRATCH_COLS, _>(|i| i);
    let order = &mut order[..n];
    let start = pivots.len();
    work.block.refill(a.rows() + n, n, zero.clone());
    let (mut head, rest) = work.block.submat_mut(.., ..).split_rows_mut(n);
    for i in 0..n {
        head.row_slice_mut(i)
            .clone_from_slice(&a.as_view().row_slice(i)[cols.clone()]);
    }
    let rank =
        try_panel_base_dispatch::<F, O>(&mut head, 0, n, order, pivots, work.updates.fields)?;
    if rank != n {
        pivots.truncate(start);
        return None;
    }
    for col in &mut pivots[start..] {
        *col += cols.start;
    }
    // Follow each destination-to-source cycle before overwriting the panel.
    for i in 0..n {
        let mut j = i;
        while order[j] != i {
            let next = std::mem::replace(&mut order[j], j);
            a.swap_rows(j, next);
            perm.swap(j, next);
            j = next;
        }
        order[j] = j;
    }
    for i in 0..n {
        a.row_slice_mut(i)[cols.clone()].clone_from_slice(head.as_view().row_slice(i));
    }

    // The Schur hook subtracts, so solve U X = -I to form 0 - B X = B U⁻¹.
    let (mut inverse, mut result) = rest.split_rows_mut(n);
    for i in 0..n {
        inverse.set(i, i, -zero.one_like());
    }
    trsm_upper_with_policy::<F, O>(
        choice,
        head.as_view(),
        inverse.reborrow(),
        Some(work.updates),
    );
    let mut bottom = a.submat_mut(n.., cols);
    gemm_sub_with_workspace::<F, O>(
        choice,
        &bottom.as_view(),
        &inverse.as_view(),
        result.reborrow(),
        Some(work.updates),
    );
    for i in 0..bottom.rows() {
        bottom
            .row_slice_mut(i)
            .clone_from_slice(result.as_view().row_slice(i));
    }
    Some(n)
}

/// Factors a panel leaf, trying the shared upper inverse of a tall packed
/// byte panel before the field's panel kernel.
fn try_panel_leaf<F: FiniteField, O: ObservationPolicy>(
    choice: Routes,
    a: &mut MatViewMut<'_, F>,
    (col_lo, col_hi): (usize, usize),
    perm: &mut [usize],
    pivot_cols: &mut Vec<usize>,
    work: &mut PleUpdate<'_, '_, F>,
    packed_byte: bool,
) -> Option<usize> {
    if packed_byte {
        if let Some(rank) =
            try_tall_byte_panel::<F, O>(choice, a, col_lo..col_hi, perm, pivot_cols, work)
        {
            return Some(rank);
        }
    }
    try_panel_base_dispatch::<F, O>(a, col_lo, col_hi, perm, pivot_cols, work.updates.fields)
}

/// Runs the field's `try_simd_ple_panel_base` hook on the column window
/// `[col_lo, col_hi)` of the view's rows, lending it the elimination's field
/// part; `None` when the kernel declines.
fn try_panel_base_dispatch<F: FiniteField, O: ObservationPolicy>(
    a: &mut MatViewMut<'_, F>,
    col_lo: usize,
    col_hi: usize,
    perm: &mut [usize],
    pivot_cols: &mut Vec<usize>,
    fields: &mut WorkspacePart,
) -> Option<usize> {
    let (data, parent_cols, row_offset, col_offset, rows, cols) = a.raw_parts_mut();
    debug_assert_eq!(col_offset, 0, "ple panel dispatch: view col_offset != 0");
    debug_assert!(
        col_lo <= col_hi && col_hi <= cols,
        "ple panel dispatch: col window out of bounds"
    );
    let row_start = row_offset * parent_cols;
    let row_end = row_start + rows * parent_cols;
    let sub = &mut data[row_start..row_end];
    let result = F::try_simd_ple_panel_base(
        sub,
        parent_cols,
        rows,
        col_lo,
        col_hi,
        perm,
        pivot_cols,
        Some(fields),
    );
    if result.is_some() {
        O::ple_panel_cols(col_hi - col_lo);
    }
    result
}

/// The PLE column-width selectors resolved once per [`FieldMatrix::ple`] call
/// from the active [`crate::tuning::CoreTuning`].
///
/// [`ple_in_place`] builds one at the panel entry and threads it by parameter
/// through [`ple_in_place_window`], [`ple_panel_recursive_window`] and
/// [`ple_in_place_window_no_panel`], so no recursion node reads the profile.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct PleWidths {
    product: SchurProduct,
    /// `ple.scalar_base_max_cols()` — the widest window handed to the direct
    /// column-by-column base case.
    scalar_base_max_cols: usize,
    /// The panel base selector used by [`ple_panel_route`].
    panel_base_max_cols: usize,
    /// The active width for the carrier's own panel-kernel lane class, or
    /// `None` when the carrier registers no panel kernel.
    panel_lane_max_cols: Option<usize>,
    sub_panel_cols: usize,
    packed_byte: bool,
}

impl PleWidths {
    #[cfg(all(feature = "simd", not(verify_lean)))]
    pub(super) fn resolve(
        product: SchurProduct,
        lane: impl FnOnce() -> Option<PlePanelLane>,
    ) -> Self {
        Self::for_lane(product, lane(), false)
    }

    fn for_lane(product: SchurProduct, lane: Option<PlePanelLane>, packed_byte: bool) -> Self {
        let tuning = tuning::active();
        let ple = tuning.ple();
        Self {
            product,
            scalar_base_max_cols: ple.scalar_base_max_cols(),
            panel_base_max_cols: ple.panel_base_max_cols(),
            panel_lane_max_cols: ple_lane_max_cols(ple, lane),
            sub_panel_cols: ple.sub_panel_cols(packed_byte),
            packed_byte,
        }
    }

    /// Whether [`ple_in_place_window`] halves a window of `win` columns
    /// before reaching a base case.
    #[cfg(all(feature = "simd", not(verify_lean)))]
    pub(super) fn splits(&self, win: usize) -> bool {
        ple_base_route_resolved(self.scalar_base_max_cols, win) == PleBaseRoute::BlockRecursive
            && ple_panel_route_resolved(self.panel_base_max_cols, self.panel_lane_max_cols, win)
                == PlePanelRoute::RecursiveSplit
    }

    /// Whether [`ple_in_place_window`] hands a window of `win` columns to the
    /// carrier's panel kernel.
    pub(super) fn panel_base(&self, win: usize) -> bool {
        ple_base_route_resolved(self.scalar_base_max_cols, win) == PleBaseRoute::BlockRecursive
            && ple_panel_route_resolved(self.panel_base_max_cols, self.panel_lane_max_cols, win)
                == PlePanelRoute::PanelBase
    }

    /// Publishes the top-level base route of a decomposition over `n` columns.
    pub(super) fn observe<O: ObservationPolicy>(&self, n: usize) {
        O::ple_base_route(
            self.scalar_base_max_cols,
            ple_base_route_resolved(self.scalar_base_max_cols, n),
        );
    }
}

/// The active profile's panel width for `lane`: `ple.panel_byte_lane_max_cols()`
/// for [`PlePanelLane::Byte`] and `ple.panel_u16_lane_max_cols()` for
/// [`PlePanelLane::U16`]. A carrier with no registered panel kernel has no panel
/// width, so `None` carries through, as does a byte width of zero.
fn ple_lane_max_cols(
    ple: &crate::tuning::PleSelectors,
    lane: Option<PlePanelLane>,
) -> Option<usize> {
    lane.and_then(|lane| match lane {
        PlePanelLane::Byte => Some(ple.panel_byte_lane_max_cols()).filter(|&cols| cols > 0),
        PlePanelLane::U16 => Some(ple.panel_u16_lane_max_cols()),
    })
}

/// Factors the entire matrix in the compact storage of [`split_compact`].
/// Records its destination-to-source row permutation and pivot columns.
fn ple_in_place<F: FiniteField, O: ObservationPolicy>(
    choice: Routes,
    working: &mut FieldMatrix<F>,
    perm: &mut Vec<usize>,
    pivots: &mut Vec<usize>,
    block: &mut FieldMatrix<F>,
    updates: &mut UpdateWorkspace<'_, F>,
    product: SchurProduct,
) -> usize {
    let (m, n) = working.shape();
    perm.clear();
    perm.extend(0..m);
    pivots.clear();
    pivots.reserve(m.min(n));
    let first = working.as_data_slice().first();
    #[cfg(not(verify_lean))]
    if let Some(sample) = first {
        updates.buffers.bind_powers(sample);
    }
    let lane = F::simd_ple_panel_lane(first);
    // Binary extensions share the byte lane but update with split tables.
    let packed_byte = lane == Some(PlePanelLane::Byte)
        && crate::simd::maybe_fp_small_f32().is_some()
        && first.is_some_and(|x| {
            x.presentation_coordinates().is_some_and(|codec| {
                super::PresentationCoordinates::<F>::layout(&codec)
                    == super::CoordinateLayout::Prime
            })
        });
    let widths = PleWidths::for_lane(product, lane, packed_byte);
    let rank = ple_in_place_window::<F, O>(
        choice,
        working.submat_mut(.., ..),
        (0, n),
        perm,
        pivots,
        &mut PleUpdate { block, updates },
        widths,
    );
    widths.observe::<O>(n);
    debug_assert_eq!(pivots.len(), rank);
    rank
}

/// [`ple_in_place`] of a nonempty matrix whose policy is not resolved yet.
fn ple_resolve_in_place<F: FiniteField, O: ObservationPolicy>(
    choice: Routes,
    working: &mut FieldMatrix<F>,
    perm: &mut Vec<usize>,
    pivots: &mut Vec<usize>,
    block: &mut FieldMatrix<F>,
    updates: &mut UpdateWorkspace<'_, F>,
    product: SchurProduct,
) -> usize {
    if F::zero_hint().is_none() {
        if let Some(rank) = try_whole_panel::<F, O>(working, perm, pivots, updates.fields, product)
        {
            return rank;
        }
        resolve_in_place(working.as_data_mut_slice());
    }
    ple_in_place::<F, O>(choice, working, perm, pivots, block, updates, product)
}

/// Factors `working` when one panel kernel call covers it. The kernel compares
/// all entries while it packs them, which replaces the policy scan. Declines,
/// leaving `working` as it was, for wider matrices and for mixed entries.
fn try_whole_panel<F: FiniteField, O: ObservationPolicy>(
    working: &mut FieldMatrix<F>,
    perm: &mut Vec<usize>,
    pivots: &mut Vec<usize>,
    fields: &mut WorkspacePart,
    product: SchurProduct,
) -> Option<usize> {
    let (m, n) = working.shape();
    let lane = F::simd_ple_panel_lane(working.as_data_slice().first())?;
    let widths = PleWidths::for_lane(product, Some(lane), false);
    if !widths.panel_base(n) {
        return None;
    }
    perm.clear();
    perm.extend(0..m);
    pivots.clear();
    pivots.reserve(m.min(n));
    let mut view = working.submat_mut(.., ..);
    let rank = try_panel_base_dispatch::<F, O>(&mut view, 0, n, perm, pivots, fields)?;
    widths.observe::<O>(n);
    Some(rank)
}

/// Factors all of `working` by [`ple_in_place_window`] under resolved
/// `widths`, leaving the top-level observation to the caller.
#[cfg(all(feature = "simd", not(verify_lean)))]
pub(super) fn ple_window<F: FiniteField>(
    choice: Routes,
    working: &mut FieldMatrix<F>,
    perm: &mut Vec<usize>,
    pivots: &mut Vec<usize>,
    widths: PleWidths,
) -> usize {
    let (m, n) = working.shape();
    perm.clear();
    perm.extend(0..m);
    pivots.clear();
    EliminationWorkspace::<F>::with(|w, updates| {
        ple_in_place_window::<F, RecordObservations>(
            choice,
            working.submat_mut(.., ..),
            (0, n),
            perm,
            pivots,
            &mut PleUpdate {
                block: &mut w.block,
                updates,
            },
            widths,
        )
    })
}

/// Conservative default for `ple.panel_base_max_cols()`: the widest column
/// window the panel base handles directly. It is the narrower of the two lane
/// kernels' L1d column blocks, [`gf2_kernels_simd::fp_small_panel::KC`] and
/// [`gf2_kernels_simd::fp_medium_ple::KC_U16`], so one sub-panel fits either
/// lane's block.
pub(crate) const PLE_PANEL_RECURSIVE_BASE: usize = {
    use gf2_kernels_simd::{fp_medium_ple::KC_U16, fp_small_panel::KC};
    if KC < KC_U16 {
        KC
    } else {
        KC_U16
    }
};

/// The selected arm of the [`FieldMatrix::ple`] base-case dispatcher for one
/// column window.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PleBaseRoute {
    /// The column window is eliminated directly, column by column, by
    /// `ple_base_direct`.
    ScalarBase,
    /// The column window enters the block-recursive driver: one of the panel
    /// arms [`ple_panel_route`] reports, or the binary-halving trsm + gemm
    /// split.
    BlockRecursive,
}

/// Reports the [`FieldMatrix::ple`] base-case arm for a column-window width.
///
/// The comparison uses the active `ple.scalar_base_max_cols()` profile value:
/// a window at or below it is eliminated directly. The conservative default is
/// `PLE_SCALAR_BASE_MAX_COLS_DEFAULT`.
#[must_use]
pub fn ple_base_route(win: usize) -> PleBaseRoute {
    ple_base_route_resolved(tuning::active().ple().scalar_base_max_cols(), win)
}

fn ple_base_route_resolved(scalar_base_max_cols: usize, win: usize) -> PleBaseRoute {
    if win <= scalar_base_max_cols {
        PleBaseRoute::ScalarBase
    } else {
        PleBaseRoute::BlockRecursive
    }
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn record_ple_base_route(scalar_base_max_cols: usize, route: PleBaseRoute) {
    LAST_EFFECTIVE_PLE_BASE_ROUTE.set(Some((scalar_base_max_cols, route)));
}

/// Clears the calling thread's [`last_effective_ple_base_route`].
#[cfg(any(test, feature = "test-support"))]
pub fn reset_last_effective_ple_base_route() {
    LAST_EFFECTIVE_PLE_BASE_ROUTE.set(None);
}

/// Returns the resolved `ple.scalar_base_max_cols()` and the top-level
/// [`PleBaseRoute`] of the calling thread's most recent [`FieldMatrix::ple`]
/// decomposition since the last reset.
///
/// The decomposition publishes once, after the whole column window
/// completes. [`ple_base_route`] alone publishes nothing.
#[cfg(any(test, feature = "test-support"))]
#[must_use]
pub fn last_effective_ple_base_route() -> Option<(usize, PleBaseRoute)> {
    LAST_EFFECTIVE_PLE_BASE_ROUTE.get()
}

/// The selected arm of the [`FieldMatrix::ple`] panel dispatcher for one
/// column window.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PlePanelRoute {
    /// The carrier's SIMD panel kernel takes the whole column window: the
    /// carrier registers a [`crate::field::PlePanelLane`] and the window fits
    /// both the profile's panel base width and that lane's own width. The
    /// kernel may still decline at run time, in which case the window falls
    /// through to the binary-halving split.
    PanelBase,
    /// Walk in blocks of the [panel base](tuning::PleSelectors::panel_base_max_cols)
    /// selector's walk width, bounded by the lane width.
    /// Each panel updates the right tail with a triangular solve and a GEMM.
    SubPanelRecursion,
    /// Halve the window recursively. Each level grows the inner dimension
    /// of its Schur update, amortising operand packing and write-back.
    RecursiveSplit,
}

/// Reports the [`FieldMatrix::ple`] panel arm for a carrier's lane class
/// ([`FiniteField::simd_ple_panel_lane`]) and a column-window width, against
/// the active profile's `ple.panel_base_max_cols()` and the lane's own width.
/// The scalar base case takes precedence. Without a lane, wider windows split.
/// With a lane, windows fitting both widths take the panel base.
///
/// By default the base width is at most the lane width. Windows above the
/// base walk up to the lane width and split beyond it. Setting the base
/// above the lane reverses the order of those routes: windows above the lane
/// split up to the base width and walk beyond it.
#[must_use]
pub fn ple_panel_route(lane: Option<PlePanelLane>, win: usize) -> PlePanelRoute {
    let tuning = tuning::active();
    let ple = tuning.ple();
    ple_panel_route_resolved(ple.panel_base_max_cols(), ple_lane_max_cols(ple, lane), win)
}

fn ple_panel_route_resolved(
    panel_base_max_cols: usize,
    panel_lane_max_cols: Option<usize>,
    win: usize,
) -> PlePanelRoute {
    let Some(lane_max_cols) = panel_lane_max_cols else {
        return PlePanelRoute::RecursiveSplit;
    };
    if win <= panel_base_max_cols.min(lane_max_cols) {
        PlePanelRoute::PanelBase
    } else if win > panel_base_max_cols
        && (win <= lane_max_cols || lane_max_cols < panel_base_max_cols)
    {
        PlePanelRoute::SubPanelRecursion
    } else {
        PlePanelRoute::RecursiveSplit
    }
}

/// Recursive driver of [`ple_in_place`] over the column window
/// `[col_lo, col_hi)`; `swap_rows` also permutes the cells outside it.
/// Appends the window's pivot columns (absolute indices) to `pivot_cols` in
/// discovery order and returns their count.
///
/// L's multipliers live in the pivot columns themselves, which are
/// non-contiguous when the left half is rank-deficient, so `L1` and `L1_bot`
/// are read from `pivot_cols`, never from the prefix `[col_lo, col_lo + r1)`.
fn ple_in_place_window<F: FiniteField, O: ObservationPolicy>(
    choice: Routes,
    mut a: MatViewMut<'_, F>,
    (col_lo, col_hi): (usize, usize),
    perm: &mut [usize],
    pivot_cols: &mut Vec<usize>,
    work: &mut PleUpdate<'_, '_, F>,
    widths: PleWidths,
) -> usize {
    let m = a.rows();
    let win = col_hi.saturating_sub(col_lo);
    debug_assert_eq!(perm.len(), m, "ple_in_place_window: perm length mismatch");
    if m == 0 || win == 0 {
        return 0;
    }

    if ple_base_route_resolved(widths.scalar_base_max_cols, win) == PleBaseRoute::ScalarBase {
        return ple_base_direct(
            &mut a,
            col_lo,
            col_hi,
            perm,
            pivot_cols,
            Some(work.updates.buffers),
        );
    }

    match ple_panel_route_resolved(widths.panel_base_max_cols, widths.panel_lane_max_cols, win) {
        PlePanelRoute::SubPanelRecursion => {
            return ple_panel_recursive_window::<F, O>(
                choice,
                a,
                (col_lo, col_hi),
                perm,
                pivot_cols,
                work,
                widths,
            );
        }
        PlePanelRoute::PanelBase => {
            if let Some(rank) = try_panel_leaf::<F, O>(
                choice,
                &mut a,
                (col_lo, col_hi),
                perm,
                pivot_cols,
                work,
                widths.packed_byte,
            ) {
                return rank;
            }
        }
        PlePanelRoute::RecursiveSplit => {}
    }

    let h = win / 2;
    let mid = col_lo + h;

    let pivot_cols_start = pivot_cols.len();
    let r1 = ple_in_place_window::<F, O>(
        choice,
        a.reborrow(),
        (col_lo, mid),
        perm,
        pivot_cols,
        work,
        widths,
    );

    if r1 > 0 && mid < col_hi {
        update_right::<F, O>(
            choice,
            &mut a,
            0,
            &pivot_cols[pivot_cols_start..],
            mid..col_hi,
            work,
            widths.product,
        );
    }

    // The recursive view keeps the full parent column range, so its row
    // swaps stay full-row.
    let r2 = if r1 < m && mid < col_hi {
        let (_top, a4) = a.split_rows_mut(r1);
        ple_in_place_window::<F, O>(
            choice,
            a4,
            (mid, col_hi),
            &mut perm[r1..],
            pivot_cols,
            work,
            widths,
        )
    } else {
        0
    };

    r1 + r2
}

/// Left-looking sub-panel walk of the column window `[col_lo, col_hi)`, the
/// [`PlePanelRoute::SubPanelRecursion`] arm: a column-axis-only form of the
/// recursive PLUQ of `@/citation/DumasPernetSultan2017`.
///
/// Each sub-panel goes to the panel kernel on the rows below the running
/// rank; a trsm and a Schur-complement gemm then update the right tail. The
/// kernel reports absolute pivot columns and propagates its row swaps across
/// the full parent column range, left and right of the sub-panel.
fn ple_panel_recursive_window<F: FiniteField, O: ObservationPolicy>(
    choice: Routes,
    mut a: MatViewMut<'_, F>,
    (col_lo, col_hi): (usize, usize),
    perm: &mut [usize],
    pivot_cols: &mut Vec<usize>,
    work: &mut PleUpdate<'_, '_, F>,
    widths: PleWidths,
) -> usize {
    let m = a.rows();
    let mut col_cur = col_lo;
    let mut rank_total = 0usize;

    let sub_panel_cols = widths.sub_panel_cols.min(
        widths
            .panel_lane_max_cols
            .expect("the sub-panel walk requires a panel lane"),
    );
    while col_cur < col_hi && rank_total < m {
        let sub_hi = col_cur + sub_panel_cols.min(col_hi - col_cur);

        let pivot_cols_start = pivot_cols.len();

        // The kernel's row permutation indexes from row 0 of the view it is
        // given, so it receives the rows below `rank_total`.
        let r_i_opt = if rank_total == 0 {
            try_panel_leaf::<F, O>(
                choice,
                &mut a.reborrow(),
                (col_cur, sub_hi),
                perm,
                pivot_cols,
                work,
                widths.packed_byte,
            )
        } else {
            let (_top, mut bot) = a.reborrow().split_rows_mut(rank_total);
            try_panel_leaf::<F, O>(
                choice,
                &mut bot,
                (col_cur, sub_hi),
                &mut perm[rank_total..],
                pivot_cols,
                work,
                widths.packed_byte,
            )
        };

        let r_i = match r_i_opt {
            Some(r) => r,
            None => {
                if rank_total == 0 {
                    ple_in_place_window_no_panel::<F, O>(
                        choice,
                        a.reborrow(),
                        (col_cur, sub_hi),
                        perm,
                        pivot_cols,
                        work,
                        widths,
                    )
                } else {
                    let (_top, bot) = a.reborrow().split_rows_mut(rank_total);
                    ple_in_place_window_no_panel::<F, O>(
                        choice,
                        bot,
                        (col_cur, sub_hi),
                        &mut perm[rank_total..],
                        pivot_cols,
                        work,
                        widths,
                    )
                }
            }
        };

        if r_i > 0 && sub_hi < col_hi {
            update_right::<F, O>(
                choice,
                &mut a,
                rank_total,
                &pivot_cols[pivot_cols_start..],
                sub_hi..col_hi,
                work,
                widths.product,
            );
        }

        rank_total += r_i;
        col_cur = sub_hi;
    }

    rank_total
}

/// [`ple_in_place_window`] without the panel arms, for a sub-panel whose
/// kernel dispatch declined.
fn ple_in_place_window_no_panel<F: FiniteField, O: ObservationPolicy>(
    choice: Routes,
    mut a: MatViewMut<'_, F>,
    (col_lo, col_hi): (usize, usize),
    perm: &mut [usize],
    pivot_cols: &mut Vec<usize>,
    work: &mut PleUpdate<'_, '_, F>,
    widths: PleWidths,
) -> usize {
    let m = a.rows();
    let win = col_hi.saturating_sub(col_lo);
    if m == 0 || win == 0 {
        return 0;
    }
    if ple_base_route_resolved(widths.scalar_base_max_cols, win) == PleBaseRoute::ScalarBase {
        return ple_base_direct(
            &mut a,
            col_lo,
            col_hi,
            perm,
            pivot_cols,
            Some(work.updates.buffers),
        );
    }

    let h = win / 2;
    let mid = col_lo + h;
    let pivot_cols_start = pivot_cols.len();
    let r1 = ple_in_place_window_no_panel::<F, O>(
        choice,
        a.reborrow(),
        (col_lo, mid),
        perm,
        pivot_cols,
        work,
        widths,
    );

    if r1 > 0 && mid < col_hi {
        update_right::<F, O>(
            choice,
            &mut a,
            0,
            &pivot_cols[pivot_cols_start..],
            mid..col_hi,
            work,
            widths.product,
        );
    }

    let r2 = if r1 < m && mid < col_hi {
        let (_top, a4) = a.split_rows_mut(r1);
        ple_in_place_window_no_panel::<F, O>(
            choice,
            a4,
            (mid, col_hi),
            &mut perm[r1..],
            pivot_cols,
            work,
            widths,
        )
    } else {
        0
    };
    r1 + r2
}

/// Row-major subviews cannot split across columns. Gather the unit-lower
/// block for TRSM, then reuse its storage for the multipliers below it.
fn update_right<F: FiniteField, O: ObservationPolicy>(
    choice: Routes,
    a: &mut MatViewMut<'_, F>,
    row_off: usize,
    pivots: &[usize],
    tail: std::ops::Range<usize>,
    work: &mut PleUpdate<'_, '_, F>,
    product: SchurProduct,
) {
    let block = &mut *work.block;
    let r = pivots.len();
    let zero = a.get(row_off, pivots[0]).zero_like();
    let one = zero.one_like();
    block.refill(r, r, zero);
    let view = a.as_view();
    let first = pivots[0];
    let contiguous = pivots[r - 1] - first == r - 1;
    for i in 0..r {
        let (src, dst) = (view.row_slice(row_off + i), block.row_mut(i));
        if contiguous {
            dst[..i].clone_from_slice(&src[first..first + i]);
        } else {
            for (cell, &col) in dst.iter_mut().zip(&pivots[..i]) {
                *cell = src[col].clone();
            }
        }
        dst[i] = one.clone();
    }
    trsm_lower_with_product::<F, O>(
        choice,
        block.submat(.., ..),
        a.submat_mut(row_off..row_off + r, tail.clone()),
        product,
        Some(work.updates),
        crate::field::matrix::UnitDiag::Stored,
    );

    let bottom = row_off + r;
    if bottom < a.rows() {
        materialise_block_at_cols(&a.as_view(), bottom, pivots, a.rows() - bottom, block);
        let right = a.submat_mut(row_off.., tail);
        let (top, out) = right.split_rows_mut(r);
        product.subtract::<F, O>(
            choice,
            &block.submat(.., ..),
            &top.as_view(),
            out,
            Some(work.updates),
        );
    }
}

/// Gathers strictly increasing columns. A contiguous selection copies one slice per row.
fn materialise_block_at_cols<F: FiniteField>(
    a: &MatView<'_, F>,
    row_off: usize,
    pivot_cols: &[usize],
    rows: usize,
    out: &mut FieldMatrix<F>,
) {
    let cols = pivot_cols.len();
    debug_assert!(
        rows > 0 && cols > 0,
        "materialise_block_at_cols: empty (rows={rows}, cols={cols})"
    );
    let dst = out.scratch_cells(rows, cols);
    let first = pivot_cols[0];
    if pivot_cols[cols - 1] - first == cols - 1 {
        for i in row_off..row_off + rows {
            dst.extend_from_slice(&a.row_slice(i)[first..first + cols]);
        }
    } else {
        for i in row_off..row_off + rows {
            let src = a.row_slice(i);
            dst.extend(pivot_cols.iter().map(|&j| src[j].clone()));
        }
    }
}

/// Splits the compact storage of `working` into `L` (`m × rank`) and `E`
/// (`rank × n`).
///
/// Compact storage: for pivot index `k` with pivot column `pivot_cols[k]`,
/// `working[k, pivot_cols[k]..n]` is row `k` of `E` and
/// `working[i, pivot_cols[k]]` for `i > k` is `L[i, k]`. `L`'s unit diagonal
/// is synthesised here; the cells of row `k` left of its pivot column hold
/// earlier multipliers or zero and are excluded from `E`.
fn split_compact<F: FiniteField>(
    working: &mut FieldMatrix<F>,
    pivot_cols: &[usize],
    l: &mut FieldMatrix<F>,
    e: &mut FieldMatrix<F>,
) {
    let (m, n) = working.shape();
    let rank = pivot_cols.len();
    let zero = working.get(0, 0).zero_like();
    let one = zero.one_like();
    l.refill(m, rank, zero.clone());
    let leading = rank == 0 || pivot_cols[rank - 1] == rank - 1;
    let take_echelon = rank == m;
    for i in 0..m {
        let (src, dst) = (working.row_mut(i), l.row_mut(i));
        let k = i.min(rank);
        if leading {
            dst[..k].clone_from_slice(&src[..k]);
        } else {
            for (cell, &pcj) in dst[..k].iter_mut().zip(pivot_cols) {
                *cell = src[pcj].clone();
            }
        }
        if i < rank {
            dst[i] = one.clone();
            if take_echelon {
                src[..pivot_cols[i]].fill(zero.clone());
            }
        }
    }
    if take_echelon {
        std::mem::swap(e, working);
    } else {
        e.refill(rank, n, zero);
        for (i, &pivot) in pivot_cols.iter().enumerate() {
            e.row_mut(i)[pivot..].clone_from_slice(&working.row(i)[pivot..]);
        }
    }
}

/// Appends the implicit identity columns and scatters by `Pᵀ`. Square input
/// already uses the final column order.
fn scatter_transform<F: FiniteField>(x: FieldMatrix<F>, p: &Permutation) -> FieldMatrix<F> {
    let (m, r) = x.shape();
    if m == r {
        return x;
    }

    let dest = p.inverse();
    let zero = x.get(0, 0).zero_like();
    let one = zero.one_like();
    let mut full = FieldMatrix::new(m, m, zero);
    for i in 0..m {
        let row = full.row_mut(i);
        for (&j, value) in dest.indices()[..r].iter().zip(x.row(i)) {
            row[j] = value.clone();
        }
        if i >= r {
            row[dest.indices()[i]] = one.clone();
        }
    }
    full
}

impl<F: FiniteField> FieldMatrix<F> {
    /// Factors any rectangular matrix in its input buffer.
    ///
    /// Costs `O(m · n · min(m, n))` field operations for an `m × n` matrix.
    /// Prime fields factor in f64 panels under the conditions of
    /// [`rref`](Self::rref).
    pub fn ple(self) -> Ple<Self> {
        self.ple_dispatch(Routes::AUTOMATIC)
    }

    pub(crate) fn ple_dispatch(self, choice: Routes) -> Ple<Self> {
        #[cfg(not(verify_lean))]
        if let Some(held) = self.flat_ple(choice) {
            return held;
        }

        #[cfg(all(feature = "simd", not(verify_lean)))]
        if let Some(factors) = super::prime_panels::factor(choice, &self) {
            let (matrix, perm, pivots) = factors.into_compact();
            return Ple {
                matrix,
                rows: Permutation { perm },
                pivots,
            };
        }

        self.ple_with_policy::<RecordObservations>(choice, SchurProduct::Fused)
    }

    #[cfg(not(verify_lean))]
    pub(super) fn flat_ple(&self, choice: Routes) -> Option<Ple<Self>> {
        let FlatPresentation(plan) = self.flat_elimination(
            choice,
            self.rows()
                .saturating_add(self.cols())
                .saturating_mul(self.rows().min(self.cols())),
        )?;
        let flat = self
            .map_entries(|v| plan.enter(v))
            .ple_with_policy::<RecordObservations>(choice, SchurProduct::Fused);
        Some(Ple {
            matrix: plan.leave_matrix(flat.matrix),
            rows: flat.rows,
            pivots: flat.pivots,
        })
    }

    /// Column-by-column PLE without recursive solves or Schur products.
    /// Panics if a nonzero pivot fails to invert.
    #[cfg(any(test, feature = "test-support"))]
    pub fn ple_scalar_for_test(mut self) -> Ple<Self> {
        resolve_in_place(self.as_data_mut_slice());
        let (m, n) = self.shape();
        let mut rows = Permutation::identity(m);
        let mut pivots = Vec::with_capacity(m.min(n));
        if !self.is_empty() {
            ple_base_direct(
                &mut self.submat_mut(.., ..),
                0,
                n,
                &mut rows.perm,
                &mut pivots,
                None,
            );
        }
        Ple {
            matrix: self,
            rows,
            pivots,
        }
    }

    /// Computes [`ple`](Self::ple) without test-support matrix route observations.
    #[cfg(any(test, feature = "test-support"))]
    pub fn ple_quiet_for_test(self) -> Ple<Self> {
        self.ple_quiet_dispatch(Routes::AUTOMATIC)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn ple_quiet_dispatch(self, choice: Routes) -> Ple<Self> {
        self.ple_with_policy::<crate::field::matrix::QuietObservations>(choice, SchurProduct::Fused)
    }

    pub(super) fn ple_with_policy<O: ObservationPolicy>(
        self,
        choice: Routes,
        product: SchurProduct,
    ) -> Ple<Self> {
        if self.is_empty() {
            return Ple {
                rows: Permutation {
                    perm: (0..self.rows()).collect(),
                },
                matrix: self,
                pivots: Vec::new(),
            };
        }
        EliminationWorkspace::<F>::with(|w, updates| {
            self.ple_in::<O>(choice, product, &mut w.block, updates)
        })
    }

    /// [`ple_with_policy`](Self::ple_with_policy) of a nonempty matrix in
    /// the caller's checked-out workspace.
    pub(super) fn ple_in<O: ObservationPolicy>(
        mut self,
        choice: Routes,
        product: SchurProduct,
        block: &mut FieldMatrix<F>,
        updates: &mut UpdateWorkspace<'_, F>,
    ) -> Ple<Self> {
        let (mut perm, mut pivots) = (Vec::new(), Vec::new());
        ple_resolve_in_place::<F, O>(
            choice,
            &mut self,
            &mut perm,
            &mut pivots,
            block,
            updates,
            product,
        );
        Ple {
            matrix: self,
            rows: Permutation { perm },
            pivots,
        }
    }

    /// As `ple_in`, with the policy already resolved across the whole solve.
    pub(super) fn ple_in_resolved<O: ObservationPolicy>(
        mut self,
        choice: Routes,
        product: SchurProduct,
        block: &mut FieldMatrix<F>,
        updates: &mut UpdateWorkspace<'_, F>,
    ) -> Ple<Self> {
        let mut perm = Vec::new();
        let mut pivots = Vec::new();
        ple_in_place::<F, O>(
            choice,
            &mut self,
            &mut perm,
            &mut pivots,
            block,
            updates,
            product,
        );
        Ple {
            matrix: self,
            rows: Permutation { perm },
            pivots,
        }
    }

    /// Row-echelon form with its transform: returns `(X, E)` with
    /// `X · self = E` and `E` an `m × n` row-echelon matrix
    /// (`@/citation/DumasPernet2012` §2.2, alg. 2.6).
    ///
    /// `X = L_full⁻¹ · Pᵀ` is `m × m` and non-singular, where `L_full` is the
    /// PLE factor `L` padded to `m × m` unit lower-triangular.
    ///
    /// # Panics
    ///
    /// Panics on an `m × 0` input with `m > 0` over a field whose
    /// `zero_hint` is `None`.
    ///
    /// # Complexity
    ///
    /// `O(m · n · min(m, n) + m² · (r + 1))` field operations, where
    /// `r = rank(self)`.
    pub fn row_echelon(&self) -> (FieldMatrix<F>, FieldMatrix<F>) {
        self.row_echelon_dispatch(Routes::AUTOMATIC)
    }

    pub(crate) fn row_echelon_dispatch(&self, choice: Routes) -> (Self, Self) {
        let (m, n) = self.shape();
        if m == 0 {
            let x = zero_matrix_like(0, 0, self);
            let e = zero_matrix_like(0, n, self);
            return (x, e);
        }
        if n == 0 {
            // An `m × 0` matrix has no cell to take a zero from, so the
            // identity `X` needs `F::zero_hint()`, which is `None` for
            // runtime-context fields.
            let zero = F::zero_hint().expect(
                "row_echelon: cannot construct identity X for an m×0 input \
                 over a runtime-context field (no F witness available); \
                 use F: ConstField, or pass a non-empty input.",
            );
            let one = zero.one_like();
            let mut x = FieldMatrix::new(m, m, zero);
            for i in 0..m {
                x.set(i, i, one.clone());
            }
            let e = FieldMatrix::new(m, 0, F::zero_hint().unwrap_or_else(|| x.get(0, 0)));
            return (x, e);
        }

        let (p, x, e) = self.echelon_transform_columns(choice);
        (scatter_transform(x, &p), e)
    }

    /// Row-echelon form and rank without a transform: returns `(E, r)` with
    /// `E` the `m × n` echelon matrix of [`row_echelon`](Self::row_echelon)
    /// and `r = rank(self)`.
    ///
    /// The `r` nonzero rows of `E` are the PLE factor `E` read from the
    /// compact factorization, and rows `r..m` are zero. Empty inputs retain
    /// their shape and have rank zero.
    ///
    /// # Complexity
    ///
    /// One [`ple`](Self::ple) factorization, on its route, and `O(m · n)` further work;
    /// [`row_echelon`](Self::row_echelon) adds a triangular solve for its
    /// `m × m` transform.
    pub fn echelon_form(&self) -> (FieldMatrix<F>, usize) {
        self.echelon_form_dispatch(Routes::AUTOMATIC)
    }

    pub(crate) fn echelon_form_dispatch(&self, choice: Routes) -> (Self, usize) {
        let (m, n) = self.shape();
        if m == 0 || n == 0 {
            return (self.clone(), 0);
        }
        #[cfg(all(feature = "simd", not(verify_lean)))]
        if let Some(factors) = super::prime_panels::factor(choice, self) {
            return factors.echelon();
        }

        EliminationWorkspace::<F>::with(|w, updates| {
            let mut working = self.clone();
            let rank = ple_resolve_in_place::<F, RecordObservations>(
                choice,
                &mut working,
                &mut w.perm,
                &mut w.pivots,
                &mut w.block,
                updates,
                SchurProduct::Fused,
            );
            // Compact storage keeps `L` multipliers left of each pivot and in
            // the rows below the rank.
            let zero = working.get(0, 0).zero_like();
            let (top, bottom) = working.as_data_mut_slice().split_at_mut(rank * n);
            bottom.fill(zero.clone());
            for (row, &pivot) in top.chunks_exact_mut(n).zip(&w.pivots) {
                row[..pivot].fill(zero.clone());
            }
            (working, rank)
        })
    }

    /// PLE and the solve of [`Self::transform_columns_in`] share one
    /// workspace checkout. A single row is its own echelon form with the
    /// identity transform, so it takes no checkout; `rref_with_transform`
    /// scales its pivot afterwards, as for every shape.
    fn echelon_transform_columns(&self, choice: Routes) -> (Permutation, Self, Self) {
        if self.rows() == 1 && self.cols() > 0 {
            let mut row = self.clone();
            resolve_in_place(row.as_data_mut_slice());
            let one = row.get(0, 0).one_like();
            return (Permutation::identity(1), FieldMatrix::new(1, 1, one), row);
        }
        EliminationWorkspace::<F>::with(|w, updates| {
            let held = self.clone().ple_in::<RecordObservations>(
                choice,
                SchurProduct::Fused,
                &mut w.block,
                updates,
            );
            self.transform_columns_in(choice, held, updates)
        })
    }

    /// For `0 < r < m`, only the first `r` columns of `L_full⁻¹` need a solve.
    /// The remaining columns are the last `m − r` columns of the identity.
    fn transform_columns_in(
        &self,
        choice: Routes,
        held: Ple<Self>,
        updates: &mut UpdateWorkspace<'_, F>,
    ) -> (Permutation, Self, Self) {
        let (m, n) = self.shape();
        let r = held.rank();
        let zero = held.matrix.get(0, 0).zero_like();
        let (p, l, e) = held.into_factors();
        let one = zero.one_like();
        let width = if r == 0 { m } else { r };
        let mut x = FieldMatrix::new(m, width, zero.clone());
        if width == m {
            // Solve directly in the public layout, or return Pᵀ at rank zero.
            for (j, &src) in p.indices().iter().enumerate() {
                x.set(src, j, one.clone());
            }
        } else {
            for i in 0..r {
                x.set(i, i, one.clone());
            }
        }

        if r > 0 {
            let (mut x_top, x_bottom) = x.submat_mut(.., ..).split_rows_mut(r);
            trsm_lower_with_policy::<F, RecordObservations>(
                choice,
                l.submat(..r, ..),
                x_top.reborrow(),
                Some(&mut *updates),
            );
            if r < m {
                gemm_sub_with_workspace::<F, RecordObservations>(
                    choice,
                    &l.submat(r.., ..),
                    &x_top.as_view(),
                    x_bottom,
                    Some(updates),
                );
            }
        }

        let mut e_full = FieldMatrix::new(m, n, zero);
        for i in 0..r {
            for j in 0..n {
                e_full.set(i, j, e.get(i, j));
            }
        }
        (p, x, e_full)
    }

    /// Returns the canonical `(reduced_matrix, rank)`. Use
    /// [`Self::rref_with_metadata`] for the pivot columns and row permutation.
    ///
    /// Uses the blocked PLE route of [`ple`](Self::ple). The compact copy becomes
    /// the reduced matrix. The thread can reuse pivot, permutation, upper-block
    /// and free-column storage. Empty inputs retain their shape and have rank zero.
    /// Primes above a byte, and byte primes whose
    /// [byte panel lane](crate::tuning::PleSelectors::panel_byte_lane_max_cols)
    /// the selectors disable, can keep the compact factors in f64 panels through
    /// back substitution, subject to the
    /// [resident order threshold](crate::tuning::PrimeRouteSelectors::resident_min_order)
    /// and the exact accumulation bound `(p-1) + r(p-1)² < 2⁵³` at order
    /// `r = min(m, n)`.
    ///
    /// # Complexity
    ///
    /// `O(m · n · r)` field operations for PLE and `O(r² · (n − r))` for the
    /// triangular solve, where `r = rank(self)`.
    pub fn rref(&self) -> (Self, usize) {
        self.rref_dispatch(Routes::AUTOMATIC)
    }

    pub(crate) fn rref_dispatch(&self, choice: Routes) -> (Self, usize) {
        #[cfg(not(verify_lean))]
        if let Some(FlatPresentation(plan)) =
            self.flat_elimination(choice, self.as_data_slice().len())
        {
            let (r, rank) = self.map_entries(|v| plan.enter(v)).rref_native(choice);
            return (plan.leave_matrix(r), rank);
        }

        self.rref_native(choice)
    }

    fn rref_native(&self, choice: Routes) -> (Self, usize) {
        if self.is_empty() {
            return (self.clone(), 0);
        }
        #[cfg(all(feature = "simd", not(verify_lean)))]
        if let Some(factors) = super::prime_panels::factor(choice, self) {
            return factors.rref();
        }

        EliminationWorkspace::<F>::with(|w, updates| {
            let mut working = self.clone();
            let rank = ple_resolve_in_place::<F, RecordObservations>(
                choice,
                &mut working,
                &mut w.perm,
                &mut w.pivots,
                &mut w.block,
                updates,
                SchurProduct::Fused,
            );
            working.finish_rref(
                choice,
                &w.pivots,
                &mut w.perm,
                &mut w.upper,
                &mut w.block,
                updates,
            );
            (working, rank)
        })
    }

    /// Returns the reduced form and rank of [`rref`](Self::rref) together with
    /// ascending pivot columns and the PLE row permutation. Its index `i` names
    /// the input row moved to row `i` by PLE. At rank zero it is the identity.
    ///
    /// PLE writes both vectors into the result. The field-operation complexity
    /// is the same as for [`rref`](Self::rref).
    pub fn rref_with_metadata(&self) -> Rref<Self> {
        self.rref_with_metadata_dispatch(Routes::AUTOMATIC)
    }

    pub(crate) fn rref_with_metadata_dispatch(&self, choice: Routes) -> Rref<Self> {
        let mut result = Rref {
            matrix: self.clone(),
            rank: 0,
            pivot_cols: Vec::new(),
            row_perm: Permutation { perm: Vec::new() },
        };
        if self.is_empty() {
            result.row_perm = Permutation::identity(self.rows());
            return result;
        }
        EliminationWorkspace::<F>::with(|w, updates| {
            result.rank = ple_resolve_in_place::<F, RecordObservations>(
                choice,
                &mut result.matrix,
                &mut result.row_perm.perm,
                &mut result.pivot_cols,
                &mut w.block,
                updates,
                SchurProduct::Fused,
            );
            result.matrix.finish_rref(
                choice,
                &result.pivot_cols,
                &mut w.perm,
                &mut w.upper,
                &mut w.block,
                updates,
            );
            result
        })
    }

    /// Solves the compact PLE pivot block over the free columns and replaces
    /// the pivot columns with identity columns.
    #[inline]
    fn finish_rref(
        &mut self,
        choice: Routes,
        pivot_cols: &[usize],
        free_cols: &mut Vec<usize>,
        upper: &mut Self,
        free: &mut Self,
        updates: &mut UpdateWorkspace<'_, F>,
    ) {
        let rank = pivot_cols.len();
        if rank == 0 {
            return;
        }
        let n = self.cols();
        let zero = self.get(0, 0).zero_like();
        let leading = pivot_cols[rank - 1] == rank - 1;
        if rank < n {
            upper.refill(rank, rank, zero.clone());
            for i in 0..rank {
                for (value, &j) in upper.row_mut(i)[i..].iter_mut().zip(&pivot_cols[i..]) {
                    *value = self.row(i)[j].clone();
                }
            }
            if leading {
                super::triangular::trsm_upper_with_policy::<F, RecordObservations>(
                    choice,
                    upper.submat(.., ..),
                    self.submat_mut(..rank, rank..),
                    Some(updates),
                );
            } else {
                let mut pivots = pivot_cols.iter().copied().peekable();
                free_cols.clear();
                free_cols.extend((0..n).filter(|j| pivots.next_if_eq(j).is_none()));
                materialise_block_at_cols(&self.submat(.., ..), 0, free_cols, rank, free);
                super::triangular::trsm_upper_with_policy::<F, RecordObservations>(
                    choice,
                    upper.submat(.., ..),
                    free.submat_mut(.., ..),
                    Some(updates),
                );
                for i in 0..rank {
                    let row = self.row_mut(i);
                    for (&j, value) in free_cols.iter().zip(free.row(i)) {
                        row[j] = value.clone();
                    }
                }
            }
        }

        let one = zero.one_like();
        let (top, bottom) = self.as_data_mut_slice().split_at_mut(rank * n);
        bottom.fill(zero.clone());
        for (row, &pivot) in top.chunks_exact_mut(n).zip(pivot_cols) {
            if leading {
                row[..rank].fill(zero.clone());
            } else {
                for &j in pivot_cols {
                    row[j] = zero.clone();
                }
            }
            row[pivot] = one.clone();
        }
    }

    /// Reduced row-echelon form with its transform. Returns `(X, R)` with
    /// `X · self = R` and `R` in RREF (`@/citation/DumasPernet2012` §2.2,
    /// alg. 2.7). The transform `X` is nonsingular and `m × m`.
    ///
    /// A lower-triangular solve builds the echelon transform. Below the
    /// [`back_sub_route`] threshold, scalar row operations reduce both
    /// matrices. From the threshold on `max(m, n)`, a blocked upper-triangular
    /// solve reduces the free columns and active transform columns.
    ///
    /// # Panics
    ///
    /// Panics where [`row_echelon`](Self::row_echelon) does.
    ///
    /// # Complexity
    ///
    /// `O(m · n · min(m, n) + m² · (r + 1))` field operations, where
    /// `r = rank(self)`.
    pub fn rref_with_transform(&self) -> (FieldMatrix<F>, FieldMatrix<F>) {
        self.rref_with_transform_dispatch(Routes::AUTOMATIC)
    }

    pub(crate) fn rref_with_transform_dispatch(
        &self,
        choice: Routes,
    ) -> (FieldMatrix<F>, FieldMatrix<F>) {
        #[cfg(not(verify_lean))]
        if let Some(FlatPresentation(plan)) = self.flat_elimination(
            choice,
            self.rows()
                .saturating_mul(self.rows())
                .saturating_add(self.as_data_slice().len()),
        ) {
            let (x, r) = self
                .map_entries(|v| plan.enter(v))
                .rref_transform_native(choice);
            return (plan.leave_matrix(x), plan.leave_matrix(r));
        }

        self.rref_transform_native(choice)
    }

    fn rref_transform_native(&self, choice: Routes) -> (FieldMatrix<F>, FieldMatrix<F>) {
        let (m, n) = self.shape();
        if m == 0 || n == 0 {
            return self.row_echelon_dispatch(choice);
        }
        let (p, mut x, mut e) = self.echelon_transform_columns(choice);
        let zero = e.get(0, 0).zero_like();
        let one = zero.one_like();

        let mut pivots: Vec<(usize, usize)> = Vec::new();
        let mut last: isize = -1;
        for i in 0..m {
            let start = (last + 1).max(0) as usize;
            let mut found: Option<usize> = None;
            for j in start..n {
                if e.get(i, j) != zero {
                    found = Some(j);
                    break;
                }
            }
            if let Some(p) = found {
                pivots.push((i, p));
                last = p as isize;
            } else {
                break;
            }
        }

        if try_blocked_back_sub(choice, &mut x, &mut e, &pivots, m, n) {
            return (scatter_transform(x, &p), e);
        }

        for &(pi, pc) in &pivots {
            let pivot_val = e.get(pi, pc);
            if pivot_val != one {
                let inv = pivot_val.inv().unwrap_or_else(|| {
                    panic!("rref_with_transform: pivot at ({pi}, {pc}) failed to invert")
                });
                scale_pivot_rows(&mut x, &mut e, pi, &inv);
            }
            // Echelon form already has zeros below the pivot.
            for k in 0..pi {
                let factor = e.get(k, pc);
                if factor == zero {
                    continue;
                }
                for j in 0..n {
                    let v = e.get(k, j) - factor.clone() * e.get(pi, j);
                    e.set(k, j, v);
                }
                for j in 0..x.cols() {
                    let v = x.get(k, j) - factor.clone() * x.get(pi, j);
                    x.set(k, j, v);
                }
            }
        }
        (scatter_transform(x, &p), e)
    }

    /// Rank of `self`, computed by [`ple`](Self::ple).
    ///
    /// # Complexity
    ///
    /// `O(m · n · min(m, n))` field operations.
    pub fn rank(&self) -> usize {
        self.rank_dispatch(Routes::AUTOMATIC)
    }

    pub(crate) fn rank_dispatch(&self, choice: Routes) -> usize {
        self.clone().ple_dispatch(choice).rank()
    }

    /// Returns a basis of the right null-space `{ v ∈ Fⁿ : self · v = 0 }`:
    /// `n − rank(self)` vectors of length `n`, one per free column `f` of the
    /// RREF `R`, with `v[f] = 1` and `v[pivot_cols[k]] = −R[k, f]`.
    ///
    /// # Panics
    ///
    /// Panics on a `0 × n` input with `n > 0` over a field whose `zero_hint`
    /// is `None`.
    ///
    /// # Complexity
    ///
    /// That of [`rref`](Self::rref).
    pub fn nullspace(&self) -> Vec<FieldVec<F>> {
        self.nullspace_dispatch(Routes::AUTOMATIC)
    }

    pub(crate) fn nullspace_dispatch(&self, choice: Routes) -> Vec<FieldVec<F>> {
        let (m, n) = self.shape();
        if n == 0 {
            return Vec::new();
        }
        if m == 0 {
            // Every vector is in the kernel.
            let zero = if let Some(z) = F::zero_hint() {
                z
            } else {
                panic!(
                    "nullspace: m=0 with runtime-context field requires a template; \
                     supply at least one row"
                );
            };
            let one = zero.one_like();
            let mut basis = Vec::with_capacity(n);
            for f in 0..n {
                let mut v = FieldVec::zeros_from(n, &zero);
                v.set(f, one.clone());
                basis.push(v);
            }
            return basis;
        }
        let Rref {
            matrix: r,
            rank,
            pivot_cols,
            ..
        } = self.rref_with_metadata_dispatch(choice);
        let zero = r.get(0, 0).zero_like();
        let one = zero.one_like();

        let mut pivots = pivot_cols.iter().copied().peekable();
        let mut basis = Vec::with_capacity(n - rank);
        for f in 0..n {
            if pivots.next_if_eq(&f).is_some() {
                continue;
            }
            let mut v = FieldVec::zeros_from(n, &zero);
            v.set(f, one.clone());
            for (k, &pc) in pivot_cols.iter().enumerate() {
                let coef = r.get(k, f);
                if coef != zero {
                    v.set(pc, -coef);
                }
            }
            basis.push(v);
        }
        basis
    }
}

impl<F: FiniteField> Ple<FieldMatrix<F>> {
    /// Unpacks the row permutation, unit lower-trapezoidal factor and echelon
    /// factor. For rank `r`, their matrix shapes are `m × r` and `r × n`.
    /// Costs `O(m · r + r · n)` field-element copies.
    pub fn into_factors(mut self) -> (Permutation, FieldMatrix<F>, FieldMatrix<F>) {
        let (m, n) = self.matrix.shape();
        if self.matrix.is_empty() {
            let l = zero_matrix_like(m, 0, &self.matrix);
            let e = zero_matrix_like(0, n, &self.matrix);
            return (self.rows.inverse(), l, e);
        }
        let mut l = FieldMatrix::empty_scratch();
        let mut e = FieldMatrix::empty_scratch();
        split_compact(&mut self.matrix, &self.pivots, &mut l, &mut e);
        (self.rows.inverse(), l, e)
    }
}

/// The `max(m, n)` from which [`FieldMatrix::rref_with_transform`] reduces by
/// a blocked solve.
///
/// This is a measured value (@/issue/8c868cbf). For example, on fraktaali a
/// threshold that counts copies against products made orders 5 to 8 take 1.1
/// to 1.4 times the time, and blocking every rank above one leaf took 1.08
/// times at rank 9 of a 40 × 80 matrix.
/// [`BackSubstitution`] forces either arm for one call.
pub(crate) const BLOCKED_BACK_SUB_MIN_DIM: usize = 128;

/// The selected arm of [`FieldMatrix::rref_with_transform`]'s back-substitution.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BackSubRoute {
    /// Eliminate the pivot columns with the row-by-row scalar loop.
    Scalar,
    /// Eliminate the pivot columns with the panelized trsm + gemm stages.
    Blocked,
}

/// Reports the [`FieldMatrix::rref_with_transform`] back-substitution arm for a matrix
/// shape.
///
/// The choice depends on `max(m, n)`: small shapes take the scalar loop. A
/// pivot-free matrix is handled by the dispatcher before this selector is
/// called.
#[must_use]
pub fn back_sub_route(m: usize, n: usize) -> BackSubRoute {
    if m.max(n) < BLOCKED_BACK_SUB_MIN_DIM {
        BackSubRoute::Scalar
    } else {
        BackSubRoute::Blocked
    }
}

/// Blocked back-substitution for [`FieldMatrix::rref_with_transform`] on the echelon pair
/// `(x, e)` with the `(pivot_row, pivot_col)` list `pivots`. Its pivot rows
/// are the leading rows of `e`; `x` holds the active transform columns.
///
/// Scales the pivot rows to unit pivots, applies `trsm_upper` with the
/// pivot-column block to `E[pivot rows, free cols]` and `X[pivot rows, *]`,
/// and sets the pivot columns of `e` to identity columns. Non-pivot echelon
/// rows are zero, so their transform rows stay unchanged.
///
/// Returns `false` without touching `x` or `e` when `choice` or, by default,
/// [`back_sub_route`] selects the scalar loop for `(m, n)`; otherwise returns
/// `true`.
pub(crate) fn try_blocked_back_sub<F: FiniteField>(
    choice: Routes,
    x: &mut FieldMatrix<F>,
    e: &mut FieldMatrix<F>,
    pivots: &[(usize, usize)],
    m: usize,
    n: usize,
) -> bool {
    let r = pivots.len();
    if r == 0 {
        return true;
    }

    let route = match choice.back_substitution {
        BackSubstitution::Automatic => back_sub_route(m, n),
        BackSubstitution::Scalar => BackSubRoute::Scalar,
        BackSubstitution::Blocked => BackSubRoute::Blocked,
    };
    if route == BackSubRoute::Scalar {
        return false;
    }

    let zero = e.get(0, 0).zero_like();
    let one = zero.one_like();

    let pivot_rows: Vec<usize> = pivots.iter().map(|&(pi, _)| pi).collect();
    let pivot_cols: Vec<usize> = pivots.iter().map(|&(_, pc)| pc).collect();

    let is_pivot_col = {
        let mut v = vec![false; n];
        for &pc in &pivot_cols {
            v[pc] = true;
        }
        v
    };
    let free_cols: Vec<usize> = (0..n).filter(|&j| !is_pivot_col[j]).collect();
    let n_free = free_cols.len();

    for &(pi, pc) in pivots {
        let pivot_val = e.get(pi, pc);
        if pivot_val != one {
            let inv = pivot_val.inv().unwrap_or_else(|| {
                panic!(
                    "rref_with_transform blocked: pivot at ({}, {}) not invertible",
                    pi, pc
                )
            });
            scale_pivot_rows(x, e, pi, &inv);
        }
    }

    // After scaling, the pivot-column block is upper unit-triangular.
    // `trsm_upper` leaves it unmodified, so one extraction serves both
    // solves.
    let e_piv_piv = {
        let mut m_pp = FieldMatrix::new(r, r, zero.clone());
        for (ki, &pi) in pivot_rows.iter().enumerate() {
            for (kj, &pc) in pivot_cols.iter().enumerate() {
                m_pp.set(ki, kj, e.get(pi, pc));
            }
        }
        m_pp
    };

    EliminationWorkspace::<F>::with(|_, updates| {
        if n_free > 0 {
            let mut e_piv_free = FieldMatrix::new(r, n_free, zero.clone());
            for (ki, &pi) in pivot_rows.iter().enumerate() {
                for (fj, &fc) in free_cols.iter().enumerate() {
                    e_piv_free.set(ki, fj, e.get(pi, fc));
                }
            }
            trsm_upper_with_policy::<F, RecordObservations>(
                choice,
                e_piv_piv.submat(.., ..),
                e_piv_free.submat_mut(.., ..),
                Some(updates),
            );
            for (ki, &pi) in pivot_rows.iter().enumerate() {
                for (fj, &fc) in free_cols.iter().enumerate() {
                    e.set(pi, fc, e_piv_free.get(ki, fj));
                }
            }
        }

        // For `r == 1` the 1×1 unit block makes the solve the identity.
        if r > 1 {
            trsm_upper_with_policy::<F, RecordObservations>(
                choice,
                e_piv_piv.submat(.., ..),
                x.submat_mut(..r, ..),
                Some(updates),
            );
        }
    });

    for &(pi, pc) in pivots {
        for k in 0..m {
            e.set(k, pc, zero.clone());
        }
        e.set(pi, pc, one.clone());
    }

    true
}

#[cfg(test)]
mod tests {
    mod pivot_scaling {
        use super::super::*;
        use crate::field::{matrix::gemm, FieldExtension, FieldPoly};
        use crate::gfp::Fp;
        use crate::gfpn::{QuotientElement, QuotientField};
        use thread_allocations::{count, CountingAllocator};

        #[global_allocator]
        static ALLOCATOR: CountingAllocator = CountingAllocator;

        type Element = QuotientElement<Fp<7>>;

        fn pivot() -> Element {
            // x² + 1 is irreducible over Fp<7>.
            let field = QuotientField::new(
                Fp::new(0),
                FieldPoly::new(vec![Fp::new(1), Fp::new(0), Fp::new(1)]),
            )
            .unwrap();
            let pivot = field.indeterminate();
            assert_ne!(pivot, field.ext_one());
            pivot
        }

        #[test]
        fn ple_pivot_column_scaling_reuses_coefficient_buffers() {
            let pivot = pivot();
            let inverse = pivot.inv().unwrap();
            let mut a = FieldMatrix::new(4, 4, pivot.clone());
            let mut window = a.submat_mut(1.., 1..3);
            let (_, counts) = count(|| {
                scale_pivot_column(&mut window, 0, 0, &inverse);
                scale_pivot_column(&mut window, 1, 1, &inverse);
                scale_pivot_column(&mut window, 2, 0, &inverse);
            });
            assert!(counts.is_zero(), "{counts:?}");

            let mut expected = FieldMatrix::new(4, 4, pivot.clone());
            expected.set(2, 1, pivot.one_like());
            expected.set(3, 1, pivot.one_like());
            expected.set(3, 2, pivot.one_like());
            assert_eq!(a, expected);
        }

        #[test]
        fn rref_with_transform_pivot_row_scaling_reuses_coefficient_buffers() {
            let pivot = pivot();
            let inverse = pivot.inv().unwrap();
            let mut x = FieldMatrix::new(2, 3, pivot.clone());
            let mut e = FieldMatrix::new(2, 4, pivot.clone());
            let (_, counts) = count(|| scale_pivot_rows(&mut x, &mut e, 1, &inverse));
            assert!(counts.is_zero(), "{counts:?}");

            assert!(x.row(0).iter().chain(e.row(0)).all(|value| *value == pivot));
            let one = pivot.one_like();
            assert!(x.row(1).iter().chain(e.row(1)).all(|value| *value == one));
        }

        #[test]
        fn rref_with_transform_normalizes_quotient_pivots_on_both_routes() {
            let pivot = pivot();
            let one = pivot.one_like();
            let zero = pivot.zero_like();
            for (width, route) in [
                (2, BackSubRoute::Scalar),
                (BLOCKED_BACK_SUB_MIN_DIM, BackSubRoute::Blocked),
            ] {
                assert_eq!(back_sub_route(2, width), route);
                let mut a = FieldMatrix::new(2, width, zero.clone());
                a.set(0, 0, pivot.clone());
                a.set(0, 1, one.clone());
                a.set(1, 0, pivot.clone());
                a.set(1, 1, &pivot + &one);
                a.set(0, width - 1, one.clone());

                let factors = a.clone().ple();
                assert_eq!(factors.rank(), 2);
                let (_, _, echelon) = factors.into_factors();
                assert_eq!(echelon[(0, 0)], pivot);
                assert_eq!(echelon[(1, 1)], pivot);
                let (x, reduced) = a.rref_with_transform();
                assert_eq!(gemm(&x, &a), reduced);
                assert_eq!(reduced[(0, 0)], one);
                assert_eq!(reduced[(1, 1)], one);
                assert_eq!(reduced[(0, 1)], zero);
                assert_eq!(reduced[(1, 0)], zero);
            }
        }
    }

    use super::*;
    use crate::field::matrix::{fieldmatrix_new_count, gemm, reset_fieldmatrix_new_count};
    use crate::field::test_random_matrix::{
        dense_random_fp_sparse, direct_rref_oracle_fp, random_fp, random_gf2m_wide_1,
    };
    use crate::field::ConstField;
    use crate::gf2m::wide::Gf2mWide;
    use crate::gf2m::wide_config::Gf2mWideConfig;
    use crate::gf2m::{Gf2mElement, Gf2mField, Poly11b};
    use crate::gfp::Fp;
    use serial_test::serial;

    #[cfg(feature = "parallel")]
    #[test]
    fn library_pool_wait_preserves_ple_observations() {
        crate::field::matrix::tests::assert_library_wait_preserves(
            || {
                record_ple_panel_cols(8);
                record_ple_base_route(4, PleBaseRoute::ScalarBase);
            },
            || {
                record_ple_panel_cols(16);
                record_ple_base_route(2, PleBaseRoute::BlockRecursive);
            },
            || {
                (
                    MAX_EFFECTIVE_PANEL_DISPATCH_COLS.get(),
                    LAST_EFFECTIVE_PLE_BASE_ROUTE.get(),
                )
            },
        );
    }

    const MERSENNE_31: u64 = 2_147_483_647;

    type Gf2m8 = Gf2mWide<1, Poly11b>;

    /// Gf2mWide<16>: Conway polynomial x^16 + x^5 + x^3 + x^2 + 1 (`@/citation/Lubeck2024`)
    /// → low 16 bits 0x002D (with implicit leading one at bit 16).
    struct PleGf2m16Cfg;
    impl Gf2mWideConfig<1> for PleGf2m16Cfg {
        const M: usize = 16;
        const MODULUS: [u64; 1] = [0x002D];
        const NAME: &'static str = "PleGf2m16Cfg";
    }
    type Gf2m16 = Gf2mWide<1, PleGf2m16Cfg>;

    fn random_gf2m8(rows: usize, cols: usize, seed: u64) -> FieldMatrix<Gf2m8> {
        random_gf2m_wide_1::<Poly11b>(rows, cols, seed)
    }

    fn random_gf2m16(rows: usize, cols: usize, seed: u64) -> FieldMatrix<Gf2m16> {
        random_gf2m_wide_1::<PleGf2m16Cfg>(rows, cols, seed)
    }

    fn oracle_tuple<F: FiniteField>(
        f: Ple<FieldMatrix<F>>,
    ) -> (Permutation, FieldMatrix<F>, FieldMatrix<F>, usize) {
        let rank = f.rank();
        let (p, l, e) = f.into_factors();
        (p, l, e, rank)
    }

    /// Reconstructs `P · L · E` and compares to `a`. Returns the rank.
    fn check_ple<F: FiniteField>(a: &FieldMatrix<F>) -> usize {
        check_ple_factors(a, oracle_tuple(a.clone().ple()))
    }

    fn check_ple_factors<F: FiniteField>(
        a: &FieldMatrix<F>,
        (p, l, e, r): (Permutation, FieldMatrix<F>, FieldMatrix<F>, usize),
    ) -> usize {
        assert_eq!(l.rows(), a.rows());
        assert_eq!(e.cols(), a.cols());
        assert_eq!(l.cols(), r, "L cols ({}) != rank ({})", l.cols(), r);
        assert_eq!(e.rows(), r, "E rows ({}) != rank ({})", e.rows(), r);
        let le = if r == 0 {
            // L is m×0, E is 0×n; product is the m×n zero matrix.
            // gemm panics on (m×0)·(0×n) for runtime-context fields if
            // both factors are storage-empty. Build the zero matrix
            // directly.
            zero_matrix_like(a.rows(), a.cols(), a)
        } else {
            gemm(&l, &e)
        };
        let rebuild = p.apply(&le);
        assert_eq!(rebuild, *a, "P · L · E != A");
        if r > 0 {
            let zero = a.get(0, 0).zero_like();
            let mut last: isize = -1;
            for i in 0..r {
                let mut found: Option<usize> = None;
                for j in 0..e.cols() {
                    if e.get(i, j) != zero {
                        found = Some(j);
                        break;
                    }
                }
                let pp = found.expect("E row should have a leading non-zero entry");
                assert!(
                    (pp as isize) > last,
                    "E pivot at row {} is column {}, expected > {}",
                    i,
                    pp,
                    last
                );
                last = pp as isize;
            }
        }
        if l.rows() > 0 && l.cols() > 0 {
            let zero = a.get(0, 0).zero_like();
            let one = zero.one_like();
            for i in 0..l.rows() {
                for j in 0..l.cols() {
                    if i == j {
                        assert_eq!(l.get(i, j), one, "L[{}, {}] expected 1", i, j);
                    } else if j > i {
                        assert_eq!(l.get(i, j), zero, "L[{}, {}] expected 0", i, j);
                    }
                }
            }
        }
        r
    }

    #[test]
    fn packed_ple_satisfies_the_field_matrix_contract() {
        use crate::alg::rref::TableSchedule;
        use crate::BitMatrix;

        fn unpack(a: &BitMatrix) -> FieldMatrix<Fp<2>> {
            let mut field = FieldMatrix::zeros(a.rows(), a.cols());
            for row in 0..a.rows() {
                if !a.cols().is_multiple_of(64) {
                    assert_eq!(a.row_words(row).last().unwrap() >> (a.cols() % 64), 0);
                }
                for col in 0..a.cols() {
                    field.set(row, col, Fp::new(u64::from(a.get(row, col))));
                }
            }
            field
        }

        let check = |a: &BitMatrix| {
            let field = unpack(a);
            let expected = ple_scalar_oracle(&field);
            assert_eq!(a.rank(), expected.3);
            // A zero budget keeps one table; two and four full-width tables
            // are the other first-stripe counts the default selects.
            let row_bytes = a.cols().div_ceil(64) * 8;
            let schedules = (1..=10).flat_map(|bits| {
                [0, 2, 4].map(|tables| TableSchedule::new(bits, tables * (row_bytes << bits)))
            });
            for held in std::iter::once(a.clone().ple())
                .chain(schedules.map(|schedule| a.clone().ple_with_schedule(schedule)))
            {
                let r = held.rank();
                let (p, l, e) = held.into_factors();
                let factors = (p, unpack(&l), unpack(&e), r);
                assert_eq!(factors, expected, "shape {:?}", field.shape());
                check_ple_factors(&field, factors);
            }
        };
        for n in [0, 1, 63, 64, 65, 129] {
            check(&BitMatrix::identity(n));
            check(&BitMatrix::zeros(n, n));
            check(&BitMatrix::random_seeded(n, n, 91));
        }
        for (m, n) in [
            (0, 65),
            (65, 0),
            (65, 65),
            (65, 131),
            (137, 65),
            (19, 513),
            (137, 577),
            (73, 700),
        ] {
            let mut a = BitMatrix::random_seeded(m, n, 17);
            for row in 0..m {
                for col in 0..n {
                    if row.is_multiple_of(5)
                        || col.is_multiple_of(3)
                        || (n == 700 && !col.is_multiple_of(11))
                    {
                        a.set(row, col, false);
                    }
                }
            }
            check(&a);
        }
    }

    #[test]
    fn test_ple_random_fp7() {
        for seed in 0..5u64 {
            let m = 4 + (seed as usize % 3);
            let n = 5 + (seed as usize % 3);
            let a = random_fp::<7>(m, n, seed);
            check_ple(&a);
        }
    }

    #[test]
    fn test_ple_random_fp65521() {
        for seed in 0..5u64 {
            let a = random_fp::<65521>(5, 6, seed);
            check_ple(&a);
        }
    }

    #[test]
    fn test_ple_random_mersenne31() {
        for seed in 0..5u64 {
            let a = random_fp::<MERSENNE_31>(6, 5, seed);
            check_ple(&a);
        }
    }

    #[test]
    fn test_ple_random_gf2m8() {
        for seed in 0..5u64 {
            let a = random_gf2m8(5, 6, seed);
            check_ple(&a);
        }
    }

    #[test]
    fn test_ple_random_gf2m16() {
        for seed in 0..3u64 {
            let a = random_gf2m16(4, 5, seed);
            check_ple(&a);
        }
    }

    #[test]
    fn test_ple_rank_deficient_duplicated_row() {
        let mut a = random_fp::<MERSENNE_31>(4, 4, 0xDEAD);
        for j in 0..4 {
            let v = a.get(0, j);
            a.set(2, j, v);
        }
        let r = check_ple(&a);
        assert!(r <= 3, "rank ≤ 3 with duplicated row, got {}", r);
    }

    #[test]
    fn test_ple_rank_deficient_zero_row() {
        let mut a = random_fp::<MERSENNE_31>(4, 4, 0xBEEF);
        for j in 0..4 {
            a.set(3, j, Fp::<MERSENNE_31>::new(0));
        }
        let r = check_ple(&a);
        assert!(r <= 3, "rank ≤ 3 with zero row, got {}", r);
    }

    #[test]
    fn test_ple_rank_deficient_scaled_column() {
        let mut a = random_fp::<MERSENNE_31>(4, 4, 0xCAFE);
        for i in 0..4 {
            let scaled = a.get(i, 0) * Fp::<MERSENNE_31>::new(3);
            a.set(i, 2, scaled);
        }
        let r = check_ple(&a);
        assert!(r <= 3, "rank ≤ 3, got {}", r);
    }

    #[test]
    fn test_ple_rank_deficient_zero_matrix() {
        let a = FieldMatrix::<Fp<MERSENNE_31>>::zeros(4, 4);
        let (_p, l, e, r) = oracle_tuple(a.clone().ple());
        assert_eq!(r, 0);
        assert_eq!(l.shape(), (4, 0));
        assert_eq!(e.shape(), (0, 4));
        check_ple(&a);
    }

    #[test]
    fn test_ple_rank_deficient_outer_product() {
        let m = 5;
        let n = 4;
        let mut a = FieldMatrix::<Fp<MERSENNE_31>>::zeros(m, n);
        let u: Vec<Fp<MERSENNE_31>> = (1..=m as u64).map(Fp::<MERSENNE_31>::new).collect();
        let v: Vec<Fp<MERSENNE_31>> = (1..=n as u64).map(Fp::<MERSENNE_31>::new).collect();
        for (i, &ui) in u.iter().enumerate().take(m) {
            for (j, &vj) in v.iter().enumerate().take(n) {
                a.set(i, j, ui * vj);
            }
        }
        let r = check_ple(&a);
        assert_eq!(r, 1, "outer product has rank 1");
    }

    proptest::proptest! {
        #![proptest_config(proptest::test_runner::Config { cases: 8, .. proptest::test_runner::Config::default() })]

        #[test]
        fn prop_ple_rank_deficient_factored(seed in 0u64..1000) {
            // 4×5 matrix with rank ≤ 2 by construction.
            let f1 = random_fp::<MERSENNE_31>(4, 2, seed);
            let f2 = random_fp::<MERSENNE_31>(2, 5, seed.wrapping_add(1));
            let a = gemm(&f1, &f2);
            let (p, l, e, r) = oracle_tuple(a.clone().ple());
            proptest::prop_assert!(r <= 2, "got rank {}", r);
            let le = if r == 0 {
                zero_matrix_like(a.rows(), a.cols(), &a)
            } else {
                gemm(&l, &e)
            };
            let rebuild = p.apply(&le);
            proptest::prop_assert_eq!(rebuild, a);
        }
    }

    fn check_row_echelon<F: FiniteField>(a: &FieldMatrix<F>) {
        let (x, e) = a.row_echelon();
        let xa = gemm(&x, a);
        assert_eq!(xa, e, "X · A != E");
        let zero = a.get(0, 0).zero_like();
        let mut last: isize = -1;
        for i in 0..e.rows() {
            let mut found: Option<usize> = None;
            for j in 0..e.cols() {
                if e.get(i, j) != zero {
                    found = Some(j);
                    break;
                }
            }
            if let Some(p) = found {
                assert!(
                    (p as isize) > last,
                    "row_echelon order violated at row {}",
                    i
                );
                last = p as isize;
                for k in (i + 1)..e.rows() {
                    assert_eq!(
                        e.get(k, p),
                        zero,
                        "below pivot ({}, {}) non-zero at row {}",
                        i,
                        p,
                        k
                    );
                }
            }
        }
    }

    fn check_rref<F: FiniteField>(a: &FieldMatrix<F>) {
        let (x, r) = a.rref_with_transform();
        let xa = gemm(&x, a);
        assert_eq!(xa, r, "X · A != R");
        let zero = a.get(0, 0).zero_like();
        let one = zero.one_like();
        let mut last: isize = -1;
        for i in 0..r.rows() {
            let mut found: Option<usize> = None;
            for j in 0..r.cols() {
                if r.get(i, j) != zero {
                    found = Some(j);
                    break;
                }
            }
            if let Some(p) = found {
                assert!((p as isize) > last, "rref pivot order at row {}", i);
                last = p as isize;
                assert_eq!(r.get(i, p), one, "rref leading not 1");
                for k in 0..r.rows() {
                    if k != i {
                        assert_eq!(r.get(k, p), zero, "rref pivot col {} non-zero at {}", p, k);
                    }
                }
            }
        }
    }

    #[test]
    fn test_row_echelon_random_mersenne31() {
        for seed in 0..3u64 {
            let a = random_fp::<MERSENNE_31>(5, 6, seed);
            check_row_echelon(&a);
        }
    }

    #[test]
    fn test_rref_random_mersenne31() {
        for seed in 0..3u64 {
            let a = random_fp::<MERSENNE_31>(5, 6, seed);
            check_rref(&a);
        }
    }

    #[test]
    fn test_row_echelon_random_gf2m8() {
        for seed in 0..3u64 {
            let a = random_gf2m8(4, 5, seed);
            check_row_echelon(&a);
        }
    }

    #[test]
    fn test_rref_random_gf2m8() {
        for seed in 0..3u64 {
            let a = random_gf2m8(4, 5, seed);
            check_rref(&a);
        }
    }

    /// One-row inputs of width `n`: a leading entry other than one, a
    /// leading zero and a zero row; only the zero row at `n = 0`.
    fn one_row_inputs(n: usize) -> Vec<FieldMatrix<Fp<MERSENNE_31>>> {
        let zero = FieldMatrix::new(1, n, Fp::<MERSENNE_31>::new(0));
        if n == 0 {
            return vec![zero];
        }
        let mut leading = random_fp::<MERSENNE_31>(1, n, n as u64);
        leading.set(0, 0, Fp::new(5));
        let mut leading_zero = leading.clone();
        leading_zero.set(0, 0, Fp::new(0));
        if n > 1 {
            leading_zero.set(0, 1, Fp::new(7));
        }
        vec![leading, leading_zero, zero]
    }

    const ONE_ROW_WIDTHS: [usize; 6] = [0, 1, 2, 63, 64, 65];

    #[test]
    fn one_row_echelon_transform_matches_ple_route() {
        for n in ONE_ROW_WIDTHS {
            for a in one_row_inputs(n) {
                if n == 0 {
                    // The public entry points return before either route.
                    let one = FieldMatrix::new(1, 1, Fp::<MERSENNE_31>::new(1));
                    assert_eq!(a.row_echelon(), (one.clone(), a.clone()));
                    assert_eq!(a.rref_with_transform(), (one, a.clone()));
                    continue;
                }
                let (p, x, e) = a.echelon_transform_columns(Routes::AUTOMATIC);
                let (q, y, f) = EliminationWorkspace::with_local(|w, updates| {
                    let held = a.clone().ple_in::<RecordObservations>(
                        Routes::AUTOMATIC,
                        SchurProduct::Fused,
                        &mut w.block,
                        updates,
                    );
                    a.transform_columns_in(Routes::AUTOMATIC, held, updates)
                });
                assert_eq!(p.indices(), q.indices(), "n = {n}");
                assert_eq!((x, e), (y, f), "n = {n}");
            }
        }
    }

    /// The shortcut returns the row unscaled; `rref_with_transform` scales
    /// the pivot row after it, so its transform is the pivot's inverse.
    #[test]
    fn one_row_public_echelon_forms() {
        let one = Fp::<MERSENNE_31>::new(1);
        for n in ONE_ROW_WIDTHS {
            for a in one_row_inputs(n) {
                let (x, e) = a.row_echelon();
                assert_eq!(x, FieldMatrix::new(1, 1, one), "n = {n}");
                assert_eq!(e, a, "n = {n}");

                let (t, r) = a.rref_with_transform();
                assert_eq!(gemm(&t, &a), r, "n = {n}");
                let lead = a.row(0).iter().copied().find(|v| *v != Fp::new(0));
                let scale = lead.map_or(one, |v| v.inv().unwrap());
                assert_eq!(t, FieldMatrix::new(1, 1, scale), "n = {n}");
                let mut scaled = a.clone();
                for j in 0..n {
                    scaled.set(0, j, a.get(0, j) * scale);
                }
                assert_eq!(r, scaled, "n = {n}");
                if lead.is_some() {
                    assert_eq!(r.row(0).iter().find(|v| **v != Fp::new(0)), Some(&one));
                }
            }
        }
    }

    #[test]
    fn test_row_echelon_rank_deficient() {
        let f1 = random_fp::<MERSENNE_31>(4, 2, 0x55);
        let f2 = random_fp::<MERSENNE_31>(2, 5, 0xAA);
        let a = gemm(&f1, &f2);
        check_row_echelon(&a);
        check_rref(&a);
    }

    fn dense_random_fp_seeded<const P: u64>(
        rows: usize,
        cols: usize,
        density: f64,
        seed: u64,
    ) -> FieldMatrix<Fp<P>> {
        dense_random_fp_sparse::<P>(rows, cols, density, seed)
    }

    /// Returns the pivot columns of an RREF matrix in ascending order.
    #[cfg(test)]
    fn pivot_cols_of_rref<F: FiniteField>(r: &FieldMatrix<F>) -> Vec<usize> {
        let (m, n) = r.shape();
        let zero = if m == 0 || n == 0 {
            return Vec::new();
        } else {
            r.get(0, 0).zero_like()
        };
        let mut pivots = Vec::new();
        let mut last: isize = -1;
        for i in 0..m {
            let start = (last + 1).max(0) as usize;
            let mut found: Option<usize> = None;
            for j in start..n {
                if r.get(i, j) != zero {
                    found = Some(j);
                    break;
                }
            }
            if let Some(p) = found {
                pivots.push(p);
                last = p as isize;
            } else {
                break;
            }
        }
        pivots
    }

    /// Asserts `FieldMatrix::rref` produces the canonical RREF — bit-exact
    /// equal to the textbook Gauss-Jordan oracle.
    #[cfg(test)]
    fn check_canonical_rref_fp<const P: u64>(a: &FieldMatrix<Fp<P>>) {
        let got = a.rref().0;
        let expected = direct_rref_oracle_fp(a);
        assert_eq!(
            got,
            expected,
            "FieldMatrix::rref != canonical (direct_rref_oracle_fp)\n\
             got pivots:      {:?}\n\
             expected pivots: {:?}",
            pivot_cols_of_rref(&got),
            pivot_cols_of_rref(&expected),
        );
    }

    #[test]
    fn test_rref_canonical_15x17_gf7_seed1_structural_correctness() {
        let a = dense_random_fp_seeded::<7>(15, 17, 0.05, 1);
        check_canonical_rref_fp(&a);
        let got = a.rref().0;
        assert_eq!(
            a.rank(),
            pivot_cols_of_rref(&got).len(),
            "rank(15x17 GF(7)/seed=1) must match canonical pivot count"
        );
    }

    #[test]
    fn test_rref_canonical_known_buggy_cells() {
        // (pre-XOR seed, rows, cols, density, expected canonical pivots)
        let cells: &[(u64, usize, usize, f64, &[usize])] = &[
            (0x8, 3, 5, 0.5, &[1, 2, 4]),
            (0x19, 8, 8, 0.05, &[1, 3, 5]),
            (0x1f, 8, 8, 0.05, &[1, 2, 4, 5]),
            (0x4, 8, 8, 0.25, &[0, 2, 3, 4, 6, 7]),
            (0xc, 8, 8, 0.25, &[0, 2, 4, 5, 6, 7]),
        ];
        for &(seed, rows, cols, density, expected_pivots) in cells {
            let a = dense_random_fp_seeded::<7>(rows, cols, density, seed ^ 0xF1AB_CAFE);
            check_canonical_rref_fp(&a);
            let got = a.rref().0;
            let got_pivots = pivot_cols_of_rref(&got);
            assert_eq!(
                got_pivots, expected_pivots,
                "canonical pivot regression: seed={seed:#x} rows={rows} cols={cols} \
                 density={density}: got {got_pivots:?}, expected {expected_pivots:?}",
            );
        }
    }

    #[test]
    fn test_rref_canonical_markowitz_grid_sweep_fp7() {
        const SHAPES: &[(usize, usize)] = &[(1, 1), (3, 5), (5, 3), (8, 8), (15, 17), (24, 24)];
        const DENSITIES: &[f64] = &[0.0_f64, 0.05, 0.25, 0.5, 0.9];
        let mut divergent = 0usize;
        for seed in 0u64..32 {
            for &(rows, cols) in SHAPES {
                for &density in DENSITIES {
                    let a = dense_random_fp_seeded::<7>(rows, cols, density, seed ^ 0xF1AB_CAFE);
                    let got = a.rref().0;
                    let expected = direct_rref_oracle_fp(&a);
                    if got != expected {
                        divergent += 1;
                        eprintln!(
                            "DIVERGE: seed={seed:#x} rows={rows} cols={cols} density={density} \
                             got_pivots={:?} expected_pivots={:?}",
                            pivot_cols_of_rref(&got),
                            pivot_cols_of_rref(&expected),
                        );
                    }
                }
            }
        }
        assert_eq!(
            divergent, 0,
            "canonical-RREF divergence count: expected 0, got {divergent}; \
             see eprintln output above for the failing cells"
        );
    }

    // Rank-deficient inputs `A = F · G` with `F` rows×rank, `G` rank×cols and
    // `rank = min(rows, cols) − 1`.
    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(128))]

        #[test]
        fn proptest_field_matrix_rref_canonical_rank_deficient(
            rows in 4usize..=16,
            cols in 4usize..=16,
            seed in proptest::prelude::any::<u64>(),
        ) {
            let rank = rows.min(cols) - 1;
            let f7 = random_fp::<7>(rows, rank, seed);
            let g7 = random_fp::<7>(rank, cols, seed.wrapping_add(1));
            let a7 = gemm(&f7, &g7);
            proptest::prop_assert!(
                a7.rank() < rows.min(cols),
                "product matrix should have rank < min(rows,cols)"
            );
            let got = a7.rref().0;
            let expected = direct_rref_oracle_fp(&a7);
            proptest::prop_assert_eq!(
                got, expected,
                "FieldMatrix::rref != canonical oracle on GF(7) rank-deficient input"
            );

            let f251 = random_fp::<251>(rows, rank, seed.wrapping_add(2));
            let g251 = random_fp::<251>(rank, cols, seed.wrapping_add(3));
            let a251 = gemm(&f251, &g251);
            let got2 = a251.rref().0;
            let expected2 = direct_rref_oracle_fp(&a251);
            proptest::prop_assert_eq!(
                got2, expected2,
                "FieldMatrix::rref != canonical oracle on GF(251) rank-deficient input"
            );
        }
    }

    fn check_nullspace<F: FiniteField>(a: &FieldMatrix<F>) {
        let basis = a.nullspace();
        let r = a.rank();
        let n = a.cols();
        assert_eq!(basis.len(), n - r, "nullspace size != n − rank");
        let zero = a.get(0, 0).zero_like();
        for (k, v) in basis.iter().enumerate() {
            assert_eq!(v.len(), n, "basis[{}] wrong length", k);
            for i in 0..a.rows() {
                let mut acc = zero.clone();
                for j in 0..n {
                    acc += a.get(i, j) * v.get(j).clone();
                }
                assert_eq!(acc, zero, "a · basis[{}] non-zero at row {}", k, i);
            }
        }
        if !basis.is_empty() {
            let cols = basis.len();
            let mut stacked = FieldMatrix::new(n, cols, zero);
            for (k, v) in basis.iter().enumerate() {
                for i in 0..n {
                    stacked.set(i, k, v.get(i).clone());
                }
            }
            assert_eq!(stacked.rank(), cols, "nullspace not LI");
        }
    }

    #[test]
    fn test_nullspace_random_mersenne31() {
        for seed in 0..3u64 {
            let a = random_fp::<MERSENNE_31>(4, 6, seed);
            check_nullspace(&a);
        }
    }

    #[test]
    fn test_nullspace_rank_deficient() {
        let f1 = random_fp::<MERSENNE_31>(5, 2, 0x11);
        let f2 = random_fp::<MERSENNE_31>(2, 6, 0x22);
        let a = gemm(&f1, &f2);
        check_nullspace(&a);
    }

    #[test]
    fn test_nullspace_full_rank_square() {
        let a = FieldMatrix::<Fp<MERSENNE_31>>::identity(4);
        let basis = a.nullspace();
        assert!(basis.is_empty());
    }

    #[test]
    fn test_nullspace_zero_matrix() {
        let a = FieldMatrix::<Fp<MERSENNE_31>>::zeros(3, 4);
        let basis = a.nullspace();
        assert_eq!(basis.len(), 4);
    }

    #[test]
    fn held_ple_solves_several_rhs_after_one_elimination() {
        type F = Fp<7>;
        let mut a = FieldMatrix::<F>::identity(4);
        for i in 0..4 {
            a.set(i, i, F::new((i + 2) as u64));
        }
        a.set(1, 0, F::new(4));
        a.set(0, 2, F::new(6));
        let perm = Permutation::from_indices(vec![3, 0, 1, 2]);
        let a = perm.apply(&a);
        reset_last_effective_ple_base_route();
        let held = a.clone().ple();
        assert!(last_effective_ple_base_route().is_some());
        reset_last_effective_ple_base_route();
        let solutions = random_fp::<7>(4, 7, 213);
        let b = gemm(&a, &solutions);
        crate::field::panel_gemm::release_thread_scratch();
        assert_eq!(held.solve_batch(&b), Some(solutions.clone()));
        for j in 0..b.cols() {
            let rhs = (0..4).map(|i| b.get(i, j)).collect();
            let x = (0..4).map(|i| solutions.get(i, j)).collect();
            assert_eq!(held.solve(&rhs), Some(x));
        }
        let inverse = held.inv().unwrap();
        assert_eq!(crate::field::panel_gemm::retained_thread_scratch_bytes(), 0);
        assert_eq!(gemm(&a, &inverse), FieldMatrix::identity(4));
        assert!(last_effective_ple_base_route().is_none());
    }

    #[test]
    fn test_rank_matches_independent_construction_fp_m31() {
        type F = Fp<MERSENNE_31>;
        let m = 8;
        let n = 6;
        for &target_rank in &[1usize, 2, 3, 4, 5] {
            let mut a = FieldMatrix::<F>::zeros(m, n);
            for i in 0..target_rank {
                // ∑ e_i ⊗ e_i has an r × r identity submatrix, hence rank r.
                a.set(i, i, F::new(1));
            }
            assert_eq!(
                a.rank(),
                target_rank,
                "rank mismatch: built {}-rank matrix from {} canonical-basis outer products, got rank()={}",
                target_rank,
                target_rank,
                a.rank()
            );
        }

        // a = u1 ⊗ v1 + u2 ⊗ v2 with u1, u2 and v1, v2 linearly independent.
        let u1: Vec<F> = (0..m).map(|j| F::new(j as u64 + 1)).collect();
        let u2: Vec<F> = (0..m).map(|j| F::new(((m - j) as u64) * 7 + 13)).collect();
        let v1: Vec<F> = (0..n).map(|j| F::new(j as u64 + 2)).collect();
        let v2: Vec<F> = (0..n).map(|j| F::new(((n - j) as u64) * 5 + 17)).collect();
        let mut a = FieldMatrix::<F>::zeros(m, n);
        for r in 0..m {
            for c in 0..n {
                a.set(r, c, u1[r] * v1[c] + u2[r] * v2[c]);
            }
        }
        assert_eq!(
            a.rank(),
            2,
            "rank mismatch: u1⊗v1 + u2⊗v2 should be rank 2, got rank()={}",
            a.rank()
        );
    }

    #[test]
    fn test_ple_identity() {
        let a = FieldMatrix::<Fp<MERSENNE_31>>::identity(4);
        assert_eq!(check_ple(&a), 4);
    }

    #[test]
    fn test_ple_all_ones() {
        let a = FieldMatrix::<Fp<MERSENNE_31>>::ones(3, 4);
        assert_eq!(check_ple(&a), 1);
    }

    #[test]
    fn test_ple_single_column() {
        let mut a = FieldMatrix::<Fp<MERSENNE_31>>::zeros(5, 1);
        a.set(2, 0, Fp::<MERSENNE_31>::new(7));
        a.set(4, 0, Fp::<MERSENNE_31>::new(3));
        assert_eq!(check_ple(&a), 1);
    }

    #[test]
    fn test_ple_single_row() {
        let mut a = FieldMatrix::<Fp<MERSENNE_31>>::zeros(1, 5);
        a.set(0, 2, Fp::<MERSENNE_31>::new(3));
        assert_eq!(check_ple(&a), 1);
    }

    #[test]
    fn test_ple_wide() {
        let a = random_fp::<MERSENNE_31>(3, 10, 0xAB);
        let r = check_ple(&a);
        assert!(r <= 3);
    }

    #[test]
    fn test_ple_tall() {
        let a = random_fp::<MERSENNE_31>(10, 3, 0xCD);
        let r = check_ple(&a);
        assert!(r <= 3);
    }

    #[test]
    fn test_ple_zero_matrix_edge() {
        let a = FieldMatrix::<Fp<MERSENNE_31>>::zeros(5, 7);
        let r = a.clone().ple().rank();
        assert_eq!(r, 0);
    }

    #[test]
    fn test_zero_width_edge_does_not_panic() {
        let a = FieldMatrix::<Fp<MERSENNE_31>>::zeros(4, 0);
        let (_p, l, e, r) = oracle_tuple(a.clone().ple());
        assert_eq!(r, 0);
        assert_eq!(l.shape(), (4, 0));
        assert_eq!(e.shape(), (0, 0));
        let (x, e) = a.row_echelon();
        assert_eq!(x.shape(), (4, 4));
        assert_eq!(e.shape(), (4, 0));
        for i in 0..4 {
            for j in 0..4 {
                let expected = if i == j {
                    Fp::<MERSENNE_31>::new(1)
                } else {
                    Fp::<MERSENNE_31>::new(0)
                };
                assert_eq!(
                    x.get(i, j),
                    expected,
                    "row_echelon X must be identity at ({i}, {j})"
                );
            }
        }
        let (e2, rank) = a.rref();
        assert_eq!(rank, 0);
        assert_eq!(e2.shape(), (4, 0));
        let ns = a.nullspace();
        assert_eq!(ns.len(), 0);
        assert_eq!(a.rank(), 0);
    }

    #[test]
    fn test_ple_empty_runtime_field_edges_do_not_panic() {
        let field = Gf2mField::new(4, 0b10011);

        let zero_rows = FieldMatrix::<Gf2mElement>::new(0, 3, field.element(0));
        let (p, l, e, r) = oracle_tuple(zero_rows.clone().ple());
        assert_eq!(r, 0);
        assert_eq!(p.len(), 0);
        assert_eq!(l.shape(), (0, 0));
        assert_eq!(e.shape(), (0, 3));

        let (x, echelon) = zero_rows.row_echelon();
        assert_eq!(x.shape(), (0, 0));
        assert_eq!(echelon.shape(), (0, 3));

        let zero_cols = FieldMatrix::<Gf2mElement>::new(3, 0, field.element(0));
        let (p, l, e, r) = oracle_tuple(zero_cols.clone().ple());
        assert_eq!(r, 0);
        assert_eq!(p.len(), 3);
        assert_eq!(l.shape(), (3, 0));
        assert_eq!(e.shape(), (0, 0));
    }

    #[test]
    fn test_ple_gf2m8_edge_cases() {
        let id = FieldMatrix::<Gf2m8>::identity(4);
        check_ple(&id);
        let zeros = FieldMatrix::<Gf2m8>::zeros(3, 5);
        let r = zeros.ple().rank();
        assert_eq!(r, 0);
        let tall = random_gf2m8(8, 3, 0x5A);
        check_ple(&tall);
        let wide = random_gf2m8(3, 8, 0xA5);
        check_ple(&wide);
    }

    #[test]
    #[serial]
    fn test_ple_allocation_budget_n4_fp_m31() {
        let a = random_fp::<MERSENNE_31>(4, 4, 0xC3F4);
        crate::field::panel_gemm::release_thread_scratch();
        reset_fieldmatrix_new_count();
        let _ = a.ple();
        let allocs = fieldmatrix_new_count();
        assert_eq!(
            allocs, EXPECTED_PLE_N4,
            "ple(4×4) allocs should be exactly {EXPECTED_PLE_N4}; got {allocs}"
        );
    }

    #[test]
    #[serial]
    fn test_ple_allocation_budget_n64_fp_m31() {
        let a = random_fp::<MERSENNE_31>(64, 64, 0xC3F8);
        crate::field::panel_gemm::release_thread_scratch();
        reset_fieldmatrix_new_count();
        let _ = a.ple();
        let allocs = fieldmatrix_new_count();
        assert_eq!(
            allocs, EXPECTED_PLE_N64,
            "ple(64×64) allocs should be exactly {EXPECTED_PLE_N64}; got {allocs}"
        );
    }

    #[test]
    #[serial]
    #[ignore = "slow: PLE decomposition on Fp<MERSENNE_31> 1024×1024 matrix"]
    fn test_ple_allocation_budget_n1024_fp_m31() {
        let a = random_fp::<MERSENNE_31>(1024, 1024, 0xC3FA);
        crate::field::panel_gemm::release_thread_scratch();
        reset_fieldmatrix_new_count();
        let _ = a.ple();
        let allocs = fieldmatrix_new_count();
        assert!(
            allocs <= MAX_PLE_N1024,
            "cold matrix allocations {allocs} exceed {MAX_PLE_N1024}"
        );
    }

    #[test]
    #[serial]
    fn test_row_echelon_allocation_budget_n64_fp_m31() {
        let a = random_fp::<MERSENNE_31>(64, 64, 0xC3FB);
        crate::field::panel_gemm::release_thread_scratch();
        reset_fieldmatrix_new_count();
        let _ = a.row_echelon();
        let allocs = fieldmatrix_new_count();
        assert_eq!(
            allocs, EXPECTED_ROW_ECHELON_N64,
            "row_echelon(64×64) allocs should be exactly {EXPECTED_ROW_ECHELON_N64}; got {allocs}"
        );
    }

    #[test]
    #[serial]
    fn test_rref_with_transform_allocation_budget_n64_fp_m31() {
        let a = random_fp::<MERSENNE_31>(64, 64, 0xC3FC);
        crate::field::panel_gemm::release_thread_scratch();
        reset_fieldmatrix_new_count();
        let _ = a.rref_with_transform();
        let allocs = fieldmatrix_new_count();
        assert_eq!(
            allocs, EXPECTED_RREF_WITH_TRANSFORM_N64,
            "rref_with_transform(64×64) allocs should be exactly {EXPECTED_RREF_WITH_TRANSFORM_N64}; got {allocs}"
        );
    }

    // Cold matrix construction and growth counts at the default selectors.
    const EXPECTED_PLE_N4: u64 = 5;
    const EXPECTED_PLE_N64: u64 = 15;
    const MAX_PLE_N1024: u64 = 4736;
    const EXPECTED_ROW_ECHELON_N64: u64 = 19;
    // Below `BLOCKED_BACK_SUB_MIN_DIM`, `rref_with_transform` runs the scalar loop and
    // allocates what `row_echelon` does.
    const EXPECTED_RREF_WITH_TRANSFORM_N64: u64 = EXPECTED_ROW_ECHELON_N64;

    // Word boundaries (0, 1, 63, 64, 65) and the 16-byte AVX2 boundary
    // (15, 16, 17).
    const PANEL_BOUNDARY_LENS: &[usize] = &[0, 1, 15, 16, 17, 63, 64, 65];

    /// Prints the median of five `FieldMatrix::ple` timings on a `256 × 256`
    /// GF(251) matrix; asserts nothing.
    #[test]
    #[ignore = "slow: wall-time probe for panelized PLE; informational only"]
    fn test_ple_panelized_wall_time_probe_gf251_256_uniform() {
        let n = 256;
        let a = random_fp::<251>(n, n, 0xC3FAu64);
        for _ in 0..3 {
            let _ = a.clone().ple();
        }
        let mut samples: Vec<u128> = Vec::new();
        for _ in 0..5 {
            let work = a.clone();
            let start = std::time::Instant::now();
            let _ = work.ple();
            samples.push(start.elapsed().as_micros());
        }
        samples.sort();
        let median_us = samples[samples.len() / 2];
        eprintln!("pluq GF(251) n=256 uniform median: {median_us} µs (samples {samples:?})");
    }

    #[test]
    #[ignore = "slow: full panelized PLE wall-time sweep"]
    fn test_ple_panelized_wall_time_full_sweep() {
        const CELLS: &[(u64, &str, usize, &str)] = &[
            (7, "GF(7)", 64, "uniform"),
            (7, "GF(7)", 64, "deficient"),
            (7, "GF(7)", 256, "uniform"),
            (7, "GF(7)", 256, "deficient"),
            (7, "GF(7)", 1024, "uniform"),
            (7, "GF(7)", 1024, "deficient"),
            (31, "GF(31)", 64, "uniform"),
            (31, "GF(31)", 64, "deficient"),
            (31, "GF(31)", 256, "uniform"),
            (31, "GF(31)", 256, "deficient"),
            (31, "GF(31)", 1024, "uniform"),
            (31, "GF(31)", 1024, "deficient"),
            (127, "GF(127)", 64, "uniform"),
            (127, "GF(127)", 64, "deficient"),
            (127, "GF(127)", 256, "uniform"),
            (127, "GF(127)", 256, "deficient"),
            (127, "GF(127)", 1024, "uniform"),
            (127, "GF(127)", 1024, "deficient"),
            (241, "GF(241)", 64, "uniform"),
            (241, "GF(241)", 64, "deficient"),
            (241, "GF(241)", 256, "uniform"),
            (241, "GF(241)", 256, "deficient"),
            (241, "GF(241)", 1024, "uniform"),
            (241, "GF(241)", 1024, "deficient"),
            (251, "GF(251)", 64, "uniform"),
            (251, "GF(251)", 64, "deficient"),
            (251, "GF(251)", 256, "uniform"),
            (251, "GF(251)", 256, "deficient"),
            (251, "GF(251)", 1024, "uniform"),
            (251, "GF(251)", 1024, "deficient"),
            (65521, "GF(65521)", 64, "uniform"),
            (65521, "GF(65521)", 64, "deficient"),
            (65521, "GF(65521)", 256, "uniform"),
            (65521, "GF(65521)", 256, "deficient"),
            (65521, "GF(65521)", 1024, "uniform"),
            (65521, "GF(65521)", 1024, "deficient"),
        ];
        eprintln!("--- panelized-ple-sweep BEGIN ---");
        eprintln!("op,field,n,regime,trial,wall_ns,wall_median_ns");
        for &(p, field, n, regime) in CELLS {
            let median_ns = match p {
                7 => measure_cell::<7>(n, regime, field),
                31 => measure_cell::<31>(n, regime, field),
                127 => measure_cell::<127>(n, regime, field),
                241 => measure_cell::<241>(n, regime, field),
                251 => measure_cell::<251>(n, regime, field),
                65521 => measure_cell::<65521>(n, regime, field),
                _ => unreachable!(),
            };
            eprintln!("pluq,{field},{n},{regime},median,,{median_ns}");
        }
        eprintln!("--- panelized-ple-sweep END ---");
    }

    /// Median wall time in ns of five `ple` calls after three warm-ups; emits
    /// one CSV row per trial to stderr.
    fn measure_cell<const P: u64>(n: usize, regime: &str, field: &str) -> u128 {
        let seed = P
            .wrapping_mul(0x9E37_79B9)
            .wrapping_add(n as u64)
            .wrapping_add(if regime == "deficient" { 0x1234 } else { 0 });
        let a = if regime == "deficient" {
            let rank = (n / 2).max(1);
            let f = random_fp::<P>(n, rank, seed);
            let g = random_fp::<P>(rank, n, seed.wrapping_add(0xCAFE));
            gemm(&f, &g)
        } else {
            random_fp::<P>(n, n, seed)
        };
        for _ in 0..3 {
            let _ = a.clone().ple();
        }
        let mut samples: Vec<u128> = Vec::new();
        for trial in 1..=5 {
            let work = a.clone();
            let start = std::time::Instant::now();
            let _ = work.ple();
            let elapsed_ns = start.elapsed().as_nanos();
            samples.push(elapsed_ns);
            eprintln!("pluq,{field},{n},{regime},{trial},{elapsed_ns},");
        }
        samples.sort();
        samples[samples.len() / 2]
    }

    /// Median wall time in ns of five `row_echelon` calls after three
    /// warm-ups; emits one CSV row per trial to stderr.
    fn measure_echelon_cell<const P: u64>(n: usize, regime: &str, field: &str) -> u128 {
        let seed = P
            .wrapping_mul(0x9E37_79B9)
            .wrapping_add(n as u64)
            .wrapping_add(if regime == "deficient" { 0x1234 } else { 0 });
        let a = if regime == "deficient" {
            let rank = (n / 2).max(1);
            let f = random_fp::<P>(n, rank, seed);
            let g = random_fp::<P>(rank, n, seed.wrapping_add(0xCAFE));
            gemm(&f, &g)
        } else {
            random_fp::<P>(n, n, seed)
        };
        for _ in 0..3 {
            let _ = a.row_echelon();
        }
        let mut samples: Vec<u128> = Vec::new();
        for trial in 1..=5 {
            let start = std::time::Instant::now();
            let _ = a.row_echelon();
            let elapsed_ns = start.elapsed().as_nanos();
            samples.push(elapsed_ns);
            eprintln!("echelon,{field},{n},{regime},{trial},{elapsed_ns},");
        }
        samples.sort();
        samples[samples.len() / 2]
    }

    #[test]
    #[ignore = "slow: echelon wall-time sweep for A8 rows 18-33 and 72-73"]
    fn test_echelon_wall_time_full_sweep() {
        const CELLS: &[(u64, &str, usize, &str)] = &[
            (7, "GF(7)", 64, "uniform"),
            (7, "GF(7)", 64, "deficient"),
            (7, "GF(7)", 256, "uniform"),
            (7, "GF(7)", 256, "deficient"),
            (7, "GF(7)", 1024, "uniform"),
            (7, "GF(7)", 1024, "deficient"),
            (31, "GF(31)", 64, "uniform"),
            (31, "GF(31)", 64, "deficient"),
            (31, "GF(31)", 256, "uniform"),
            (31, "GF(31)", 256, "deficient"),
            (31, "GF(31)", 1024, "uniform"),
            (31, "GF(31)", 1024, "deficient"),
            (251, "GF(251)", 64, "uniform"),
            (251, "GF(251)", 64, "deficient"),
            (251, "GF(251)", 256, "uniform"),
            (251, "GF(251)", 256, "deficient"),
            (251, "GF(251)", 1024, "uniform"),
            (251, "GF(251)", 1024, "deficient"),
            (65521, "GF(65521)", 64, "uniform"),
            (65521, "GF(65521)", 64, "deficient"),
            (65521, "GF(65521)", 256, "uniform"),
            (65521, "GF(65521)", 256, "deficient"),
            (65521, "GF(65521)", 1024, "uniform"),
            (65521, "GF(65521)", 1024, "deficient"),
            (2_147_483_647, "GF(M31)", 64, "uniform"),
            (2_147_483_647, "GF(M31)", 64, "deficient"),
            (2_147_483_647, "GF(M31)", 256, "uniform"),
            (2_147_483_647, "GF(M31)", 256, "deficient"),
            (2_147_483_647, "GF(M31)", 1024, "uniform"),
            (2_147_483_647, "GF(M31)", 1024, "deficient"),
        ];
        eprintln!("--- echelon-sweep BEGIN ---");
        eprintln!("op,field,n,regime,trial,wall_ns,wall_median_ns");
        for &(p, field, n, regime) in CELLS {
            let median_ns = match p {
                7 => measure_echelon_cell::<7>(n, regime, field),
                31 => measure_echelon_cell::<31>(n, regime, field),
                251 => measure_echelon_cell::<251>(n, regime, field),
                65521 => measure_echelon_cell::<65521>(n, regime, field),
                2_147_483_647 => measure_echelon_cell::<2_147_483_647>(n, regime, field),
                _ => unreachable!(),
            };
            eprintln!("echelon,{field},{n},{regime},median,,{median_ns}");
        }
        eprintln!("--- echelon-sweep END ---");
    }

    /// `rref_with_transform` with scalar back-substitution only: the reference the blocked
    /// path is timed against.
    fn rref_with_transform_scalar_state_a<const P: u64>(
        a: &FieldMatrix<Fp<P>>,
    ) -> (FieldMatrix<Fp<P>>, FieldMatrix<Fp<P>>) {
        let (m, n) = a.shape();
        if m == 0 || n == 0 {
            return a.row_echelon();
        }
        let (mut x, mut e) = a.row_echelon();
        let zero = a.get(0, 0).zero_like();
        let one = zero.one_like();

        let mut pivots: Vec<(usize, usize)> = Vec::new();
        let mut last: isize = -1;
        for i in 0..m {
            let start = (last + 1).max(0) as usize;
            let mut found: Option<usize> = None;
            for j in start..n {
                if e.get(i, j) != zero {
                    found = Some(j);
                    break;
                }
            }
            if let Some(p) = found {
                pivots.push((i, p));
                last = p as isize;
            } else {
                break;
            }
        }

        for &(pi, pc) in &pivots {
            let pivot_val = e.get(pi, pc);
            if pivot_val != one {
                let inv = pivot_val.inv().unwrap_or_else(|| {
                    panic!("rref_with_transform: pivot at ({pi}, {pc}) failed to invert")
                });
                for j in 0..n {
                    let v = e.get(pi, j) * inv;
                    e.set(pi, j, v);
                }
                for j in 0..m {
                    let v = x.get(pi, j) * inv;
                    x.set(pi, j, v);
                }
            }
            for k in 0..m {
                if k == pi {
                    continue;
                }
                let factor = e.get(k, pc);
                if factor == zero {
                    continue;
                }
                for j in 0..n {
                    let v = e.get(k, j) - factor * e.get(pi, j);
                    e.set(k, j, v);
                }
                for j in 0..m {
                    let v = x.get(k, j) - factor * x.get(pi, j);
                    x.set(k, j, v);
                }
            }
        }
        (x, e)
    }

    /// Times scalar (`rref_with_transform_A`) and blocked (`rref_with_transform_B`) back-substitution on
    /// one matrix; returns `(median_a_ns, median_b_ns)` and emits one CSV
    /// line per trial to stderr.
    fn measure_rref_paired_cell<const P: u64>(n: usize, regime: &str, field: &str) -> (u128, u128) {
        let seed = P
            .wrapping_mul(0x9E37_79B9)
            .wrapping_add(n as u64)
            .wrapping_add(if regime == "deficient" { 0x1234 } else { 0 });
        let a = if regime == "deficient" {
            let rank = (n / 2).max(1);
            let f = random_fp::<P>(n, rank, seed);
            let g = random_fp::<P>(rank, n, seed.wrapping_add(0xCAFE));
            gemm(&f, &g)
        } else {
            random_fp::<P>(n, n, seed)
        };
        for _ in 0..3 {
            let _ = rref_with_transform_scalar_state_a::<P>(&a);
            let _ = a.rref_with_transform();
        }
        let mut samples_a: Vec<u128> = Vec::new();
        let mut samples_b: Vec<u128> = Vec::new();
        // Interleave A/B trials to share the same thermal/frequency state.
        for trial in 1..=10 {
            let t0 = std::time::Instant::now();
            let _ = rref_with_transform_scalar_state_a::<P>(&a);
            let ns_a = t0.elapsed().as_nanos();
            samples_a.push(ns_a);
            eprintln!("rref_with_transform_A,{field},{n},{regime},{trial},{ns_a},");

            let t1 = std::time::Instant::now();
            let _ = a.rref_with_transform();
            let ns_b = t1.elapsed().as_nanos();
            samples_b.push(ns_b);
            eprintln!("rref_with_transform_B,{field},{n},{regime},{trial},{ns_b},");
        }
        samples_a.sort();
        samples_b.sort();
        (
            samples_a[samples_a.len() / 2],
            samples_b[samples_b.len() / 2],
        )
    }

    /// Paired `rref_with_transform` timing, scalar against blocked back-substitution, as CSV
    /// on stderr. Runs only under `GF2_BENCH=1`.
    #[test]
    #[ignore = "slow: paired scalar and blocked rref_with_transform wall-clock sweep; set GF2_BENCH=1 on a quiesced host"]
    fn test_rref_with_transform_non_regression_wall_time() {
        if !matches!(std::env::var("GF2_BENCH"), Ok(ref v) if v != "0") {
            eprintln!(
                "SKIP test_rref_with_transform_non_regression_wall_time: wall-clock sweep — \
                 set GF2_BENCH=1 on a quiesced host to run it"
            );
            return;
        }

        const CELLS: &[(u64, &str, usize, &str)] = &[
            (7, "GF(7)", 64, "uniform"),
            (7, "GF(7)", 64, "deficient"),
            (7, "GF(7)", 256, "uniform"),
            (7, "GF(7)", 256, "deficient"),
            (7, "GF(7)", 1024, "uniform"),
            (7, "GF(7)", 1024, "deficient"),
            (31, "GF(31)", 64, "uniform"),
            (31, "GF(31)", 64, "deficient"),
            (31, "GF(31)", 256, "uniform"),
            (65521, "GF(65521)", 64, "uniform"),
            (65521, "GF(65521)", 64, "deficient"),
            (65521, "GF(65521)", 256, "uniform"),
            (65521, "GF(65521)", 256, "deficient"),
            (65521, "GF(65521)", 1024, "uniform"),
            (65521, "GF(65521)", 1024, "deficient"),
            (2_147_483_647, "GF(M31)", 64, "uniform"),
            (2_147_483_647, "GF(M31)", 64, "deficient"),
            (2_147_483_647, "GF(M31)", 256, "uniform"),
            (2_147_483_647, "GF(M31)", 256, "deficient"),
            (2_147_483_647, "GF(M31)", 1024, "uniform"),
        ];
        eprintln!("--- rref-with-transform-nonreg BEGIN ---");
        eprintln!("op,field,n,regime,trial,wall_ns,wall_median_ns");
        for &(p, field, n, regime) in CELLS {
            let (med_a, med_b) = match p {
                7 => measure_rref_paired_cell::<7>(n, regime, field),
                31 => measure_rref_paired_cell::<31>(n, regime, field),
                65521 => measure_rref_paired_cell::<65521>(n, regime, field),
                2_147_483_647 => measure_rref_paired_cell::<2_147_483_647>(n, regime, field),
                _ => unreachable!(),
            };
            eprintln!("rref_with_transform_A,{field},{n},{regime},median,,{med_a}");
            eprintln!("rref_with_transform_B,{field},{n},{regime},median,,{med_b}");
            let delta_pct = (med_b as f64 - med_a as f64) / med_a as f64 * 100.0;
            eprintln!("rref_with_transform_delta,{field},{n},{regime},,{delta_pct:.2}%,");
        }
        eprintln!("--- rref-with-transform-nonreg END ---");
    }

    #[test]
    fn test_ple_panelized_dispatch_active_for_small_primes() {
        // This binary installs no profile, so the widths are the conservative
        // defaults; route observation goes through the reporter the dispatcher
        // itself calls.
        let active_tuning = tuning::active();
        let ple = active_tuning.ple();
        assert!(ple.panel_byte_lane_max_cols() >= ple.panel_base_max_cols());
        assert!(ple.panel_u16_lane_max_cols() >= ple.panel_base_max_cols());
        for (lane, lane_max_cols) in [
            (PlePanelLane::Byte, ple.panel_byte_lane_max_cols()),
            (PlePanelLane::U16, ple.panel_u16_lane_max_cols()),
        ] {
            assert_eq!(
                ple_panel_route(Some(lane), ple.panel_base_max_cols()),
                PlePanelRoute::PanelBase
            );
            let above_base = if ple.panel_base_max_cols() < lane_max_cols {
                PlePanelRoute::SubPanelRecursion
            } else {
                PlePanelRoute::RecursiveSplit
            };
            assert_eq!(
                ple_panel_route(Some(lane), ple.panel_base_max_cols() + 1),
                above_base
            );
            assert_eq!(
                ple_panel_route(Some(lane), lane_max_cols + 1),
                PlePanelRoute::RecursiveSplit
            );
        }
        for w in [
            1,
            ple.panel_base_max_cols(),
            ple.panel_base_max_cols() + 1,
            usize::MAX,
        ] {
            assert_eq!(ple_panel_route(None, w), PlePanelRoute::RecursiveSplit);
        }
        // Installed lane widths are covered by the installed-profile binaries
        // `tests/tuning_profile_ple_*_install*.rs`.

        // On an AVX2 host with the `simd` feature the lane is `Byte` for
        // P <= 251 and `U16` for 252 <= P < 65536.
        #[cfg(feature = "simd")]
        {
            if std::arch::is_x86_feature_detected!("avx2") {
                assert_eq!(
                    <Fp<7> as FiniteField>::simd_ple_panel_lane(None),
                    Some(PlePanelLane::Byte)
                );
                assert_eq!(
                    <Fp<31> as FiniteField>::simd_ple_panel_lane(None),
                    Some(PlePanelLane::Byte)
                );
                assert_eq!(
                    <Fp<127> as FiniteField>::simd_ple_panel_lane(None),
                    Some(PlePanelLane::Byte)
                );
                assert_eq!(
                    <Fp<241> as FiniteField>::simd_ple_panel_lane(None),
                    Some(PlePanelLane::Byte)
                );
                assert_eq!(
                    <Fp<251> as FiniteField>::simd_ple_panel_lane(None),
                    Some(PlePanelLane::Byte)
                );
                assert_eq!(
                    <Fp<65521> as FiniteField>::simd_ple_panel_lane(None),
                    Some(PlePanelLane::U16)
                );
            }
        }
        #[cfg(not(feature = "simd"))]
        {
            assert_eq!(<Fp<7> as FiniteField>::simd_ple_panel_lane(None), None);
            assert_eq!(<Fp<251> as FiniteField>::simd_ple_panel_lane(None), None);
            assert_eq!(<Fp<65521> as FiniteField>::simd_ple_panel_lane(None), None);
        }
        assert_eq!(
            <Fp<MERSENNE_31> as FiniteField>::simd_ple_panel_lane(None),
            None
        );
    }

    /// An `m × n` matrix of rank at most `rank`, the product `F · G`.
    fn random_fp_rank_deficient<const P: u64>(
        m: usize,
        n: usize,
        rank: usize,
        seed: u64,
    ) -> FieldMatrix<Fp<P>> {
        let f = random_fp::<P>(m, rank, seed);
        let g = random_fp::<P>(rank, n, seed.wrapping_add(0x1234_5678));
        gemm(&f, &g)
    }

    fn rank_deficient_sweep_fp<const P: u64>() {
        for &m in PANEL_BOUNDARY_LENS {
            for &n in PANEL_BOUNDARY_LENS {
                let min_dim = m.min(n);
                if min_dim < 2 {
                    continue;
                }
                let rank = min_dim / 2;
                if rank == 0 {
                    continue;
                }
                let seed = (P.wrapping_mul(0xC2B2_AE3D) ^ (m as u64).wrapping_mul(0x9E37))
                    .wrapping_add(n as u64);
                let a = random_fp_rank_deficient::<P>(m, n, rank, seed);
                let r = check_ple(&a);
                assert!(
                    r <= rank,
                    "rank-deficient construction violated: P={P} m={m} n={n} rank≤{rank} got {r}"
                );
            }
        }
    }

    #[test]
    fn test_ple_panelized_rank_deficient_fp7() {
        rank_deficient_sweep_fp::<7>();
    }

    #[test]
    fn test_ple_panelized_rank_deficient_fp31() {
        rank_deficient_sweep_fp::<31>();
    }

    #[test]
    fn test_ple_panelized_rank_deficient_fp127() {
        rank_deficient_sweep_fp::<127>();
    }

    #[test]
    fn test_ple_panelized_rank_deficient_fp241() {
        rank_deficient_sweep_fp::<241>();
    }

    #[test]
    fn test_ple_panelized_rank_deficient_fp251() {
        rank_deficient_sweep_fp::<251>();
    }

    #[test]
    fn test_ple_panelized_rank_deficient_fp65521() {
        rank_deficient_sweep_fp::<65521>();
    }

    /// Column-by-column PLE, independent of recursive solves and fused updates.
    pub(super) fn ple_scalar_oracle<F: FiniteField>(
        a: &FieldMatrix<F>,
    ) -> (Permutation, FieldMatrix<F>, FieldMatrix<F>, usize) {
        oracle_tuple(a.clone().ple_scalar_for_test())
    }

    proptest::proptest! {
        #![proptest_config(proptest::test_runner::Config { cases: 32, .. proptest::test_runner::Config::default() })]

        #[test]
        fn prop_ple_panelized_matches_contract_fp7(
            m in 1usize..96,
            n in 1usize..96,
            seed in 0u64..1_000_000,
        ) {
            let a = random_fp::<7>(m, n, seed);
            let (p_panel, l_panel, e_panel, r_panel) = oracle_tuple(a.clone().ple());
            let (p_scalar, l_scalar, e_scalar, r_scalar) = ple_scalar_oracle(&a);
            proptest::prop_assert_eq!(r_panel, r_scalar, "rank mismatch");
            proptest::prop_assert_eq!(&p_panel, &p_scalar, "P mismatch");
            proptest::prop_assert_eq!(&l_panel, &l_scalar, "L mismatch");
            proptest::prop_assert_eq!(&e_panel, &e_scalar, "E mismatch");
            let le = if r_panel == 0 {
                zero_matrix_like(a.rows(), a.cols(), &a)
            } else {
                gemm(&l_panel, &e_panel)
            };
            let rebuild = p_panel.apply(&le);
            proptest::prop_assert_eq!(rebuild, a);
        }

        #[test]
        fn prop_ple_panelized_matches_contract_fp31(
            m in 1usize..96,
            n in 1usize..96,
            seed in 0u64..1_000_000,
        ) {
            let a = random_fp::<31>(m, n, seed);
            let (p_panel, l_panel, e_panel, r_panel) = oracle_tuple(a.clone().ple());
            let (p_scalar, l_scalar, e_scalar, r_scalar) = ple_scalar_oracle(&a);
            proptest::prop_assert_eq!(r_panel, r_scalar, "rank mismatch");
            proptest::prop_assert_eq!(&p_panel, &p_scalar, "P mismatch");
            proptest::prop_assert_eq!(&l_panel, &l_scalar, "L mismatch");
            proptest::prop_assert_eq!(&e_panel, &e_scalar, "E mismatch");
            let le = if r_panel == 0 {
                zero_matrix_like(a.rows(), a.cols(), &a)
            } else {
                gemm(&l_panel, &e_panel)
            };
            let rebuild = p_panel.apply(&le);
            proptest::prop_assert_eq!(rebuild, a);
        }

        #[test]
        fn prop_ple_panelized_matches_contract_fp127(
            m in 1usize..96,
            n in 1usize..96,
            seed in 0u64..1_000_000,
        ) {
            let a = random_fp::<127>(m, n, seed);
            let (p_panel, l_panel, e_panel, r_panel) = oracle_tuple(a.clone().ple());
            let (p_scalar, l_scalar, e_scalar, r_scalar) = ple_scalar_oracle(&a);
            proptest::prop_assert_eq!(r_panel, r_scalar, "rank mismatch");
            proptest::prop_assert_eq!(&p_panel, &p_scalar, "P mismatch");
            proptest::prop_assert_eq!(&l_panel, &l_scalar, "L mismatch");
            proptest::prop_assert_eq!(&e_panel, &e_scalar, "E mismatch");
            let le = if r_panel == 0 {
                zero_matrix_like(a.rows(), a.cols(), &a)
            } else {
                gemm(&l_panel, &e_panel)
            };
            let rebuild = p_panel.apply(&le);
            proptest::prop_assert_eq!(rebuild, a);
        }

        #[test]
        fn prop_ple_panelized_matches_contract_fp241(
            m in 1usize..96,
            n in 1usize..96,
            seed in 0u64..1_000_000,
        ) {
            let a = random_fp::<241>(m, n, seed);
            let (p_panel, l_panel, e_panel, r_panel) = oracle_tuple(a.clone().ple());
            let (p_scalar, l_scalar, e_scalar, r_scalar) = ple_scalar_oracle(&a);
            proptest::prop_assert_eq!(r_panel, r_scalar, "rank mismatch");
            proptest::prop_assert_eq!(&p_panel, &p_scalar, "P mismatch");
            proptest::prop_assert_eq!(&l_panel, &l_scalar, "L mismatch");
            proptest::prop_assert_eq!(&e_panel, &e_scalar, "E mismatch");
            let le = if r_panel == 0 {
                zero_matrix_like(a.rows(), a.cols(), &a)
            } else {
                gemm(&l_panel, &e_panel)
            };
            let rebuild = p_panel.apply(&le);
            proptest::prop_assert_eq!(rebuild, a);
        }

        #[test]
        fn prop_ple_panelized_matches_contract_fp251(
            m in 1usize..96,
            n in 1usize..96,
            seed in 0u64..1_000_000,
        ) {
            let a = random_fp::<251>(m, n, seed);
            let (p_panel, l_panel, e_panel, r_panel) = oracle_tuple(a.clone().ple());
            let (p_scalar, l_scalar, e_scalar, r_scalar) = ple_scalar_oracle(&a);
            proptest::prop_assert_eq!(r_panel, r_scalar, "rank mismatch");
            proptest::prop_assert_eq!(&p_panel, &p_scalar, "P mismatch");
            proptest::prop_assert_eq!(&l_panel, &l_scalar, "L mismatch");
            proptest::prop_assert_eq!(&e_panel, &e_scalar, "E mismatch");
            let le = if r_panel == 0 {
                zero_matrix_like(a.rows(), a.cols(), &a)
            } else {
                gemm(&l_panel, &e_panel)
            };
            let rebuild = p_panel.apply(&le);
            proptest::prop_assert_eq!(rebuild, a);
        }

        #[test]
        fn prop_ple_panelized_matches_contract_fp65521(
            m in 1usize..96,
            n in 1usize..96,
            seed in 0u64..1_000_000,
        ) {
            let a = random_fp::<65521>(m, n, seed);
            let (p_panel, l_panel, e_panel, r_panel) = oracle_tuple(a.clone().ple());
            let (p_scalar, l_scalar, e_scalar, r_scalar) = ple_scalar_oracle(&a);
            proptest::prop_assert_eq!(r_panel, r_scalar, "rank mismatch");
            proptest::prop_assert_eq!(&p_panel, &p_scalar, "P mismatch");
            proptest::prop_assert_eq!(&l_panel, &l_scalar, "L mismatch");
            proptest::prop_assert_eq!(&e_panel, &e_scalar, "E mismatch");
            let le = if r_panel == 0 {
                zero_matrix_like(a.rows(), a.cols(), &a)
            } else {
                gemm(&l_panel, &e_panel)
            };
            let rebuild = p_panel.apply(&le);
            proptest::prop_assert_eq!(rebuild, a);
        }
    }

    proptest::proptest! {
        #![proptest_config(proptest::test_runner::Config { cases: 16, .. proptest::test_runner::Config::default() })]

        #[test]
        fn prop_ple_panelized_rank_deficient_fp7(
            m in 2usize..32,
            n in 2usize..32,
            seed in 0u64..1_000_000,
        ) {
            let rank = m.min(n) / 2;
            if rank == 0 { return Ok(()); }
            let a = random_fp_rank_deficient::<7>(m, n, rank, seed);
            let (p_panel, l_panel, e_panel, r_panel) = oracle_tuple(a.clone().ple());
            let (p_scalar, l_scalar, e_scalar, r_scalar) = ple_scalar_oracle(&a);
            proptest::prop_assert!(r_panel <= rank, "rank bound violated");
            proptest::prop_assert_eq!(r_panel, r_scalar, "rank mismatch");
            proptest::prop_assert_eq!(&p_panel, &p_scalar, "P mismatch");
            proptest::prop_assert_eq!(&l_panel, &l_scalar, "L mismatch");
            proptest::prop_assert_eq!(&e_panel, &e_scalar, "E mismatch");
            let le = if r_panel == 0 {
                zero_matrix_like(a.rows(), a.cols(), &a)
            } else {
                gemm(&l_panel, &e_panel)
            };
            let rebuild = p_panel.apply(&le);
            proptest::prop_assert_eq!(rebuild, a);
        }

        #[test]
        fn prop_ple_panelized_rank_deficient_fp31(
            m in 2usize..32,
            n in 2usize..32,
            seed in 0u64..1_000_000,
        ) {
            let rank = m.min(n) / 2;
            if rank == 0 { return Ok(()); }
            let a = random_fp_rank_deficient::<31>(m, n, rank, seed);
            let (p_panel, l_panel, e_panel, r_panel) = oracle_tuple(a.clone().ple());
            let (p_scalar, l_scalar, e_scalar, r_scalar) = ple_scalar_oracle(&a);
            proptest::prop_assert!(r_panel <= rank, "rank bound violated");
            proptest::prop_assert_eq!(r_panel, r_scalar, "rank mismatch");
            proptest::prop_assert_eq!(&p_panel, &p_scalar, "P mismatch");
            proptest::prop_assert_eq!(&l_panel, &l_scalar, "L mismatch");
            proptest::prop_assert_eq!(&e_panel, &e_scalar, "E mismatch");
            let le = if r_panel == 0 {
                zero_matrix_like(a.rows(), a.cols(), &a)
            } else {
                gemm(&l_panel, &e_panel)
            };
            let rebuild = p_panel.apply(&le);
            proptest::prop_assert_eq!(rebuild, a);
        }

        #[test]
        fn prop_ple_panelized_rank_deficient_fp127(
            m in 2usize..32,
            n in 2usize..32,
            seed in 0u64..1_000_000,
        ) {
            let rank = m.min(n) / 2;
            if rank == 0 { return Ok(()); }
            let a = random_fp_rank_deficient::<127>(m, n, rank, seed);
            let (p_panel, l_panel, e_panel, r_panel) = oracle_tuple(a.clone().ple());
            let (p_scalar, l_scalar, e_scalar, r_scalar) = ple_scalar_oracle(&a);
            proptest::prop_assert!(r_panel <= rank, "rank bound violated");
            proptest::prop_assert_eq!(r_panel, r_scalar, "rank mismatch");
            proptest::prop_assert_eq!(&p_panel, &p_scalar, "P mismatch");
            proptest::prop_assert_eq!(&l_panel, &l_scalar, "L mismatch");
            proptest::prop_assert_eq!(&e_panel, &e_scalar, "E mismatch");
            let le = if r_panel == 0 {
                zero_matrix_like(a.rows(), a.cols(), &a)
            } else {
                gemm(&l_panel, &e_panel)
            };
            let rebuild = p_panel.apply(&le);
            proptest::prop_assert_eq!(rebuild, a);
        }

        #[test]
        fn prop_ple_panelized_rank_deficient_fp241(
            m in 2usize..32,
            n in 2usize..32,
            seed in 0u64..1_000_000,
        ) {
            let rank = m.min(n) / 2;
            if rank == 0 { return Ok(()); }
            let a = random_fp_rank_deficient::<241>(m, n, rank, seed);
            let (p_panel, l_panel, e_panel, r_panel) = oracle_tuple(a.clone().ple());
            let (p_scalar, l_scalar, e_scalar, r_scalar) = ple_scalar_oracle(&a);
            proptest::prop_assert!(r_panel <= rank, "rank bound violated");
            proptest::prop_assert_eq!(r_panel, r_scalar, "rank mismatch");
            proptest::prop_assert_eq!(&p_panel, &p_scalar, "P mismatch");
            proptest::prop_assert_eq!(&l_panel, &l_scalar, "L mismatch");
            proptest::prop_assert_eq!(&e_panel, &e_scalar, "E mismatch");
            let le = if r_panel == 0 {
                zero_matrix_like(a.rows(), a.cols(), &a)
            } else {
                gemm(&l_panel, &e_panel)
            };
            let rebuild = p_panel.apply(&le);
            proptest::prop_assert_eq!(rebuild, a);
        }

        #[test]
        fn prop_ple_panelized_rank_deficient_fp251(
            m in 2usize..32,
            n in 2usize..32,
            seed in 0u64..1_000_000,
        ) {
            let rank = m.min(n) / 2;
            if rank == 0 { return Ok(()); }
            let a = random_fp_rank_deficient::<251>(m, n, rank, seed);
            let (p_panel, l_panel, e_panel, r_panel) = oracle_tuple(a.clone().ple());
            let (p_scalar, l_scalar, e_scalar, r_scalar) = ple_scalar_oracle(&a);
            proptest::prop_assert!(r_panel <= rank, "rank bound violated");
            proptest::prop_assert_eq!(r_panel, r_scalar, "rank mismatch");
            proptest::prop_assert_eq!(&p_panel, &p_scalar, "P mismatch");
            proptest::prop_assert_eq!(&l_panel, &l_scalar, "L mismatch");
            proptest::prop_assert_eq!(&e_panel, &e_scalar, "E mismatch");
            let le = if r_panel == 0 {
                zero_matrix_like(a.rows(), a.cols(), &a)
            } else {
                gemm(&l_panel, &e_panel)
            };
            let rebuild = p_panel.apply(&le);
            proptest::prop_assert_eq!(rebuild, a);
        }

        #[test]
        fn prop_ple_panelized_rank_deficient_fp65521(
            m in 2usize..32,
            n in 2usize..32,
            seed in 0u64..1_000_000,
        ) {
            let rank = m.min(n) / 2;
            if rank == 0 { return Ok(()); }
            let a = random_fp_rank_deficient::<65521>(m, n, rank, seed);
            let (p_panel, l_panel, e_panel, r_panel) = oracle_tuple(a.clone().ple());
            let (p_scalar, l_scalar, e_scalar, r_scalar) = ple_scalar_oracle(&a);
            proptest::prop_assert!(r_panel <= rank, "rank bound violated");
            proptest::prop_assert_eq!(r_panel, r_scalar, "rank mismatch");
            proptest::prop_assert_eq!(&p_panel, &p_scalar, "P mismatch");
            proptest::prop_assert_eq!(&l_panel, &l_scalar, "L mismatch");
            proptest::prop_assert_eq!(&e_panel, &e_scalar, "E mismatch");
            let le = if r_panel == 0 {
                zero_matrix_like(a.rows(), a.cols(), &a)
            } else {
                gemm(&l_panel, &e_panel)
            };
            let rebuild = p_panel.apply(&le);
            proptest::prop_assert_eq!(rebuild, a);
        }
    }

    proptest::proptest! {
        #![proptest_config(proptest::test_runner::Config { cases: 8, .. proptest::test_runner::Config::default() })]

        #[test]
        fn prop_ple_panelized_boundary_sweep_fp7(seed in 0u64..1_000_000) {
            for &m in PANEL_BOUNDARY_LENS {
                for &n in PANEL_BOUNDARY_LENS {
                    if m == 0 && n == 0 { continue; }
                    let mseed = seed
                        .wrapping_add((m as u64).wrapping_mul(0x9E37_79B9))
                        .wrapping_add((n as u64).wrapping_mul(0x517C_C1B7));
                    let a = random_fp::<7>(m, n, mseed);
                    let (p_panel, l_panel, e_panel, r_panel) = oracle_tuple(a.clone().ple());
                    let (p_scalar, l_scalar, e_scalar, r_scalar) = ple_scalar_oracle(&a);
                    proptest::prop_assert_eq!(r_panel, r_scalar, "rank mismatch m={} n={}", m, n);
                    proptest::prop_assert_eq!(&p_panel, &p_scalar, "P mismatch m={} n={}", m, n);
                    proptest::prop_assert_eq!(&l_panel, &l_scalar, "L mismatch m={} n={}", m, n);
                    proptest::prop_assert_eq!(&e_panel, &e_scalar, "E mismatch m={} n={}", m, n);
                }
            }
        }

        #[test]
        fn prop_ple_panelized_boundary_sweep_fp31(seed in 0u64..1_000_000) {
            for &m in PANEL_BOUNDARY_LENS {
                for &n in PANEL_BOUNDARY_LENS {
                    if m == 0 && n == 0 { continue; }
                    let mseed = seed
                        .wrapping_add((m as u64).wrapping_mul(0x9E37_79B9))
                        .wrapping_add((n as u64).wrapping_mul(0x517C_C1B7));
                    let a = random_fp::<31>(m, n, mseed);
                    let (p_panel, l_panel, e_panel, r_panel) = oracle_tuple(a.clone().ple());
                    let (p_scalar, l_scalar, e_scalar, r_scalar) = ple_scalar_oracle(&a);
                    proptest::prop_assert_eq!(r_panel, r_scalar, "rank mismatch m={} n={}", m, n);
                    proptest::prop_assert_eq!(&p_panel, &p_scalar, "P mismatch m={} n={}", m, n);
                    proptest::prop_assert_eq!(&l_panel, &l_scalar, "L mismatch m={} n={}", m, n);
                    proptest::prop_assert_eq!(&e_panel, &e_scalar, "E mismatch m={} n={}", m, n);
                }
            }
        }

        #[test]
        fn prop_ple_panelized_boundary_sweep_fp127(seed in 0u64..1_000_000) {
            for &m in PANEL_BOUNDARY_LENS {
                for &n in PANEL_BOUNDARY_LENS {
                    if m == 0 && n == 0 { continue; }
                    let mseed = seed
                        .wrapping_add((m as u64).wrapping_mul(0x9E37_79B9))
                        .wrapping_add((n as u64).wrapping_mul(0x517C_C1B7));
                    let a = random_fp::<127>(m, n, mseed);
                    let (p_panel, l_panel, e_panel, r_panel) = oracle_tuple(a.clone().ple());
                    let (p_scalar, l_scalar, e_scalar, r_scalar) = ple_scalar_oracle(&a);
                    proptest::prop_assert_eq!(r_panel, r_scalar, "rank mismatch m={} n={}", m, n);
                    proptest::prop_assert_eq!(&p_panel, &p_scalar, "P mismatch m={} n={}", m, n);
                    proptest::prop_assert_eq!(&l_panel, &l_scalar, "L mismatch m={} n={}", m, n);
                    proptest::prop_assert_eq!(&e_panel, &e_scalar, "E mismatch m={} n={}", m, n);
                }
            }
        }

        #[test]
        fn prop_ple_panelized_boundary_sweep_fp241(seed in 0u64..1_000_000) {
            for &m in PANEL_BOUNDARY_LENS {
                for &n in PANEL_BOUNDARY_LENS {
                    if m == 0 && n == 0 { continue; }
                    let mseed = seed
                        .wrapping_add((m as u64).wrapping_mul(0x9E37_79B9))
                        .wrapping_add((n as u64).wrapping_mul(0x517C_C1B7));
                    let a = random_fp::<241>(m, n, mseed);
                    let (p_panel, l_panel, e_panel, r_panel) = oracle_tuple(a.clone().ple());
                    let (p_scalar, l_scalar, e_scalar, r_scalar) = ple_scalar_oracle(&a);
                    proptest::prop_assert_eq!(r_panel, r_scalar, "rank mismatch m={} n={}", m, n);
                    proptest::prop_assert_eq!(&p_panel, &p_scalar, "P mismatch m={} n={}", m, n);
                    proptest::prop_assert_eq!(&l_panel, &l_scalar, "L mismatch m={} n={}", m, n);
                    proptest::prop_assert_eq!(&e_panel, &e_scalar, "E mismatch m={} n={}", m, n);
                }
            }
        }

        #[test]
        fn prop_ple_panelized_boundary_sweep_fp251(seed in 0u64..1_000_000) {
            for &m in PANEL_BOUNDARY_LENS {
                for &n in PANEL_BOUNDARY_LENS {
                    if m == 0 && n == 0 { continue; }
                    let mseed = seed
                        .wrapping_add((m as u64).wrapping_mul(0x9E37_79B9))
                        .wrapping_add((n as u64).wrapping_mul(0x517C_C1B7));
                    let a = random_fp::<251>(m, n, mseed);
                    let (p_panel, l_panel, e_panel, r_panel) = oracle_tuple(a.clone().ple());
                    let (p_scalar, l_scalar, e_scalar, r_scalar) = ple_scalar_oracle(&a);
                    proptest::prop_assert_eq!(r_panel, r_scalar, "rank mismatch m={} n={}", m, n);
                    proptest::prop_assert_eq!(&p_panel, &p_scalar, "P mismatch m={} n={}", m, n);
                    proptest::prop_assert_eq!(&l_panel, &l_scalar, "L mismatch m={} n={}", m, n);
                    proptest::prop_assert_eq!(&e_panel, &e_scalar, "E mismatch m={} n={}", m, n);
                }
            }
        }

        #[test]
        fn prop_ple_panelized_boundary_sweep_fp65521(seed in 0u64..1_000_000) {
            for &m in PANEL_BOUNDARY_LENS {
                for &n in PANEL_BOUNDARY_LENS {
                    if m == 0 && n == 0 { continue; }
                    let mseed = seed
                        .wrapping_add((m as u64).wrapping_mul(0x9E37_79B9))
                        .wrapping_add((n as u64).wrapping_mul(0x517C_C1B7));
                    let a = random_fp::<65521>(m, n, mseed);
                    let (p_panel, l_panel, e_panel, r_panel) = oracle_tuple(a.clone().ple());
                    let (p_scalar, l_scalar, e_scalar, r_scalar) = ple_scalar_oracle(&a);
                    proptest::prop_assert_eq!(r_panel, r_scalar, "rank mismatch m={} n={}", m, n);
                    proptest::prop_assert_eq!(&p_panel, &p_scalar, "P mismatch m={} n={}", m, n);
                    proptest::prop_assert_eq!(&l_panel, &l_scalar, "L mismatch m={} n={}", m, n);
                    proptest::prop_assert_eq!(&e_panel, &e_scalar, "E mismatch m={} n={}", m, n);
                }
            }
        }
    }

    /// Pads an `m × r` lower-trapezoidal `L` to a full `m × m` unit lower-
    /// triangular matrix by appending the `(m − r) × (m − r)` identity block
    /// at the bottom-right.
    fn pad_l_to_full<F: FiniteField>(
        l: &FieldMatrix<F>,
        m: usize,
        template: &FieldMatrix<F>,
    ) -> FieldMatrix<F> {
        let r = l.cols();
        debug_assert_eq!(l.rows(), m, "pad_l_to_full: row mismatch");
        if r == m {
            return l.clone();
        }
        let zero = template.get(0, 0).zero_like();
        let one = zero.one_like();
        let mut full = FieldMatrix::new(m, m, zero);
        for i in 0..m {
            for j in 0..r {
                full.set(i, j, l.get(i, j));
            }
        }
        for i in r..m {
            full.set(i, i, one.clone());
        }
        full
    }

    // Preserve the padded transform solve independently of the production path.
    fn row_echelon_oracle<F: FiniteField>(
        a: &FieldMatrix<F>,
        (p, l, e, r): (Permutation, FieldMatrix<F>, FieldMatrix<F>, usize),
    ) -> (FieldMatrix<F>, FieldMatrix<F>) {
        let (m, n) = a.shape();
        if m == 0 {
            return (zero_matrix_like(0, 0, a), zero_matrix_like(0, n, a));
        }
        let zero = if n == 0 {
            F::zero_hint().expect("row_echelon oracle requires a field witness")
        } else {
            a.get(0, 0).zero_like()
        };
        let one = zero.one_like();
        let mut x = FieldMatrix::new(m, m, zero.clone());
        for (i, &src) in p.indices().iter().enumerate() {
            x.set(src, i, one.clone());
        }
        if n > 0 {
            let l_full = pad_l_to_full(&l, m, a);
            crate::field::triangular::trsm_lower_base(
                &l_full.submat(.., ..),
                &mut x.submat_mut(.., ..),
                None,
                crate::field::matrix::UnitDiag::Stored,
            );
        }
        let mut e_full = FieldMatrix::new(m, n, zero);
        for i in 0..r {
            for j in 0..n {
                e_full.set(i, j, e.get(i, j));
            }
        }
        (x, e_full)
    }

    mod rref_rank_transform_equivalence {
        use super::*;
        use crate::bench_seed::field_matrix_with_rank_from_seed;
        use crate::field::matrix::{last_gemm_axpy_dispatch_route, GemmAxpyRoute};
        use crate::field::panel_gemm::{
            fused_panel_route, PanelCarrier, PanelRoute, PanelThreshold,
        };
        use crate::field::{ConstField, FieldIdentity, FieldPoly};
        use crate::gfpn::{
            ConstQuotient, ConstQuotientConfig, CubicExt, ExtConfig, QuadraticExt, QuotientField,
        };
        use crate::reference::{EliminationUpdate, TriangularLeaf, TriangularPanel};

        const BOUNDARIES: &[usize] = &[0, 1, 63, 64, 65];

        struct Beta3;
        impl ExtConfig for Beta3 {
            type BaseField = Fp<7>;
            const NON_RESIDUE: Fp<7> = Fp::new(3);
        }

        struct Modulus;
        impl ConstQuotientConfig<2> for Modulus {
            type BaseField = Fp<7>;
            const MODULUS: [Fp<7>; 2] = [Fp::new(3), Fp::new(6)];
        }

        fn nullspace_oracle<F: FiniteField>(r: &FieldMatrix<F>, zero: &F) -> Vec<FieldVec<F>> {
            let pivots: Vec<_> = (0..r.rows())
                .filter_map(|i| (0..r.cols()).find(|&j| r.get(i, j) != *zero))
                .collect();
            (0..r.cols())
                .filter(|j| !pivots.contains(j))
                .map(|free| {
                    let mut v = FieldVec::zeros_from(r.cols(), zero);
                    v.set(free, zero.one_like());
                    for (i, &pivot) in pivots.iter().enumerate() {
                        v.set(pivot, -r.get(i, free));
                    }
                    v
                })
                .collect()
        }

        fn conformance<F: FieldIdentity>(zero: F, m: usize, sizes: &[usize]) {
            conformance_with(Routes::AUTOMATIC, zero, m, sizes);
        }

        fn conformance_with<F: FieldIdentity>(choice: Routes, zero: F, m: usize, sizes: &[usize]) {
            crate::field::matrix::each_gemm_loan(|| check_factorizations(choice, &zero, m, sizes));
        }

        fn check_factorizations<F: FieldIdentity>(
            choice: Routes,
            zero: &F,
            m: usize,
            sizes: &[usize],
        ) {
            for &n in sizes {
                for (rank, leading) in [
                    (0, 0),
                    (m.min(n) / 2, 0),
                    (m.min(n), 0),
                    (m.min(n / 2), n - n / 2),
                ] {
                    let seed = 0xCB2F_9C0E ^ ((m as u64) << 16) ^ n as u64;
                    let core = field_matrix_with_rank_from_seed(zero, m, n - leading, rank, seed);
                    let mut a = FieldMatrix::new(m, n, zero.clone());
                    for i in 0..m {
                        for j in leading..n {
                            // A cyclic row permutation exercises non-involutive P.
                            a.set(i, j, core.get((i + 1) % m, j - leading));
                        }
                    }
                    let context = format!("m={m} n={n} rank={rank} leading={leading}");
                    let factors = ple_scalar_oracle(&a);
                    let on = choice.on(&a);
                    assert_eq!(oracle_tuple(on.ple()), factors, "PLE: {context}");
                    assert_eq!(on.rank(), rank, "rank: {context}");
                    if m == n {
                        let mut identity = FieldMatrix::new(m, m, zero.clone());
                        for i in 0..m {
                            identity.set(i, i, zero.one_like());
                        }
                        let inverse = on.inv();
                        assert_eq!(inverse.is_some(), rank == m, "inverse: {context}");
                        if choice != Routes::AUTOMATIC {
                            check_forced_solves(choice, &a, &identity, &inverse);
                        }
                        if let Some(inverse) = inverse {
                            assert_eq!(gemm(&a, &inverse), identity, "inverse product: {context}");
                        }
                    }

                    // Empty runtime-context matrices carry no witness; preserve
                    // the documented panics as well as the successful results.
                    if m > 0 && n == 0 && F::zero_hint().is_none() {
                        assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                            || on.row_echelon()
                        ))
                        .is_err());
                        assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                            || on.rref_with_transform()
                        ))
                        .is_err());
                        let unreduced = Rref {
                            matrix: a.clone(),
                            rank: 0,
                            pivot_cols: Vec::new(),
                            row_perm: Permutation::identity(m),
                        };
                        assert_eq!(on.rref_with_metadata(), unreduced, "empty RREF: {context}");
                        assert_eq!(on.echelon_form(), (a.clone(), 0), "empty REF: {context}");
                        assert!(on.nullspace().is_empty());
                        continue;
                    }
                    let echelon = row_echelon_oracle(&a, factors);
                    assert_eq!(on.row_echelon(), echelon, "echelon: {context}");
                    assert_eq!(
                        on.echelon_form(),
                        (echelon.1.clone(), rank),
                        "transform-free echelon: {context}"
                    );
                    let transform = on.rref_with_transform();
                    assert_eq!(
                        transform,
                        scalar_back_sub_oracle(echelon),
                        "transform: {context}"
                    );
                    let (r, actual_rank) = on.rref();
                    assert_eq!(r, transform.1, "RREF: {context}");
                    assert_eq!(actual_rank, rank, "RREF rank: {context}");
                    if m == 0 && n > 0 && F::zero_hint().is_none() {
                        assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                            || on.nullspace()
                        ))
                        .is_err());
                    } else {
                        assert_eq!(
                            on.nullspace(),
                            nullspace_oracle(&transform.1, zero),
                            "nullspace: {context}"
                        );
                    }
                }
            }
        }

        /// Solves of `a` and of its held factors reproduce `inverse`, or fail
        /// with it.
        fn check_forced_solves<F: FieldIdentity>(
            choice: Routes,
            a: &FieldMatrix<F>,
            identity: &FieldMatrix<F>,
            inverse: &Option<FieldMatrix<F>>,
        ) {
            let on = choice.on(a);
            let held = on.ple();
            assert_eq!(held, on.ple_quiet_for_test());
            let held = choice.on(&held);
            assert_eq!(&held.inv(), inverse);
            assert_eq!(&on.solve_batch(identity), inverse);
            assert_eq!(&on.solve_batch_quiet_for_test(identity), inverse);
            assert_eq!(&held.solve_batch(identity), inverse);
            if a.rows() > 0 {
                let column = |m: &FieldMatrix<F>| -> FieldVec<F> {
                    (0..m.rows()).map(|i| m.get(i, 0)).collect()
                };
                let (rhs, first) = (column(identity), inverse.as_ref().map(column));
                assert_eq!(on.solve(&rhs), first);
                assert_eq!(held.solve(&rhs), first);
                assert_eq!(on.det(), a.det());
            }
            let reduced = on.rref_with_metadata();
            assert_eq!((reduced.matrix, reduced.rank), a.rref());
        }

        fn conforms_when_forced(choice: Routes) {
            for m in [0, 2, 3, 16, 17, 64, 65] {
                let sizes = [m, 2 * m + 1];
                conformance_with(choice, Fp::<7>::zero(), m, &sizes);
                conformance_with(choice, Fp::<251>::zero(), m, &sizes);
                conformance_with(choice, Fp::<65521>::zero(), m, &sizes);
                conformance_with(choice, Fp::<MERSENNE_31>::zero(), m, &sizes);
                conformance_with(choice, Gf2m8::zero(), m, &sizes);
                conformance_with(choice, QuadraticExt::<Beta3>::zero(), m, &sizes);
                conformance_with(choice, runtime_zero(), m, &sizes);
            }
        }

        /// One test per route, which keeps each within the time budget.
        macro_rules! forced_routes_match_the_oracles {
            ($($name:ident: $choice:expr;)+) => {$(
                #[test]
                fn $name() {
                    conforms_when_forced($choice);
                }
            )+};
        }

        const fn leaf(dim: usize) -> Routes {
            let dim = std::num::NonZeroUsize::new(dim).unwrap();
            Routes::AUTOMATIC.with_triangular_leaf(TriangularLeaf::MaxDim(dim))
        }

        const fn panel(rows: usize) -> Routes {
            let rows = std::num::NonZeroUsize::new(rows).unwrap();
            Routes::AUTOMATIC.with_triangular_panel(TriangularPanel::Rows(rows))
        }

        forced_routes_match_the_oracles! {
            forced_leaf_of_2_matches_the_oracles: leaf(2);
            forced_leaf_of_16_matches_the_oracles: leaf(16);
            forced_panel_of_3_matches_the_oracles: panel(3);
            forced_panel_of_16_matches_the_oracles: panel(16);
            forced_unbounded_panel_matches_the_oracles: panel(usize::MAX);
            forced_scalar_back_substitution_matches_the_oracles:
                Routes::AUTOMATIC.with_back_substitution(BackSubstitution::Scalar);
            forced_blocked_back_substitution_matches_the_oracles:
                Routes::AUTOMATIC.with_back_substitution(BackSubstitution::Blocked);
        }

        #[test]
        fn wide_word_fields_with_each_gemm_loan() {
            mod words {
                use crate::gf2m::{Gf2mWide, Gf2mWideConfig};
                include!("../../tests/support/gf2m_word_configs.rs");
            }

            for &order in BOUNDARIES {
                conformance(words::Gf2m16::zero(), order, &[order]);
                conformance(words::Gf2m32::zero(), order, &[order]);
            }
        }

        fn blocked_cycle<F: FieldIdentity>(zero: F) {
            // Pivot rows 1, 2, 3 move ahead of a zero row. The last two
            // rows are dependent, so the bottom product is also nonzero.
            let n = BLOCKED_BACK_SUB_MIN_DIM;
            let mut a = FieldMatrix::new(6, n, zero.clone());
            let one = zero.one_like();
            for (row, col) in [
                (1, 1),
                (1, 2),
                (1, 3),
                (2, 3),
                (2, 4),
                (2, 5),
                (3, 5),
                (4, 1),
                (4, 2),
                (5, 3),
                (5, 4),
            ] {
                a.set(row, col, one.clone());
            }
            a.set(4, 4, -one.clone());
            a.set(2, n - 1, -one);
            // Keep the trailing entries of the dependent rows consistent
            // with their linear combinations of pivot rows.
            a.set(4, n - 1, zero.one_like());
            a.set(5, n - 1, -zero.one_like());
            let expected = ple_scalar_oracle(&a);
            assert_eq!(expected.0.indices(), &[3, 0, 1, 2, 4, 5]);
            assert_eq!(expected.3, 3);
            assert_eq!(oracle_tuple(a.clone().ple()), expected);
            let echelon = row_echelon_oracle(&a, expected);
            assert_eq!(a.row_echelon(), echelon);
            assert_eq!(a.echelon_form(), (echelon.1.clone(), 3));
            let reduced = scalar_back_sub_oracle(echelon);
            assert_eq!(a.rref_with_transform(), reduced);
            let rref = a.rref_with_metadata();
            assert_eq!((&rref.matrix, rref.rank), (&reduced.1, 3));
            assert_eq!(rref.row_perm, a.clone().ple().into_factors().0.inverse());
            assert_eq!(a.rank(), 3);
            assert_eq!(a.nullspace(), nullspace_oracle(&reduced.1, &zero));
        }

        mod support {
            use crate as gf2_core;
            include!("../../tests/support/core_tuning.rs");
        }

        fn install_log_table_bytes(budget: usize) {
            use crate::tuning::{self, CoreSelectors, CoreTuning};
            let mut selectors = CoreSelectors::CONSERVATIVE;
            selectors.extension_field = selectors.extension_field.with_log_table_bytes(budget);
            tuning::install(support::prepared_core(CoreTuning::from_selectors(
                selectors,
            )))
            .unwrap();
        }

        fn admits_cube<F: PanelCarrier>(sample: &F, side: usize) -> bool {
            matches!(
                fused_panel_route(sample, side, side, side, PanelThreshold::Structural),
                PanelRoute::Panels { .. }
            )
        }

        fn admitted_side(admits: impl Fn(usize) -> bool) -> usize {
            (0..usize::BITS)
                .map(|bit| 1 << bit)
                .find(|&s| admits(s))
                .expect("the immediate base has a whole-product kernel")
        }

        fn check_update<F: FiniteField>(
            choice: Routes,
            zero: &F,
            side: usize,
            expected: GemmAxpyRoute,
        ) {
            let operand = FieldMatrix::new(side, side, zero.one_like());
            let mut out = FieldMatrix::new(side, side, zero.clone());
            use crate::field::resources::take_table_observations;
            take_table_observations();
            gemm_sub_into_view::<_, RecordObservations>(
                choice,
                &operand.submat(.., ..),
                &operand.submat(.., ..),
                out.submat_mut(.., ..),
            );
            assert!(take_table_observations()[TableKind::PackedPowers] != Default::default());
            assert_eq!(last_gemm_axpy_dispatch_route(), Some(expected));
        }

        fn check_forced<F: FieldIdentity + PanelCarrier>(
            zero: impl FnOnce() -> F,
            update: EliminationUpdate,
            expected: GemmAxpyRoute,
        ) {
            install_log_table_bytes(usize::MAX);
            let zero = zero();
            let choice = Routes::AUTOMATIC.with_elimination_update(update);
            let side = admitted_side(|s| admits_cube(&zero, s));
            check_update(choice, &zero, side, expected);
            for &m in BOUNDARIES {
                conformance_with(choice, zero.clone(), m, BOUNDARIES);
            }
        }

        support::fresh_tuning_test!(
            quadratic_table_updates_when_forced,
            {
                check_forced(
                    QuadraticExt::<Beta3>::zero,
                    EliminationUpdate::MaxBaseProducts(0),
                    GemmAxpyRoute::PerCell,
                );
            },
            cubic_table_updates_when_forced,
            {
                check_forced(
                    CubicExt::<Beta3>::zero,
                    EliminationUpdate::MaxBaseProducts(0),
                    GemmAxpyRoute::PerCell,
                );
            },
            const_quotient_table_updates_when_forced,
            {
                check_forced(
                    ConstQuotient::<2, Modulus>::zero,
                    EliminationUpdate::MaxBaseProducts(0),
                    GemmAxpyRoute::PerCell,
                );
            },
            runtime_table_updates_when_forced,
            {
                check_forced(
                    runtime_zero,
                    EliminationUpdate::MaxBaseProducts(0),
                    GemmAxpyRoute::PerCell,
                );
            },
            quadratic_panel_updates_when_forced,
            {
                check_forced(
                    QuadraticExt::<Beta3>::zero,
                    EliminationUpdate::MaxBaseProducts(usize::MAX),
                    GemmAxpyRoute::WholeGemm,
                );
            },
            cubic_panel_updates_when_forced,
            {
                check_forced(
                    CubicExt::<Beta3>::zero,
                    EliminationUpdate::MaxBaseProducts(usize::MAX),
                    GemmAxpyRoute::WholeGemm,
                );
            },
            const_quotient_panel_updates_when_forced,
            {
                check_forced(
                    ConstQuotient::<2, Modulus>::zero,
                    EliminationUpdate::MaxBaseProducts(usize::MAX),
                    GemmAxpyRoute::WholeGemm,
                );
            },
            runtime_panel_updates_when_forced,
            {
                check_forced(
                    runtime_zero,
                    EliminationUpdate::MaxBaseProducts(usize::MAX),
                    GemmAxpyRoute::WholeGemm,
                );
            },
            default_panel_limit_separates_quadratic_and_cubic_updates,
            {
                let quadratic = QuadraticExt::<Beta3>::zero();
                let cubic = CubicExt::<Beta3>::zero();
                let side = admitted_side(|s| admits_cube(&quadratic, s) && admits_cube(&cubic, s));
                check_update(
                    Routes::AUTOMATIC,
                    &quadratic,
                    side,
                    GemmAxpyRoute::WholeGemm,
                );
                check_update(Routes::AUTOMATIC, &cubic, side, GemmAxpyRoute::PerCell);
            },
            panel_limit_mixes_updates_within_one_elimination,
            {
                use crate::field::resources::take_table_observations;
                use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

                static PANELS: AtomicUsize = AtomicUsize::new(0);
                struct CountPanels;
                impl ObservationPolicy for CountPanels {
                    fn gemm_axpy_route(route: GemmAxpyRoute) {
                        PANELS.fetch_add(usize::from(route == GemmAxpyRoute::WholeGemm), Relaxed);
                    }
                }

                install_log_table_bytes(usize::MAX);
                let zero = CubicExt::<Beta3>::zero();
                // Evaluation spends five base products, Karatsuba six.
                let side = |products| {
                    (0..10).map(|bit| 1 << bit).find(|&s| {
                        matches!(
                            fused_panel_route(&zero, s, s, s, PanelThreshold::Structural),
                            PanelRoute::Panels { base_products, .. } if base_products == products
                        )
                    })
                };
                // A base kernel of up to four lanes evaluates at every shape. A
                // wider one evaluates byte residues where that saves work over
                // Karatsuba. So the algorithm depends on the shape, and a limit
                // can mix updates, only with a wide kernel for byte residues.
                let (evaluated, karatsuba) = (side(5), side(6));
                let narrow =
                    Fp::<7>::gemm_capability(Routes::AUTOMATIC, 256, 256, 256).lane_width <= 4;
                let residues = Fp::<7>::compact_residues(Routes::AUTOMATIC, 256, 256, 256);
                assert_eq!(evaluated.is_some(), narrow || residues.is_some());
                assert_eq!(karatsuba.is_some(), !narrow);
                let n = 2 * evaluated.max(karatsuba).unwrap().max(32);
                let a = field_matrix_with_rank_from_seed(&zero, n, n, n, 0x744);
                let automatic = a.clone().ple();
                // Updates by panels and by the table dot under a limit.
                let run = |limit| {
                    let choice = Routes::AUTOMATIC
                        .with_elimination_update(EliminationUpdate::MaxBaseProducts(limit));
                    PANELS.store(0, Relaxed);
                    take_table_observations();
                    let ple = a
                        .clone()
                        .ple_with_policy::<CountPanels>(choice, SchurProduct::Fused);
                    assert_eq!(ple, automatic, "limit {limit}");
                    let logs = take_table_observations()[TableKind::UpdateLogs];
                    (PANELS.load(Relaxed), logs.local + logs.build)
                };
                let [table, limited, panels] = [0, 5, usize::MAX].map(run);
                println!("order {n}, panel and table updates: {table:?} {limited:?} {panels:?}");
                assert_eq!(table.0, 0);
                assert!(panels.0 > 0);
                for (count, logs) in [limited, panels] {
                    assert_eq!(table.1 - logs, count);
                }
                match (evaluated, karatsuba) {
                    (Some(_), Some(_)) => {
                        assert!(0 < limited.0 && limited.0 < panels.0 && limited.1 > 0)
                    }
                    (Some(_), None) => assert_eq!(limited, panels),
                    (None, _) => assert_eq!(limited, table),
                }
            },
            table_exceeds_private_cache,
            {
                install_log_table_bytes(1);
                let table = Routes::AUTOMATIC
                    .with_elimination_update(EliminationUpdate::MaxBaseProducts(0));
                fn check<F: FieldIdentity>(choice: Routes, zero: F) {
                    use crate::field::resources::take_table_observations;
                    take_table_observations();
                    conformance_with(choice, zero, 12, BOUNDARIES);
                    let counts = take_table_observations();
                    for kind in [TableKind::PackedPowers, TableKind::UpdateLogs] {
                        assert_eq!(counts[kind], Default::default());
                    }
                }
                check(table, QuadraticExt::<Beta3>::zero());
                check(table, CubicExt::<Beta3>::zero());
                check(table, ConstQuotient::<2, Modulus>::zero());
                check(table, runtime_zero());
            }
        );

        macro_rules! carrier_boundaries {
            ($module:ident, $zero:expr) => {
                mod $module {
                    use super::*;
                    #[test]
                    fn m0() {
                        conformance($zero, 0, BOUNDARIES);
                    }
                    #[test]
                    fn m1() {
                        conformance($zero, 1, BOUNDARIES);
                    }
                    #[test]
                    fn m63() {
                        conformance($zero, 63, BOUNDARIES);
                    }
                    #[test]
                    fn m64() {
                        conformance($zero, 64, BOUNDARIES);
                    }
                    #[test]
                    fn m65() {
                        conformance($zero, 65, BOUNDARIES);
                    }
                    #[test]
                    fn blocked_permutation_cycle() {
                        blocked_cycle($zero);
                    }
                    #[test]
                    fn blocked_square() {
                        conformance($zero, 128, &[128]);
                    }
                    #[test]
                    fn blocked_tall() {
                        conformance($zero, 128, &[65]);
                    }
                    #[test]
                    fn blocked_wide() {
                        conformance($zero, 65, &[128]);
                    }
                }
            };
        }

        carrier_boundaries!(prime, Fp::<7>::zero());
        carrier_boundaries!(byte_prime, Fp::<251>::zero());
        carrier_boundaries!(medium_prime, Fp::<65521>::zero());
        carrier_boundaries!(mersenne31, Fp::<MERSENNE_31>::zero());
        carrier_boundaries!(binary, Gf2m8::zero());
        carrier_boundaries!(quadratic, QuadraticExt::<Beta3>::zero());
        carrier_boundaries!(cubic, CubicExt::<Beta3>::zero());
        carrier_boundaries!(constant, ConstQuotient::<2, Modulus>::zero());
        carrier_boundaries!(runtime, runtime_zero());

        struct TowerCubic;
        impl ExtConfig for TowerCubic {
            type BaseField = QuadraticExt<Beta3>;
            const NON_RESIDUE: Self::BaseField = QuadraticExt::new(Fp::new(0), Fp::new(1));
        }

        #[test]
        fn nested_tower() {
            conformance(CubicExt::<TowerCubic>::zero(), 7, &[5, 7, 9]);
        }

        #[test]
        fn tower_solve_reuses_the_workspace_of_its_ple() {
            use crate::field::panel_gemm::count_checkouts;

            let zero = CubicExt::<TowerCubic>::zero();
            for n in [1, 2, 8] {
                let a = field_matrix_with_rank_from_seed(&zero, n, n, n, 0x51A7 ^ n as u64);
                let rhs = (0..n).map(|i| a.get(i, 0)).collect();
                let (ple, ple_parts) = count_checkouts(|| a.clone().ple());
                let (solution, parts) = count_checkouts(|| a.solve(&rhs));
                assert_eq!(solution, ple.solve(&rhs), "order {n}");
                assert_eq!(parts, ple_parts, "order {n}");
            }
        }

        #[test]
        fn tower_transform_checks_out_only_the_parts_of_its_ple() {
            use crate::field::panel_gemm::count_checkouts;

            let zero = CubicExt::<TowerCubic>::zero();
            for (m, n) in [(1, 1), (2, 2), (3, 5)] {
                let a = field_matrix_with_rank_from_seed(&zero, m, n, m, 0x51A7 ^ n as u64);
                let (ple, ple_parts) = count_checkouts(|| a.clone().ple());
                let (transform, parts) = count_checkouts(|| a.rref_with_transform());
                // A single row is its own echelon form and checks out nothing.
                let expected = if m == 1 { 0 } else { ple_parts };
                assert_eq!(parts, expected, "{m}×{n}");
                assert_eq!(ple.rank(), m, "{m}×{n}");
                assert_eq!(gemm(&transform.0, &a), transform.1, "{m}×{n}");
            }
        }

        #[cfg(feature = "parallel")]
        #[test]
        fn worker_counts_produce_the_same_rref_and_rank() {
            use crate::field::matrix::each_gemm_loan;

            let zero = ConstQuotient::<2, Modulus>::zero();
            let a = field_matrix_with_rank_from_seed(&zero, 128, 256, 96, 0xCB2F_9C0E);
            let oracle = ple_scalar_oracle(&a);
            let (_, expected) = scalar_back_sub_oracle(row_echelon_oracle(&a, oracle.clone()));
            let check = || {
                assert_eq!(oracle_tuple(a.clone().ple()), oracle);
                assert_eq!(a.rref(), (expected.clone(), 96));
            };
            for workers in [1, 2, 3, 6] {
                let pool = rayon::ThreadPoolBuilder::new()
                    .num_threads(workers)
                    .build()
                    .unwrap();
                pool.install(|| each_gemm_loan(check));
            }
            each_gemm_loan(check);
        }

        fn runtime_zero() -> crate::gfpn::QuotientElement<Fp<7>> {
            let field = QuotientField::new(
                Fp::<7>::zero(),
                FieldPoly::new(vec![Fp::new(3), Fp::new(6), Fp::new(1)]),
            )
            .unwrap();
            field.element(vec![]).unwrap()
        }
    }

    /// `rref_with_transform` through the scalar back-substitution loop, bypassing
    /// `try_blocked_back_sub`.
    fn rref_with_transform_scalar_oracle<F: FiniteField>(
        a: &FieldMatrix<F>,
    ) -> (FieldMatrix<F>, FieldMatrix<F>) {
        scalar_back_sub_oracle(row_echelon_oracle(a, ple_scalar_oracle(a)))
    }

    fn scalar_back_sub_oracle<F: FiniteField>(
        (mut x, mut e): (FieldMatrix<F>, FieldMatrix<F>),
    ) -> (FieldMatrix<F>, FieldMatrix<F>) {
        let (m, n) = e.shape();
        if m == 0 || n == 0 {
            return (x, e);
        }
        let zero = e.get(0, 0).zero_like();
        let one = zero.one_like();
        let mut pivots: Vec<(usize, usize)> = Vec::new();
        let mut last: isize = -1;
        for i in 0..m {
            let start = (last + 1).max(0) as usize;
            let mut found: Option<usize> = None;
            for j in start..n {
                if e.get(i, j) != zero {
                    found = Some(j);
                    break;
                }
            }
            if let Some(p) = found {
                pivots.push((i, p));
                last = p as isize;
            } else {
                break;
            }
        }
        for &(pi, pc) in &pivots {
            let pivot_val = e.get(pi, pc);
            if pivot_val != one {
                let inv = pivot_val.inv().unwrap();
                for j in 0..n {
                    let v = e.get(pi, j) * inv.clone();
                    e.set(pi, j, v);
                }
                for j in 0..m {
                    let v = x.get(pi, j) * inv.clone();
                    x.set(pi, j, v);
                }
            }
            for k in 0..m {
                if k == pi {
                    continue;
                }
                let factor = e.get(k, pc);
                if factor == zero {
                    continue;
                }
                for j in 0..n {
                    let v = e.get(k, j) - factor.clone() * e.get(pi, j);
                    e.set(k, j, v);
                }
                for j in 0..m {
                    let v = x.get(k, j) - factor.clone() * x.get(pi, j);
                    x.set(k, j, v);
                }
            }
        }
        (x, e)
    }

    proptest::proptest! {
        #![proptest_config(proptest::test_runner::Config { cases: 8, .. proptest::test_runner::Config::default() })]

        #[test]
        fn prop_blocked_rref_boundary_sweep_uniform_fp7(seed in 0u64..1_000_000) {
            for &m in PANEL_BOUNDARY_LENS {
                for &n in PANEL_BOUNDARY_LENS {
                    let mseed = seed
                        .wrapping_add((m as u64).wrapping_mul(0x9E37_79B9))
                        .wrapping_add((n as u64).wrapping_mul(0x517C_C1B7));
                    let a = random_fp::<7>(m, n, mseed);
                    let (x_blocked, r_blocked) = a.rref_with_transform();
                    let (x_scalar, r_scalar) = rref_with_transform_scalar_oracle(&a);
                    proptest::prop_assert_eq!(&r_blocked, &r_scalar,
                        "R mismatch m={} n={} seed={}", m, n, mseed);
                    proptest::prop_assert_eq!(&x_blocked, &x_scalar,
                        "X mismatch m={} n={} seed={}", m, n, mseed);
                }
            }
        }

        #[test]
        fn prop_blocked_rref_boundary_sweep_uniform_fp31(seed in 0u64..1_000_000) {
            for &m in PANEL_BOUNDARY_LENS {
                for &n in PANEL_BOUNDARY_LENS {
                    let mseed = seed
                        .wrapping_add((m as u64).wrapping_mul(0x9E37_79B9))
                        .wrapping_add((n as u64).wrapping_mul(0x517C_C1B7));
                    let a = random_fp::<31>(m, n, mseed);
                    let (x_blocked, r_blocked) = a.rref_with_transform();
                    let (x_scalar, r_scalar) = rref_with_transform_scalar_oracle(&a);
                    proptest::prop_assert_eq!(&r_blocked, &r_scalar,
                        "R mismatch m={} n={} seed={}", m, n, mseed);
                    proptest::prop_assert_eq!(&x_blocked, &x_scalar,
                        "X mismatch m={} n={} seed={}", m, n, mseed);
                }
            }
        }

        #[test]
        fn prop_blocked_rref_boundary_sweep_uniform_fp127(seed in 0u64..1_000_000) {
            for &m in PANEL_BOUNDARY_LENS {
                for &n in PANEL_BOUNDARY_LENS {
                    let mseed = seed
                        .wrapping_add((m as u64).wrapping_mul(0x9E37_79B9))
                        .wrapping_add((n as u64).wrapping_mul(0x517C_C1B7));
                    let a = random_fp::<127>(m, n, mseed);
                    let (x_blocked, r_blocked) = a.rref_with_transform();
                    let (x_scalar, r_scalar) = rref_with_transform_scalar_oracle(&a);
                    proptest::prop_assert_eq!(&r_blocked, &r_scalar,
                        "R mismatch m={} n={} seed={}", m, n, mseed);
                    proptest::prop_assert_eq!(&x_blocked, &x_scalar,
                        "X mismatch m={} n={} seed={}", m, n, mseed);
                }
            }
        }

        #[test]
        fn prop_blocked_rref_boundary_sweep_uniform_fp241(seed in 0u64..1_000_000) {
            for &m in PANEL_BOUNDARY_LENS {
                for &n in PANEL_BOUNDARY_LENS {
                    let mseed = seed
                        .wrapping_add((m as u64).wrapping_mul(0x9E37_79B9))
                        .wrapping_add((n as u64).wrapping_mul(0x517C_C1B7));
                    let a = random_fp::<241>(m, n, mseed);
                    let (x_blocked, r_blocked) = a.rref_with_transform();
                    let (x_scalar, r_scalar) = rref_with_transform_scalar_oracle(&a);
                    proptest::prop_assert_eq!(&r_blocked, &r_scalar,
                        "R mismatch m={} n={} seed={}", m, n, mseed);
                    proptest::prop_assert_eq!(&x_blocked, &x_scalar,
                        "X mismatch m={} n={} seed={}", m, n, mseed);
                }
            }
        }

        #[test]
        fn prop_blocked_rref_boundary_sweep_uniform_fp251(seed in 0u64..1_000_000) {
            for &m in PANEL_BOUNDARY_LENS {
                for &n in PANEL_BOUNDARY_LENS {
                    let mseed = seed
                        .wrapping_add((m as u64).wrapping_mul(0x9E37_79B9))
                        .wrapping_add((n as u64).wrapping_mul(0x517C_C1B7));
                    let a = random_fp::<251>(m, n, mseed);
                    let (x_blocked, r_blocked) = a.rref_with_transform();
                    let (x_scalar, r_scalar) = rref_with_transform_scalar_oracle(&a);
                    proptest::prop_assert_eq!(&r_blocked, &r_scalar,
                        "R mismatch m={} n={} seed={}", m, n, mseed);
                    proptest::prop_assert_eq!(&x_blocked, &x_scalar,
                        "X mismatch m={} n={} seed={}", m, n, mseed);
                }
            }
        }

        #[test]
        fn prop_blocked_rref_boundary_sweep_uniform_fp65521(seed in 0u64..1_000_000) {
            for &m in PANEL_BOUNDARY_LENS {
                for &n in PANEL_BOUNDARY_LENS {
                    let mseed = seed
                        .wrapping_add((m as u64).wrapping_mul(0x9E37_79B9))
                        .wrapping_add((n as u64).wrapping_mul(0x517C_C1B7));
                    let a = random_fp::<65521>(m, n, mseed);
                    let (x_blocked, r_blocked) = a.rref_with_transform();
                    let (x_scalar, r_scalar) = rref_with_transform_scalar_oracle(&a);
                    proptest::prop_assert_eq!(&r_blocked, &r_scalar,
                        "R mismatch m={} n={} seed={}", m, n, mseed);
                    proptest::prop_assert_eq!(&x_blocked, &x_scalar,
                        "X mismatch m={} n={} seed={}", m, n, mseed);
                }
            }
        }

        #[test]
        fn prop_blocked_rref_boundary_sweep_uniform_mersenne31(seed in 0u64..1_000_000) {
            for &m in PANEL_BOUNDARY_LENS {
                for &n in PANEL_BOUNDARY_LENS {
                    let mseed = seed
                        .wrapping_add((m as u64).wrapping_mul(0x9E37_79B9))
                        .wrapping_add((n as u64).wrapping_mul(0x517C_C1B7));
                    let a = random_fp::<MERSENNE_31>(m, n, mseed);
                    let (x_blocked, r_blocked) = a.rref_with_transform();
                    let (x_scalar, r_scalar) = rref_with_transform_scalar_oracle(&a);
                    proptest::prop_assert_eq!(&r_blocked, &r_scalar,
                        "R mismatch m={} n={} seed={}", m, n, mseed);
                    proptest::prop_assert_eq!(&x_blocked, &x_scalar,
                        "X mismatch m={} n={} seed={}", m, n, mseed);
                }
            }
        }
    }

    proptest::proptest! {
        #![proptest_config(proptest::test_runner::Config { cases: 8, .. proptest::test_runner::Config::default() })]

        #[test]
        fn prop_blocked_rref_boundary_sweep_deficient_fp7(seed in 0u64..1_000_000) {
            for &m in PANEL_BOUNDARY_LENS {
                for &n in PANEL_BOUNDARY_LENS {
                    let min_dim = m.min(n);
                    if min_dim < 2 { continue; }
                    let rank = min_dim / 2;
                    if rank == 0 { continue; }
                    let mseed = seed
                        .wrapping_add((m as u64).wrapping_mul(0x9E37_79B9))
                        .wrapping_add((n as u64).wrapping_mul(0x517C_C1B7));
                    let a = random_fp_rank_deficient::<7>(m, n, rank, mseed);
                    let (x_blocked, r_blocked) = a.rref_with_transform();
                    let (x_scalar, r_scalar) = rref_with_transform_scalar_oracle(&a);
                    proptest::prop_assert_eq!(&r_blocked, &r_scalar,
                        "R mismatch m={} n={} rank={} seed={}", m, n, rank, mseed);
                    proptest::prop_assert_eq!(&x_blocked, &x_scalar,
                        "X mismatch m={} n={} rank={} seed={}", m, n, rank, mseed);
                }
            }
        }

        #[test]
        fn prop_blocked_rref_boundary_sweep_deficient_fp31(seed in 0u64..1_000_000) {
            for &m in PANEL_BOUNDARY_LENS {
                for &n in PANEL_BOUNDARY_LENS {
                    let min_dim = m.min(n);
                    if min_dim < 2 { continue; }
                    let rank = min_dim / 2;
                    if rank == 0 { continue; }
                    let mseed = seed
                        .wrapping_add((m as u64).wrapping_mul(0x9E37_79B9))
                        .wrapping_add((n as u64).wrapping_mul(0x517C_C1B7));
                    let a = random_fp_rank_deficient::<31>(m, n, rank, mseed);
                    let (x_blocked, r_blocked) = a.rref_with_transform();
                    let (x_scalar, r_scalar) = rref_with_transform_scalar_oracle(&a);
                    proptest::prop_assert_eq!(&r_blocked, &r_scalar,
                        "R mismatch m={} n={} rank={} seed={}", m, n, rank, mseed);
                    proptest::prop_assert_eq!(&x_blocked, &x_scalar,
                        "X mismatch m={} n={} rank={} seed={}", m, n, rank, mseed);
                }
            }
        }

        #[test]
        fn prop_blocked_rref_boundary_sweep_deficient_fp127(seed in 0u64..1_000_000) {
            for &m in PANEL_BOUNDARY_LENS {
                for &n in PANEL_BOUNDARY_LENS {
                    let min_dim = m.min(n);
                    if min_dim < 2 { continue; }
                    let rank = min_dim / 2;
                    if rank == 0 { continue; }
                    let mseed = seed
                        .wrapping_add((m as u64).wrapping_mul(0x9E37_79B9))
                        .wrapping_add((n as u64).wrapping_mul(0x517C_C1B7));
                    let a = random_fp_rank_deficient::<127>(m, n, rank, mseed);
                    let (x_blocked, r_blocked) = a.rref_with_transform();
                    let (x_scalar, r_scalar) = rref_with_transform_scalar_oracle(&a);
                    proptest::prop_assert_eq!(&r_blocked, &r_scalar,
                        "R mismatch m={} n={} rank={} seed={}", m, n, rank, mseed);
                    proptest::prop_assert_eq!(&x_blocked, &x_scalar,
                        "X mismatch m={} n={} rank={} seed={}", m, n, rank, mseed);
                }
            }
        }

        #[test]
        fn prop_blocked_rref_boundary_sweep_deficient_fp241(seed in 0u64..1_000_000) {
            for &m in PANEL_BOUNDARY_LENS {
                for &n in PANEL_BOUNDARY_LENS {
                    let min_dim = m.min(n);
                    if min_dim < 2 { continue; }
                    let rank = min_dim / 2;
                    if rank == 0 { continue; }
                    let mseed = seed
                        .wrapping_add((m as u64).wrapping_mul(0x9E37_79B9))
                        .wrapping_add((n as u64).wrapping_mul(0x517C_C1B7));
                    let a = random_fp_rank_deficient::<241>(m, n, rank, mseed);
                    let (x_blocked, r_blocked) = a.rref_with_transform();
                    let (x_scalar, r_scalar) = rref_with_transform_scalar_oracle(&a);
                    proptest::prop_assert_eq!(&r_blocked, &r_scalar,
                        "R mismatch m={} n={} rank={} seed={}", m, n, rank, mseed);
                    proptest::prop_assert_eq!(&x_blocked, &x_scalar,
                        "X mismatch m={} n={} rank={} seed={}", m, n, rank, mseed);
                }
            }
        }

        #[test]
        fn prop_blocked_rref_boundary_sweep_deficient_fp251(seed in 0u64..1_000_000) {
            for &m in PANEL_BOUNDARY_LENS {
                for &n in PANEL_BOUNDARY_LENS {
                    let min_dim = m.min(n);
                    if min_dim < 2 { continue; }
                    let rank = min_dim / 2;
                    if rank == 0 { continue; }
                    let mseed = seed
                        .wrapping_add((m as u64).wrapping_mul(0x9E37_79B9))
                        .wrapping_add((n as u64).wrapping_mul(0x517C_C1B7));
                    let a = random_fp_rank_deficient::<251>(m, n, rank, mseed);
                    let (x_blocked, r_blocked) = a.rref_with_transform();
                    let (x_scalar, r_scalar) = rref_with_transform_scalar_oracle(&a);
                    proptest::prop_assert_eq!(&r_blocked, &r_scalar,
                        "R mismatch m={} n={} rank={} seed={}", m, n, rank, mseed);
                    proptest::prop_assert_eq!(&x_blocked, &x_scalar,
                        "X mismatch m={} n={} rank={} seed={}", m, n, rank, mseed);
                }
            }
        }

        #[test]
        fn prop_blocked_rref_boundary_sweep_deficient_fp65521(seed in 0u64..1_000_000) {
            for &m in PANEL_BOUNDARY_LENS {
                for &n in PANEL_BOUNDARY_LENS {
                    let min_dim = m.min(n);
                    if min_dim < 2 { continue; }
                    let rank = min_dim / 2;
                    if rank == 0 { continue; }
                    let mseed = seed
                        .wrapping_add((m as u64).wrapping_mul(0x9E37_79B9))
                        .wrapping_add((n as u64).wrapping_mul(0x517C_C1B7));
                    let a = random_fp_rank_deficient::<65521>(m, n, rank, mseed);
                    let (x_blocked, r_blocked) = a.rref_with_transform();
                    let (x_scalar, r_scalar) = rref_with_transform_scalar_oracle(&a);
                    proptest::prop_assert_eq!(&r_blocked, &r_scalar,
                        "R mismatch m={} n={} rank={} seed={}", m, n, rank, mseed);
                    proptest::prop_assert_eq!(&x_blocked, &x_scalar,
                        "X mismatch m={} n={} rank={} seed={}", m, n, rank, mseed);
                }
            }
        }

        #[test]
        fn prop_blocked_rref_boundary_sweep_deficient_mersenne31(seed in 0u64..1_000_000) {
            for &m in PANEL_BOUNDARY_LENS {
                for &n in PANEL_BOUNDARY_LENS {
                    let min_dim = m.min(n);
                    if min_dim < 2 { continue; }
                    let rank = min_dim / 2;
                    if rank == 0 { continue; }
                    let mseed = seed
                        .wrapping_add((m as u64).wrapping_mul(0x9E37_79B9))
                        .wrapping_add((n as u64).wrapping_mul(0x517C_C1B7));
                    let a = random_fp_rank_deficient::<MERSENNE_31>(m, n, rank, mseed);
                    let (x_blocked, r_blocked) = a.rref_with_transform();
                    let (x_scalar, r_scalar) = rref_with_transform_scalar_oracle(&a);
                    proptest::prop_assert_eq!(&r_blocked, &r_scalar,
                        "R mismatch m={} n={} rank={} seed={}", m, n, rank, mseed);
                    proptest::prop_assert_eq!(&x_blocked, &x_scalar,
                        "X mismatch m={} n={} rank={} seed={}", m, n, rank, mseed);
                }
            }
        }
    }

    #[test]
    fn test_rref_128x128_fp7_blocked_back_sub() {
        let a = random_fp::<7>(128, 128, 0xBB01);
        let (x_blocked, r_blocked) = a.rref_with_transform();
        let (x_scalar, r_scalar) = rref_with_transform_scalar_oracle(&a);
        assert_eq!(r_blocked, r_scalar, "RREF mismatch 128×128 Fp<7>");
        assert_eq!(x_blocked, x_scalar, "transform mismatch 128×128 Fp<7>");
    }

    #[test]
    fn test_rref_128x64_fp7_blocked_back_sub() {
        // max(m, n) = 128 >= threshold; n = 64 < threshold.
        let a = random_fp::<7>(128, 64, 0xBB02);
        let (x_blocked, r_blocked) = a.rref_with_transform();
        let (x_scalar, r_scalar) = rref_with_transform_scalar_oracle(&a);
        assert_eq!(r_blocked, r_scalar);
        assert_eq!(x_blocked, x_scalar);
    }

    #[test]
    fn test_rref_64x128_fp7_blocked_back_sub() {
        // max(m, n) = 128 >= threshold; m = 64 < threshold.
        let a = random_fp::<7>(64, 128, 0xBB03);
        let (x_blocked, r_blocked) = a.rref_with_transform();
        let (x_scalar, r_scalar) = rref_with_transform_scalar_oracle(&a);
        assert_eq!(r_blocked, r_scalar);
        assert_eq!(x_blocked, x_scalar);
    }

    #[test]
    fn test_rref_128x128_rank_deficient_fp7_blocked_back_sub() {
        // Rank 64, so some pivot columns are absent.
        let a = random_fp_rank_deficient::<7>(128, 128, 64, 0xBB04);
        let (x_blocked, r_blocked) = a.rref_with_transform();
        let (x_scalar, r_scalar) = rref_with_transform_scalar_oracle(&a);
        assert_eq!(r_blocked, r_scalar);
        assert_eq!(x_blocked, x_scalar);
    }

    #[test]
    fn test_ple_panel_route_boundary_is_the_conservative_panel_width() {
        // The byte lane's conservative width is wider than the conservative
        // panel base width, so the panel base width is the boundary that binds.
        assert_eq!(
            ple_panel_route(Some(PlePanelLane::Byte), PLE_PANEL_RECURSIVE_BASE),
            PlePanelRoute::PanelBase
        );
        assert_eq!(
            ple_panel_route(Some(PlePanelLane::Byte), PLE_PANEL_RECURSIVE_BASE + 1),
            PlePanelRoute::SubPanelRecursion
        );
    }

    #[test]
    fn test_ple_panel_route_width_overrides_select_all_routes() {
        // (panel base width, lane width, window, route)
        let cases = [
            (128, Some(256), 128, PlePanelRoute::PanelBase),
            (128, Some(256), 129, PlePanelRoute::SubPanelRecursion),
            (128, Some(256), 256, PlePanelRoute::SubPanelRecursion),
            (128, Some(256), 257, PlePanelRoute::RecursiveSplit),
            (128, Some(256), 4096, PlePanelRoute::RecursiveSplit),
            (128, Some(128), 128, PlePanelRoute::PanelBase),
            (128, Some(128), 129, PlePanelRoute::RecursiveSplit),
            (32, Some(16), 16, PlePanelRoute::PanelBase),
            (32, Some(16), 17, PlePanelRoute::RecursiveSplit),
            (32, Some(16), 33, PlePanelRoute::SubPanelRecursion),
            (32, Some(16), 4096, PlePanelRoute::SubPanelRecursion),
            (128, Some(256), 33, PlePanelRoute::PanelBase),
            (32, Some(32), 33, PlePanelRoute::RecursiveSplit),
            (usize::MAX, Some(256), 256, PlePanelRoute::PanelBase),
            (
                usize::MAX,
                Some(256),
                usize::MAX,
                PlePanelRoute::RecursiveSplit,
            ),
            (128, None, 64, PlePanelRoute::RecursiveSplit),
        ];
        for (base, lane, win, route) in cases {
            assert_eq!(
                ple_panel_route_resolved(base, lane, win),
                route,
                "base={base} lane={lane:?} win={win}"
            );
        }
    }

    /// Full-rank and rank-deficient PLE on windows at the lane-width split
    /// boundary equals the column-by-column oracle.
    fn lane_split_boundary_sweep_fp<const P: u64>(lane_max_cols: usize) {
        for d in [0usize, 1, 63, 64, 65] {
            for n in [lane_max_cols + d, 2 * lane_max_cols + d] {
                let tall = random_fp::<P>(65, n, P ^ n as u64).transpose();
                assert_eq!(
                    oracle_tuple(tall.clone().ple()),
                    ple_scalar_oracle(&tall),
                    "P={P} tall n={n}"
                );
                for m in [1usize, 63, 64, 65, lane_max_cols + 1] {
                    let seed = (P << 32) ^ ((m as u64) << 16) ^ n as u64;
                    let full = random_fp::<P>(m, n, seed);
                    let deficient =
                        random_fp_rank_deficient::<P>(m, n, m.min(n).div_ceil(2), seed ^ 0xD5);
                    for a in [full, deficient] {
                        assert_eq!(
                            oracle_tuple(a.clone().ple()),
                            ple_scalar_oracle(&a),
                            "P={P} m={m} n={n}"
                        );
                    }
                }
            }
        }
        let empty = random_fp::<P>(0, lane_max_cols + 1, 0);
        assert_eq!(oracle_tuple(empty.clone().ple()), ple_scalar_oracle(&empty));
    }

    #[test]
    fn test_ple_lane_split_boundary_matches_oracle_fp7() {
        lane_split_boundary_sweep_fp::<7>(tuning::active().ple().panel_byte_lane_max_cols());
    }

    #[test]
    fn test_ple_lane_split_boundary_matches_oracle_fp31() {
        lane_split_boundary_sweep_fp::<31>(tuning::active().ple().panel_byte_lane_max_cols());
    }

    #[test]
    fn ple_byte_walk_keeps_the_binary_extension_block() {
        let tuning = tuning::active();
        let ple = tuning.ple();
        let a = random_gf2m8(65, ple.panel_byte_lane_max_cols() - 1, 42);
        reset_max_effective_panel_dispatch_cols();
        assert_eq!(oracle_tuple(a.clone().ple()), ple_scalar_oracle(&a));
        assert_eq!(
            max_effective_panel_dispatch_cols(),
            Gf2m8::simd_ple_panel_lane(None).map(|_| ple.panel_base_max_cols())
        );
    }

    #[test]
    fn ple_tall_byte_panel_requires_all_pivots_in_the_head() {
        use crate::field::triangular::{
            last_effective_triangular_route, reset_last_effective_triangular_route,
        };
        let n = tuning::active().ple().sub_panel_cols(true);
        let mut a = random_fp::<251>(3 * n + 1, n, 42);
        for i in 0..n {
            a.row_mut(i)[..i].fill(Fp::new(0));
            a.set(i, i, Fp::new(250));
        }
        a.swap_rows(0, 1);
        a.swap_rows(1, n - 1);
        for full in [true, false] {
            if !full {
                a.row_mut(n - 1).fill(Fp::new(0));
            }
            reset_last_effective_triangular_route();
            let factors = a.clone().ple();
            if Fp::<251>::simd_ple_panel_lane(None).is_some()
                && crate::simd::maybe_fp_small_f32().is_some()
            {
                assert_eq!(last_effective_triangular_route().is_some(), full);
            }
            assert_eq!(oracle_tuple(factors), ple_scalar_oracle(&a));
        }
    }

    #[test]
    fn ple_byte_walk_preserves_swaps_across_packed_subpanels() {
        let n = tuning::active().ple().panel_byte_lane_max_cols() - 1;
        let mut a = random_fp::<251>(n + 1, n, 42);
        for i in 0..n {
            a.row_mut(i)[..n - i - 1].fill(Fp::new(0));
            a.set(i, n - i - 1, Fp::new(250));
        }
        a.swap_rows(0, 1);
        reset_max_effective_panel_dispatch_cols();
        assert_eq!(oracle_tuple(a.clone().ple()), ple_scalar_oracle(&a));
        if Fp::<251>::simd_ple_panel_lane(None).is_some()
            && crate::simd::maybe_fp_small_f32().is_some()
        {
            use gf2_kernels_simd::{
                fp_small_f32::N_R,
                fp_small_panel::{KC, NR},
            };
            let width = max_effective_panel_dispatch_cols().unwrap();
            assert_eq!(width * size_of::<[f32; N_R]>(), KC * NR);
        }
    }

    #[test]
    fn test_ple_lane_split_boundary_matches_oracle_fp251() {
        lane_split_boundary_sweep_fp::<251>(tuning::active().ple().panel_byte_lane_max_cols());
    }

    #[test]
    fn test_ple_lane_split_boundary_matches_oracle_fp65521() {
        lane_split_boundary_sweep_fp::<65521>(tuning::active().ple().panel_u16_lane_max_cols());
    }

    #[test]
    fn test_ple_base_route_boundary_is_the_conservative_scalar_base() {
        assert_eq!(
            ple_base_route(PLE_SCALAR_BASE_MAX_COLS_DEFAULT),
            PleBaseRoute::ScalarBase
        );
        assert_eq!(
            ple_base_route(PLE_SCALAR_BASE_MAX_COLS_DEFAULT + 1),
            PleBaseRoute::BlockRecursive
        );
    }

    #[test]
    fn forced_back_substitution_matches_the_oracle_on_both_sides_of_the_threshold() {
        for (m, n) in [(1, 5), (5, 5), (40, 40), (40, 80), (80, 40), (128, 128)] {
            let a = random_fp::<7>(m, n, 0x9E02 + (m * n) as u64);
            let expected = direct_rref_oracle_fp(&a);
            for route in [
                BackSubstitution::Automatic,
                BackSubstitution::Scalar,
                BackSubstitution::Blocked,
            ] {
                let choice = Routes::AUTOMATIC.with_back_substitution(route);
                let (x, r) = choice.on(&a).rref_with_transform();
                assert_eq!(r, expected, "{m}×{n} {route:?}");
                assert_eq!(gemm(&x, &a), r, "{m}×{n} {route:?}");
            }
        }
    }

    #[test]
    fn test_back_sub_route_boundary() {
        assert_eq!(
            back_sub_route(BLOCKED_BACK_SUB_MIN_DIM - 1, BLOCKED_BACK_SUB_MIN_DIM - 1),
            BackSubRoute::Scalar
        );
        // `max(m, n)` carries the comparison, so either dimension alone
        // reaching the threshold selects the blocked arm.
        assert_eq!(
            back_sub_route(BLOCKED_BACK_SUB_MIN_DIM, 1),
            BackSubRoute::Blocked
        );
        assert_eq!(
            back_sub_route(1, BLOCKED_BACK_SUB_MIN_DIM),
            BackSubRoute::Blocked
        );
    }

    /// Runs the panel-base hook on `[col_lo, col_hi)` of `a` with fresh and
    /// with lent scratch, twice lent, against `ple_base_direct`.
    fn assert_panel_base_hook_matches_direct<F: ConstField>(
        a: &FieldMatrix<F>,
        col_lo: usize,
        col_hi: usize,
    ) {
        let (m, n) = a.shape();
        let mut expected = a.clone();
        let mut expected_perm: Vec<usize> = (0..m).collect();
        let mut expected_pivots = Vec::new();
        let expected_rank = if m == 0 {
            0
        } else {
            ple_base_direct(
                &mut expected.submat_mut(.., ..),
                col_lo,
                col_hi,
                &mut expected_perm,
                &mut expected_pivots,
                None,
            )
        };
        let mut part = WorkspacePart::default();
        for lent in [false, true, true] {
            let mut got = a.clone();
            let mut perm: Vec<usize> = (0..m).collect();
            let mut pivots = Vec::new();
            let rank = F::try_simd_ple_panel_base(
                got.as_data_mut_slice(),
                n,
                m,
                col_lo,
                col_hi,
                &mut perm,
                &mut pivots,
                lent.then_some(&mut part),
            );
            assert_eq!(rank.is_some(), F::simd_ple_panel_lane(None).is_some());
            let Some(rank) = rank else { return };
            let shape = (m, n, col_lo, col_hi, lent);
            assert_eq!(rank, expected_rank, "rank at {shape:?}");
            assert_eq!(perm, expected_perm, "perm at {shape:?}");
            assert_eq!(pivots, expected_pivots, "pivots at {shape:?}");
            assert_eq!(got, expected, "compact storage at {shape:?}");
        }
    }

    /// Word-boundary row counts on a window right of column 0, full rank and
    /// with repeated rows and a zero column.
    fn panel_base_hook_cells<F: ConstField>(entry: impl Fn(u64) -> F) {
        for m in [0, 1, 63, 64, 65] {
            let n = m + 3;
            let (col_lo, col_hi) = (1, n.min(1 + PLE_PANEL_RECURSIVE_BASE));
            let mut a = FieldMatrix::new(m, n, F::zero());
            for i in 0..m {
                for j in 0..n {
                    let x = ((i << 16 | j) as u64 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15);
                    a.set(i, j, entry(x ^ x >> 31));
                }
            }
            assert_panel_base_hook_matches_direct(&a, col_lo, col_hi);
            for i in (2..m).step_by(3) {
                for j in 0..n {
                    a.set(i, j, a.get(i - 1, j));
                }
            }
            for i in 0..m {
                a.set(i, col_lo + 1, F::zero());
            }
            assert_panel_base_hook_matches_direct(&a, col_lo, col_hi);
        }
    }

    #[test]
    fn panel_base_hook_matches_direct_with_and_without_lent_scratch() {
        panel_base_hook_cells(|x| crate::gf2m::Gf256::<crate::gf2m::Poly11d>::new(x as u8));
        panel_base_hook_cells(|x| Gf2m8::from_u64(x & 0xff));
        panel_base_hook_cells(Fp::<251>::new);
        panel_base_hook_cells(Fp::<65521>::new);
    }

    /// Handles of runtime fields in the public eliminations. One entry on
    /// another handle decides alike wherever it lies.
    mod runtime_handles {
        use super::*;
        use crate::field::resources::{
            take_table_observations,
            ResourcePolicy::{self, Ordinary, Prepare, Prohibit},
        };
        use crate::reference::DenseInverse;
        use std::panic::{catch_unwind, AssertUnwindSafe};

        type Matrix = FieldMatrix<Gf2mElement>;

        type Run = fn(&Matrix) -> Vec<Matrix>;

        const RUNS: [(&str, Run); 6] = [
            ("ple", |a| {
                let (_, l, e) = a.clone().ple().into_factors();
                vec![l, e]
            }),
            ("echelon_form", |a| vec![a.echelon_form().0]),
            ("rref", |a| vec![a.rref().0]),
            ("rref_with_metadata", |a| {
                vec![a.rref_with_metadata().matrix]
            }),
            ("row_echelon", |a| {
                let (x, e) = a.row_echelon();
                vec![x, e]
            }),
            ("rref_with_transform", |a| {
                let (x, r) = a.rref_with_transform();
                vec![x, r]
            }),
        ];

        /// A field and another of its degree, both fresh descriptors.
        const FIELDS: [(usize, u64, u64); 2] = [(8, 0x11d, 0x11b), (16, 0x1002d, 0x1100b)];

        fn field(degree: usize, modulus: u64, policy: ResourcePolicy) -> Gf2mField {
            Gf2mField::new(degree, modulus).with_resources(policy)
        }

        fn dense(field: &Gf2mField, m: usize, n: usize) -> Matrix {
            let mut state = 1u64;
            let mut a = FieldMatrix::new(m, n, field.zero());
            for i in 0..m {
                for j in 0..n {
                    state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
                    // Nonzero, so that every entry takes part in arithmetic.
                    a.set(i, j, field.element((state >> 57) + 1));
                }
            }
            a
        }

        /// Entries first, last and between, in blocks of the handle
        /// comparison and in their tails.
        fn positions(m: usize, n: usize) -> [(usize, usize); 6] {
            let last = (m - 1, n - 1);
            [
                (0, 0),
                (0, n - 1),
                (m / 2, n / 2),
                (m / 2, 3),
                (m - 1, 0),
                last,
            ]
        }

        /// The first two and the last fit one panel. The third is wider than a
        /// panel and takes blocked back substitution.
        const SHAPES: [(usize, usize); 4] = [(9, 9), (33, 41), (17, 130), (65, 20)];

        #[test]
        fn one_stricter_entry_decides_before_any_table_access() {
            for (degree, modulus, _) in FIELDS {
                for own in [Ordinary, Prepare] {
                    let own = field(degree, modulus, own);
                    own.one().prepare_resources();
                    let strict = field(degree, modulus, Prohibit);
                    for (m, n) in SHAPES {
                        let a = dense(&own, m, n);
                        for (name, run) in RUNS {
                            let expected = run(&a);
                            for (i, j) in positions(m, n) {
                                let mut mixed = a.clone();
                                mixed.set(i, j, strict.element(a.get(i, j).value()));
                                take_table_observations();
                                let result = run(&mixed);
                                let at = format!("{name}, degree {degree}, {m}x{n}, ({i}, {j})");
                                assert_eq!(take_table_observations(), Default::default(), "{at}");
                                assert_eq!(result, expected, "{at}");
                                for part in &result {
                                    let strict = |v: &Gf2mElement| v.resource_policy() == Prohibit;
                                    assert!(part.as_data_slice().iter().all(strict), "{at}");
                                }
                            }
                        }
                    }
                }
            }
        }

        #[test]
        fn equal_fields_built_twice_give_the_same_factors() {
            for (degree, modulus, _) in FIELDS {
                for policy in [Prohibit, Ordinary, Prepare] {
                    let own = field(degree, modulus, policy);
                    let twin = field(degree, modulus, policy);
                    for (m, n) in SHAPES {
                        let a = dense(&own, m, n);
                        for (name, run) in RUNS {
                            let expected = run(&a);
                            for (i, j) in positions(m, n) {
                                let mut mixed = a.clone();
                                mixed.set(i, j, twin.element(a.get(i, j).value()));
                                let result = run(&mixed);
                                let at = format!("{name}, degree {degree}, {m}x{n}, ({i}, {j})");
                                assert_eq!(result, expected, "{at}");
                                for part in &result {
                                    let same = |v: &Gf2mElement| v.resource_policy() == policy;
                                    assert!(part.as_data_slice().iter().all(same), "{at}");
                                }
                            }
                        }
                    }
                }
            }
        }

        fn assert_panics_as_scalar_arithmetic(at: &str, run: impl FnOnce() -> Vec<Matrix>) {
            let panic = catch_unwind(AssertUnwindSafe(run)).expect_err(at);
            let text = panic
                .downcast_ref::<String>()
                .map(String::as_str)
                .or_else(|| panic.downcast_ref::<&str>().copied())
                .unwrap();
            let scalar =
                ["add", "multiply"].map(|op| format!("Cannot {op} elements from different fields"));
            assert!(scalar.iter().any(|s| s == text), "{at}: {text}");
        }

        #[test]
        fn a_foreign_entry_panics_as_scalar_arithmetic_does() {
            for (degree, modulus, other) in FIELDS {
                let own = field(degree, modulus, Ordinary);
                for policy in [Prohibit, Ordinary] {
                    let foreign = field(degree, other, policy);
                    for (m, n) in SHAPES {
                        let a = dense(&own, m, n);
                        for (name, run) in RUNS {
                            for (i, j) in positions(m, n) {
                                let mut mixed = a.clone();
                                mixed.set(i, j, foreign.element(a.get(i, j).value()));
                                let at = format!("{name}, degree {degree}, {m}x{n}, ({i}, {j})");
                                assert_panics_as_scalar_arithmetic(&at, || run(&mixed));
                            }
                        }
                    }
                }
            }
        }

        type Solve = fn(&Matrix, &Matrix) -> Vec<Matrix>;

        fn column(b: &Matrix) -> FieldVec<Gf2mElement> {
            b.as_data_slice()
                .iter()
                .step_by(b.cols())
                .cloned()
                .collect()
        }

        fn as_matrix(x: FieldVec<Gf2mElement>) -> Matrix {
            FieldMatrix::from_raw_parts(x.len(), 1, x)
        }

        type HeldSolve<'a> = (&'a str, bool, &'a dyn Fn(&Matrix) -> Matrix);

        /// The flag tells whether the solver reads the right-hand side beyond
        /// its first column; `None`, that it takes none.
        const SOLVES: [(&str, Option<bool>, Solve); 5] = [
            ("inv", None, |a, _| vec![a.inv().unwrap()]),
            ("inv from triangular factors", None, |a, _| {
                let choice = Routes::AUTOMATIC.with_dense_inverse(DenseInverse::TriangularFactors);
                vec![choice.on(a).inv().unwrap()]
            }),
            ("det", None, |a, _| vec![FieldMatrix::new(1, 1, a.det())]),
            ("solve", Some(false), |a, b| {
                vec![as_matrix(a.solve(&column(b)).unwrap())]
            }),
            ("solve_batch", Some(true), |a, b| {
                vec![a.solve_batch(b).unwrap()]
            }),
        ];

        /// Orders within a panel and one wider; the right-hand sides end in a
        /// partial block.
        const SYSTEMS: [(usize, usize); 3] = [(9, 5), (33, 11), (130, 3)];

        fn system(own: &Gf2mField, n: usize, k: usize) -> (Matrix, Matrix) {
            let both = dense(own, n + k, n);
            let b = dense(own, n + 1, k);
            (
                both.submat(..n, ..).to_owned(),
                b.submat(1.., ..).to_owned(),
            )
        }

        /// The systems with one entry of the matrix or the right-hand side
        /// replaced by its value over `other`.
        fn mixed_systems(
            (a, b): &(Matrix, Matrix),
            uses: Option<bool>,
            other: &Gf2mField,
        ) -> Vec<(Matrix, Matrix)> {
            let plant = |x: &Matrix, (i, j)| {
                let mut x = x.clone();
                x.set(i, j, other.element(x.get(i, j).value()));
                x
            };
            let (n, k) = b.shape();
            let mut out: Vec<_> = positions(n, n).map(|at| (plant(a, at), b.clone())).into();
            if let Some(batch) = uses {
                let last = if batch { k } else { 1 };
                out.extend(
                    [(0, 0), (n / 2, last - 1), (n - 1, 0), (n - 1, last - 1)]
                        .map(|at| (a.clone(), plant(b, at))),
                );
            }
            out
        }

        #[test]
        fn solvers_take_the_strictest_policy_of_matrix_and_right_hand_side() {
            for (degree, modulus, _) in FIELDS {
                for (own, other) in [
                    (Ordinary, Prohibit),
                    (Prepare, Prohibit),
                    (Prepare, Prepare),
                ] {
                    let decided = own.meet(other);
                    let own = field(degree, modulus, own);
                    own.one().prepare_resources();
                    let other = field(degree, modulus, other);
                    for (n, k) in SYSTEMS {
                        let (a, b) = system(&own, n, k);
                        for (name, uses, solve) in SOLVES {
                            let expected = solve(&a, &b);
                            let mixed = mixed_systems(&(a.clone(), b.clone()), uses, &other);
                            for (case, (a, b)) in mixed.iter().enumerate() {
                                let at = format!("{name}, degree {degree}, {n}x{k}, case {case}");
                                take_table_observations();
                                let result = solve(a, b);
                                if decided == Prohibit {
                                    assert_eq!(
                                        take_table_observations(),
                                        Default::default(),
                                        "{at}"
                                    );
                                }
                                assert_eq!(result, expected, "{at}");
                                let policy = |v: &Gf2mElement| v.resource_policy() == decided;
                                assert!(result[0].as_data_slice().iter().all(policy), "{at}");
                            }
                        }
                    }
                }
            }
        }

        #[test]
        fn solvers_panic_on_a_foreign_entry_of_either_operand() {
            for (degree, modulus, other) in FIELDS {
                let own = field(degree, modulus, Ordinary);
                for policy in [Prohibit, Ordinary] {
                    let foreign = field(degree, other, policy);
                    for (n, k) in SYSTEMS {
                        let operands = system(&own, n, k);
                        for (name, uses, solve) in SOLVES {
                            for (case, (a, b)) in
                                mixed_systems(&operands, uses, &foreign).iter().enumerate()
                            {
                                let at = format!("{name}, degree {degree}, {n}x{k}, case {case}");
                                assert_panics_as_scalar_arithmetic(&at, || solve(a, b));
                            }
                        }
                    }
                }
            }
        }

        #[test]
        fn held_factors_take_a_stricter_right_hand_side() {
            for (degree, modulus, _) in FIELDS {
                let own = field(degree, modulus, Prepare);
                own.one().prepare_resources();
                let strict = field(degree, modulus, Prohibit);
                for (n, k) in SYSTEMS {
                    let (a, b) = system(&own, n, k);
                    let held = a.clone().ple();
                    let runs: [HeldSolve; 2] = [
                        ("solve", false, &|b| {
                            as_matrix(held.solve(&column(b)).unwrap())
                        }),
                        ("solve_batch", true, &|b| held.solve_batch(b).unwrap()),
                    ];
                    for (name, batch, solve) in runs {
                        let expected = solve(&b);
                        let mixed = mixed_systems(&(a.clone(), b.clone()), Some(batch), &strict);
                        for (case, (_, b)) in mixed.iter().enumerate().skip(6) {
                            let at = format!("{name}, degree {degree}, {n}x{k}, case {case}");
                            take_table_observations();
                            let result = solve(b);
                            assert_eq!(take_table_observations(), Default::default(), "{at}");
                            assert_eq!(result, expected, "{at}");
                            let strict = |v: &Gf2mElement| v.resource_policy() == Prohibit;
                            assert!(result.as_data_slice().iter().all(strict), "{at}");
                        }
                    }
                }
            }
        }

        /// Nothing but the pivot search reads the entries of a zero matrix,
        /// which still rejects a zero of another field.
        #[test]
        fn a_foreign_zero_panics_in_the_pivot_search() {
            for (degree, modulus, other) in FIELDS {
                let own = field(degree, modulus, Ordinary);
                for policy in [Prohibit, Ordinary] {
                    let foreign = field(degree, other, policy);
                    for (m, n) in SHAPES {
                        for (name, run) in RUNS {
                            for (i, j) in positions(m, n) {
                                let mut a = FieldMatrix::new(m, n, own.zero());
                                a.set(i, j, foreign.zero());
                                let at = format!("{name}, degree {degree}, {m}x{n}, ({i}, {j})");
                                let panic =
                                    catch_unwind(AssertUnwindSafe(|| run(&a))).expect_err(&at);
                                let text = panic.downcast_ref::<String>().unwrap();
                                assert!(text.contains("failed to invert"), "{at}: {text}");
                            }
                        }
                    }
                }
            }
        }

        /// The panel hook reads the handles of its window alone, and writes
        /// nothing when one of them differs in field or policy.
        #[test]
        fn the_panel_hook_checks_each_entry_of_its_window() {
            let own = field(8, 0x11d, Ordinary);
            let (m, stride) = (19, 29);
            let a = dense(&own, m, stride);
            let run = |a: &Matrix, cols: &std::ops::Range<usize>| {
                let mut data = a.as_data_slice().to_vec();
                let mut perm: Vec<_> = (0..m).collect();
                let mut pivots = Vec::new();
                let rank = Gf2mElement::try_simd_ple_panel_base(
                    &mut data,
                    stride,
                    m,
                    cols.start,
                    cols.end,
                    &mut perm,
                    &mut pivots,
                    None,
                );
                (rank, data, perm, pivots)
            };
            for cols in [0..8, 3..4, 5..12, 2..19] {
                let expected = run(&a, &cols);
                if expected.0.is_none() {
                    // The build or host lacks the byte kernels.
                    return;
                }
                for (field, admitted) in [
                    (field(8, 0x11d, Ordinary), true),
                    (field(8, 0x11d, Prohibit), false),
                    (field(8, 0x11b, Ordinary), false),
                ] {
                    for i in [0, 1, m - 1] {
                        for j in 0..stride {
                            let mut mixed = a.clone();
                            mixed.set(i, j, field.element(a.get(i, j).value()));
                            let before = mixed.as_data_slice().to_vec();
                            // The hook takes its admission from the sample.
                            if !admitted && (i, j) == (0, cols.start) {
                                continue;
                            }
                            let (rank, data, perm, pivots) = run(&mixed, &cols);
                            let at = format!("window {cols:?}, ({i}, {j})");
                            if admitted {
                                let result = (rank, data, perm, pivots);
                                assert_eq!(result, expected, "{at}");
                            } else if cols.contains(&j) {
                                assert_eq!(rank, None, "{at}");
                                assert_eq!(data, before, "{at}");
                                let handles =
                                    |(x, y): (&Gf2mElement, &Gf2mElement)| x.shares_handle(y);
                                assert!(data.iter().zip(&before).all(handles), "{at}");
                                assert!(perm.into_iter().eq(0..m) && pivots.is_empty(), "{at}");
                            } else {
                                assert_eq!(rank, expected.0, "{at}");
                            }
                        }
                    }
                }
            }
        }
    }
}

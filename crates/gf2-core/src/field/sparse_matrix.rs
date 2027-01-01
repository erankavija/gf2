//! Sparse matrices over a generic [`FiniteField`]: Compressed-Sparse-Row
//! ([`SpFieldMatrix<F>`]) and Compressed-Sparse-Column
//! ([`SpFieldMatrixCsc<F>`]) storage with conversions, element access,
//! matrix–vector and matrix–matrix products, and reduced row-echelon form.
//! The field-generic counterpart of [`crate::sparse::SpBitMatrix`];
//! duplicate coordinates sum where the GF(2) type cancels them. Rows and
//! columns stay in natural order.
//!
//! Products and elimination over a runtime [binary field](crate::gf2m::Gf2mField)
//! resolve the resource policy of participating entries before they read an
//! optional table.
//! Products inspect only right rows indexed by the left operand, or nonempty
//! left rows for a transposed matrix–vector product.

#[cfg(not(verify_lean))]
use super::{FlatPresentation, FlatShape};
use crate::field::matrix::FieldMatrix;
use crate::field::vec::{clone_slice, FieldVec};
use crate::field::{ConstField, FiniteField, RowsOutcome};
use crate::matrix_like::MatrixLike;
use crate::reference::PivotWindow;
#[cfg(not(verify_lean))]
use crate::reference::SparseProduct;
use crate::reference::{Routes, RowStrips};
#[cfg(not(verify_lean))]
use std::ops::Range;

#[cfg(not(verify_lean))]
pub(crate) mod convolution;
#[cfg(not(verify_lean))]
mod packed_matmul;
pub(crate) mod row_split;
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub use row_split::last_row_strips;
#[cfg(test)]
mod runtime_policy_tests;

#[cfg(all(test, not(verify_lean)))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PackedMatmulRoute {
    Convolution,
    Powers,
}

#[cfg(all(test, not(verify_lean)))]
thread_local! {
    pub(crate) static MATMUL_PACKED: std::cell::Cell<Option<PackedMatmulRoute>> =
        const { std::cell::Cell::new(None) };
    /// Element type of the last sparse kernel that this thread entered. The
    /// kernels report it themselves, so it does not repeat the route decision.
    pub(crate) static SPARSE_CARRIER: std::cell::Cell<Option<&'static str>> =
        const { std::cell::Cell::new(None) };
}

#[cfg(all(test, not(verify_lean)))]
pub(super) fn record_sparse_carrier<F>() {
    SPARSE_CARRIER.set(Some(std::any::type_name::<F>()));
}

use super::panel_gemm::WorkspacePart;
#[cfg(not(verify_lean))]
use super::resources::ResourcePolicy;
#[cfg(test)]
use super::resources::TableKind;
use super::resources::{mixed_slices, mixed_witness, one_handle, PolicyWitness};
use std::borrow::Borrow;

struct RrefWorkspace<F> {
    rows: Vec<Vec<(usize, F)>>,
    merged: Vec<(usize, F)>,
    products: Vec<F>,
    pivot_values: Vec<F>,
}

impl<F> Default for RrefWorkspace<F> {
    fn default() -> Self {
        Self {
            rows: Vec::new(),
            merged: Vec::new(),
            products: Vec::new(),
            pivot_values: Vec::new(),
        }
    }
}

#[cfg(not(verify_lean))]
impl<F: 'static + Send + Sync> super::panel_gemm::RetainedWorkspace for RrefWorkspace<F> {
    fn idle_buffer_bytes(&mut self) -> usize {
        self.merged.clear();
        self.products.clear();
        self.pivot_values.clear();
        self.rows.capacity() * size_of::<Vec<(usize, F)>>()
            + (self.merged.capacity() + self.rows.iter().map(Vec::capacity).sum::<usize>())
                * size_of::<(usize, F)>()
            + (self.products.capacity() + self.pivot_values.capacity()) * size_of::<F>()
    }
}

/// Packing retained by an immutable CSR matrix for forward dense products.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "io", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "io", serde(rename_all = "kebab-case"))]
pub enum SparseProductPacking {
    /// No packed values have been prepared.
    Native,
    /// One packed-power exponent per nonzero.
    PackedPowers,
    /// Two polynomial halves per nonzero.
    #[cfg_attr(feature = "io", serde(rename = "packed-convolution"))]
    Convolution,
    /// Packed convolution for fitting rows and native products for longer rows.
    MixedConvolution,
}

/// Row-major sparse matrix over a [`FiniteField`] in Compressed-Sparse-Row
/// (CSR) form.
///
/// All stored values are non-zero (constructors canonicalise) and per-row
/// column indices are sorted ascending.
///
/// Over a runtime field, results carry the handle described at
/// [`ResourcePolicy`].
pub struct SpFieldMatrix<F: FiniteField> {
    rows: usize,
    cols: usize,
    /// Length `rows + 1`. Row `r` owns indices `row_ptr[r]..row_ptr[r + 1]`.
    row_ptr: Vec<usize>,
    /// Column indices of non-zero entries. Sorted ascending within each row.
    col_idx: Vec<usize>,
    /// Non-zero values, aligned with [`col_idx`]; guaranteed non-zero.
    values: Vec<F>,
    /// Declared preparation, which route selection reads in place of the
    /// state of `products`.
    prepared: bool,
    /// Whether all `values` share a handle, determined by the first product
    /// over a runtime field.
    one_handle: std::sync::OnceLock<bool>,
    products: std::sync::OnceLock<std::sync::Arc<MatrixProducts>>,
}

impl<F: FiniteField> Clone for SpFieldMatrix<F> {
    fn clone(&self) -> Self {
        Self {
            rows: self.rows,
            cols: self.cols,
            row_ptr: self.row_ptr.clone(),
            col_idx: self.col_idx.clone(),
            values: clone_slice(&self.values, 0),
            prepared: self.prepared,
            one_handle: self.one_handle.clone(),
            products: self.products.clone(),
        }
    }
}

#[derive(Default)]
struct MatrixProducts {
    logs: std::sync::OnceLock<Option<log_products::MatrixLogs>>,
    #[cfg(not(verify_lean))]
    convolution: std::sync::OnceLock<Option<convolution::Packing>>,
    #[cfg(not(verify_lean))]
    flat_convolution: std::sync::OnceLock<Option<convolution::FlatPacking>>,
}

impl<F: FiniteField> std::fmt::Debug for SpFieldMatrix<F> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SpFieldMatrix")
            .field("rows", &self.rows)
            .field("cols", &self.cols)
            .field("row_ptr", &self.row_ptr)
            .field("col_idx", &self.col_idx)
            .field("values", &self.values)
            .finish()
    }
}

impl<F: FiniteField> Eq for SpFieldMatrix<F> {}

impl<F: FiniteField> PartialEq for SpFieldMatrix<F> {
    fn eq(&self, other: &Self) -> bool {
        self.shape() == other.shape() && self.as_raw_parts() == other.as_raw_parts()
    }
}

/// Column-major sparse matrix over a [`FiniteField`] in
/// Compressed-Sparse-Column (CSC) form.
///
/// All stored values are non-zero and per-column row indices are sorted
/// ascending.
#[derive(Debug, PartialEq, Eq)]
pub struct SpFieldMatrixCsc<F: FiniteField> {
    rows: usize,
    cols: usize,
    /// Length `cols + 1`. Column `c` owns indices `col_ptr[c]..col_ptr[c + 1]`.
    col_ptr: Vec<usize>,
    /// Row indices of non-zero entries. Sorted ascending within each column.
    row_idx: Vec<usize>,
    /// Non-zero values aligned with [`row_idx`]; guaranteed non-zero.
    values: Vec<F>,
}

impl<F: FiniteField> Clone for SpFieldMatrixCsc<F> {
    fn clone(&self) -> Self {
        Self {
            rows: self.rows,
            cols: self.cols,
            col_ptr: self.col_ptr.clone(),
            row_idx: self.row_idx.clone(),
            values: clone_slice(&self.values, 0),
        }
    }
}

/// A zero-filled output keeps the zero of each empty row.
///
/// Outlined at one call per product, so that the caller of the product does not
/// decide the register allocation of the row loop.
#[inline(never)]
pub(crate) fn csr_matvec_into<'a, F: FiniteField, V, B: std::borrow::Borrow<F>>(
    (row_ptr, col_idx, values): (&[usize], &[usize], &'a [V]),
    xs: &[F],
    zero: &F,
    value: impl Fn(&'a V) -> B,
    add: impl Fn(&mut F::Wide, &F, &F),
    y: &mut [F],
) {
    // Per-row delayed-reduction dot product over the CSR slices, with
    // no gather buffer: products accumulate in `F::Wide` and are reduced
    // once per chunk of at most `max_unreduced_additions()` terms.
    let kmax = F::max_unreduced_additions();
    for (bounds, cell) in row_ptr[..=y.len()].windows(2).zip(y) {
        let start = bounds[0];
        let end = bounds[1];
        if start == end {
            continue;
        }
        *cell = native_row_dot(
            &values[start..end],
            &col_idx[start..end],
            zero,
            kmax,
            &value,
            |c| &xs[c],
            &add,
        );
    }
}

/// Visits each indexed right row once, in first-use order.
fn indexed_rows(columns: &[usize], right_rows: usize) -> impl Iterator<Item = usize> + '_ {
    let mut seen = crate::BitVec::zeros(right_rows);
    columns.iter().copied().filter(move |&row| {
        if seen.get(row) {
            false
        } else {
            seen.set(row, true);
            true
        }
    })
}

/// Visits all left entries, then the dense right rows the CSR indexes. A
/// vector visits one entry per stored column, repeats included. A matrix
/// visits each indexed row once and marks rows in a scratch bitset of one bit
/// per right row.
pub(crate) fn visit_csr_dense_participants<'a, F>(
    values: &'a [F],
    columns: &[usize],
    rhs: &'a [F],
    width: usize,
    mut visit: impl FnMut(&'a F),
) {
    values.iter().for_each(&mut visit);
    if width == 1 {
        columns.iter().for_each(|&k| visit(&rhs[k]));
    } else if width != 0 && !columns.is_empty() {
        indexed_rows(columns, rhs.len() / width)
            .flat_map(|k| &rhs[k * width..][..width])
            .for_each(visit);
    }
}

/// Resolves all left entries and precisely the dense right rows used by the CSR.
fn csr_dense_witness<'a, F: FiniteField>(
    values: &'a [F],
    columns: &[usize],
    rhs: &'a [F],
    width: usize,
) -> Option<&'a F> {
    let mut witness = PolicyWitness::new();
    // A run of entries that share a handle reads its policy once.
    let mut last: Option<&F> = None;
    visit_csr_dense_participants(values, columns, rhs, width, |v| {
        if !last.is_some_and(|last| last.shares_handle(v)) {
            witness.push::<F>(v);
            last = Some(v);
        }
    });
    witness.mixed()
}

/// The policies of a sparse matrix and a dense right operand.
struct Resolved<'a, F> {
    /// The witness to rebind the participating entries to, when they differ.
    winner: Option<&'a F>,
    /// Whether the right operand carries one handle, so that its first entry
    /// decides the field of all.
    shared: bool,
}

impl<F> Resolved<'_, F> {
    /// Nothing to resolve, as over a compile-time field.
    const UNIFORM: Self = Self {
        winner: None,
        shared: false,
    };
}

/// Returns a field zero from the first element of `from_values`, else from
/// [`FiniteField::zero_hint`]. Panics when neither exists.
fn zero_witness<F: FiniteField>(from_values: &[F]) -> F {
    if let Some(v) = from_values.first() {
        v.zero_like()
    } else if let Some(z) = F::zero_hint() {
        z
    } else {
        panic!(
            "SpFieldMatrix: no zero witness available; \
             use F: ConstField or build the matrix with at least one non-zero entry"
        );
    }
}

/// [`zero_witness`] over two candidate slices.
fn zero_witness_pair<F: FiniteField>(a: &[F], b: &[F]) -> F {
    if let Some(v) = a.first() {
        v.zero_like()
    } else if let Some(v) = b.first() {
        v.zero_like()
    } else if let Some(z) = F::zero_hint() {
        z
    } else {
        panic!(
            "SpFieldMatrix: no zero witness available; \
             use F: ConstField or provide at least one non-zero operand"
        );
    }
}

#[inline(always)]
pub(super) fn add_whole_product<F: FiniteField>(sum: &mut F::Wide, a: &F, b: &F) {
    *sum += a.mul_product_sum_wide(b);
}

// The CSR row is nonempty and the gather maps its columns into one RHS lane.
// `add` adds a product to a sum of `mul_product_sum_wide` products.
#[inline(always)]
fn native_row_dot<'a, 'v, F: FiniteField, V, B: std::borrow::Borrow<F>>(
    values_row: &'v [V],
    cols_row: &[usize],
    zero: &F,
    kmax: usize,
    value: impl Fn(&'v V) -> B,
    rhs: impl Fn(usize) -> &'a F,
    add: impl Fn(&mut F::Wide, &F, &F),
) -> F {
    let n = values_row.len();
    let at = |i: usize| value(&values_row[i]);

    // One Montgomery product skips the high-limb remainder needed for a wide sum.
    if F::zero_hint().is_some() && zero.extension_degree() == 1 && n == 1 {
        return at(0).borrow().clone() * rhs(cols_row[0]).clone();
    }

    if kmax == usize::MAX {
        // No overflow is possible (e.g. GF(2^m), `Wide = Self`).
        let mut acc = at(0).borrow().mul_product_sum_wide(rhs(cols_row[0]));
        for (v, &c) in values_row[1..].iter().zip(&cols_row[1..]) {
            add(&mut acc, value(v).borrow(), rhs(c));
        }
        F::reduce_product_sum_wide(&acc)
    } else if kmax == 0 {
        // Degenerate: reduce after every multiply.
        let mut acc = at(0).borrow().clone() * rhs(cols_row[0]).clone();
        for (i, &c) in cols_row.iter().enumerate().skip(1) {
            acc += &(at(i).borrow().clone() * rhs(c).clone());
        }
        acc
    } else {
        let mut result = zero.zero_like();
        let mut offset = 0usize;
        while offset < n {
            let end = offset + (n - offset).min(kmax);
            // Slices of one length: the loop over the entries checks no index of its own.
            let mut entries = values_row[offset..end].iter().zip(&cols_row[offset..end]);
            let Some((v, &c)) = entries.next() else { break };
            let mut acc = value(v).borrow().mul_product_sum_wide(rhs(c));
            for (v, &c) in entries {
                add(&mut acc, value(v).borrow(), rhs(c));
            }
            result += &F::reduce_product_sum_wide(&acc);
            offset = end;
        }
        result
    }
}

/// One product per visited `(A entry, B entry)` pair of a CSR matmul.
trait PairProducts<F> {
    /// State hoisted out of the inner loop for one entry of `A`.
    type Left;
    fn left(&self, a: usize) -> Self::Left;
    fn product(&self, left: &Self::Left, b: usize) -> F;
}

trait RowSums<F> {
    type Left;
    fn left(&self, a: usize) -> Self::Left;
    fn add(&mut self, left: &Self::Left, b: usize, column: usize);
    fn take(&mut self, column: usize) -> F;
}

struct FieldSums<P, F> {
    pairs: P,
    sums: Vec<Option<F>>,
}

impl<F: FiniteField, P: PairProducts<F>> RowSums<F> for FieldSums<P, F> {
    type Left = P::Left;

    #[inline]
    fn left(&self, a: usize) -> Self::Left {
        self.pairs.left(a)
    }

    #[inline]
    fn add(&mut self, left: &Self::Left, b: usize, column: usize) {
        let product = self.pairs.product(left, b);
        let slot = &mut self.sums[column];
        if let Some(sum) = slot {
            *sum += &product;
        } else {
            *slot = Some(product);
        }
    }

    #[inline]
    fn take(&mut self, column: usize) -> F {
        self.sums[column].take().expect("touched column")
    }
}

/// The resolved left factor already carries the meet with every right factor.
/// Scalar multiplication checks the field and retains the left handle on ties.
struct NativePairs<'a, F, Left> {
    left: Left,
    right: &'a [F],
}

impl<F: FiniteField, B: Borrow<F>, Left: Fn(usize) -> B> PairProducts<F>
    for NativePairs<'_, F, Left>
{
    type Left = B;

    #[inline]
    fn left(&self, a: usize) -> B {
        (self.left)(a)
    }

    #[inline]
    fn product(&self, left: &B, b: usize) -> F {
        left.borrow().clone() * &self.right[b]
    }
}

#[cfg(all(not(verify_lean), any(test, feature = "test-support")))]
static FORCE_GENERAL_SPARSE_DECODE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Forces the general decoder for forward sparse table products in this process.
///
/// Tests that set this hook run in a fresh process.
#[doc(hidden)]
#[cfg(all(not(verify_lean), any(test, feature = "test-support")))]
pub fn force_general_sparse_decode(force: bool) {
    FORCE_GENERAL_SPARSE_DECODE.store(force, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(not(verify_lean))]
#[inline]
fn general_sparse_decode_forced() -> bool {
    #[cfg(any(test, feature = "test-support"))]
    {
        FORCE_GENERAL_SPARSE_DECODE.load(std::sync::atomic::Ordering::Relaxed)
    }
    #[cfg(not(any(test, feature = "test-support")))]
    {
        false
    }
}

pub(crate) mod log_products {
    #[cfg(not(verify_lean))]
    use super::row_split::Plan;
    #[cfg(test)]
    thread_local! {
        pub(crate) static LOG_PACK_STRIPS: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
    }
    #[cfg(not(verify_lean))]
    use super::*;
    #[cfg(not(verify_lean))]
    use crate::field::packed_powers::PackedLanes;
    use crate::field::packed_powers::PackedPowers;
    #[cfg(not(verify_lean))]
    use crate::field::packed_powers::{coordinates, with_coordinates, PowerCoordinates};
    use crate::field::resources::PackedTable;
    #[cfg(not(verify_lean))]
    use crate::field::{resources::TablePermit, CoordinateLayout, PresentationCoordinates};

    #[cfg(test)]
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum MatvecCoordinates {
        Fixed,
        General,
    }

    #[cfg(test)]
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum MatmatDecoder {
        Fixed,
        General,
    }

    #[cfg(test)]
    thread_local! {
        // Restored by field::matrix::observation_cells.
        pub(crate) static MATVEC_COORDINATES: std::cell::Cell<Option<MatvecCoordinates>> =
            const { std::cell::Cell::new(None) };
        // Restored by field::matrix::observation_cells.
        pub(crate) static MATMAT_DECODER: std::cell::Cell<Option<MatmatDecoder>> =
            const { std::cell::Cell::new(None) };
        // Restored by field::matrix::observation_cells.
        pub(crate) static MATMAT_BLOCK: std::cell::Cell<Option<usize>> =
            const { std::cell::Cell::new(None) };
        // Restored by field::matrix::observation_cells.
        pub(crate) static MATMUL_TABLE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    #[cfg(all(test, feature = "parallel"))]
    #[test]
    fn library_pool_wait_preserves_sparse_matvec_observations() {
        crate::field::matrix::tests::assert_library_wait_preserves(
            || {
                MATVEC_COORDINATES.set(Some(MatvecCoordinates::Fixed));
                MATMAT_DECODER.set(Some(MatmatDecoder::Fixed));
                MATMUL_TABLE.set(true);
            },
            || {
                MATVEC_COORDINATES.set(Some(MatvecCoordinates::General));
                MATMAT_DECODER.set(Some(MatmatDecoder::General));
                MATMUL_TABLE.set(false);
            },
            || {
                (
                    MATVEC_COORDINATES.get(),
                    MATMAT_DECODER.get(),
                    MATMUL_TABLE.get(),
                )
            },
        );
    }

    pub(super) struct MatrixLogs {
        tables: PackedTable<'static>,
        values: Vec<u16>,
    }

    #[cfg(not(verify_lean))]
    struct PowerSums<'a, C> {
        left: &'a [u16],
        right: &'a [u16],
        powers: &'a [u64],
        sums: Vec<u64>,
        lanes: PackedLanes,
        codec: C,
    }

    #[cfg(not(verify_lean))]
    impl<F: FiniteField, C: PowerCoordinates<F>> RowSums<F> for PowerSums<'_, C> {
        type Left = u32;

        #[inline]
        fn left(&self, a: usize) -> u32 {
            u32::from(self.left[a])
        }

        #[inline]
        fn add(&mut self, &left: &u32, b: usize, column: usize) {
            self.sums[column] +=
                PackedPowers::product_in(self.powers, left, u32::from(self.right[b]));
        }

        #[inline]
        fn take(&mut self, column: usize) -> F {
            self.codec
                .fixed_element(std::mem::take(&mut self.sums[column]), self.lanes)
        }
    }

    /// Products of nonzero values through one decoded period of generator powers.
    #[cfg(not(verify_lean))]
    struct PowerPairs<'a, F> {
        a: &'a [u16],
        b: &'a [u16],
        powers: &'a [F],
    }

    #[cfg(not(verify_lean))]
    impl<F: FiniteField> PairProducts<F> for PowerPairs<'_, F> {
        type Left = usize;

        #[inline]
        fn left(&self, a: usize) -> usize {
            usize::from(self.a[a])
        }

        #[inline]
        fn product(&self, &left: &usize, b: usize) -> F {
            // Both logs are below the period, so one subtraction reduces the sum.
            let sum = left + usize::from(self.b[b]);
            let period = self.powers.len();
            self.powers[if sum >= period { sum - period } else { sum }].clone()
        }
    }

    /// The table and column block share a nonzero reference budget. Under
    /// structural admission, a table exceeding L2 leaves L1d to the block.
    pub(in crate::field) fn column_block(
        table: usize,
        budget: usize,
        l2: usize,
        l1d: usize,
    ) -> usize {
        let available = match budget {
            0 if table > l2 => l1d,
            0 => (l2 - table).min(l1d),
            cap => cap.saturating_sub(table).min(l1d),
        };
        (available / (size_of::<u64>() + size_of::<u32>())).max(1)
    }

    impl PackedPowers {
        fn column_block(&self, budget: usize) -> usize {
            let caches = crate::tuning::host_caches();
            column_block(self.table_bytes(), budget, caches.l2, caches.l1d)
        }

        #[inline]
        fn accumulate(&self, mut sum: u64, columns: &[usize], values: &[u16], rhs: &[u32]) -> u64 {
            let powers = self.powers();
            // With a nonzero length known, a clamped index needs no check per entry.
            assert!(!powers.is_empty());
            for (&col, &a) in columns.iter().zip(values) {
                sum += Self::product_in(powers, u32::from(a), rhs[col]);
            }
            sum
        }

        fn accumulate_block(
            &self,
            sums: &mut [u64],
            cols: &[usize],
            logs: &[u16],
            rhs: &[u32],
            stride: usize,
        ) {
            // One 128-bit group of RHS exponents keeps independent sums in registers.
            const GROUP: usize = size_of::<u128>() / size_of::<u32>();
            let (groups, tail) = sums.as_chunks_mut::<GROUP>();
            let mut start = 0;
            for group in groups {
                let mut packed = *group;
                for (&col, &a) in cols.iter().zip(logs) {
                    let offset = col * stride + start;
                    let b = rhs[offset..].first_chunk::<GROUP>().unwrap();
                    for (sum, &b) in packed.iter_mut().zip(b) {
                        *sum += self.product(u32::from(a), b);
                    }
                }
                *group = packed;
                start += GROUP;
            }
            if !tail.is_empty() {
                for (&col, &a) in cols.iter().zip(logs) {
                    let offset = col * stride + start;
                    let segment = &rhs[offset..offset + tail.len()];
                    for (sum, &b) in tail.iter_mut().zip(segment) {
                        *sum += self.product(u32::from(a), b);
                    }
                }
            }
        }

        // Outlined, so that rows of one chunk keep their state in registers.
        #[inline(never)]
        fn accumulate_long_block(
            &self,
            sums: &mut [u64],
            mut cols: &[usize],
            mut logs: &[u16],
            rhs: &[u32],
            stride: usize,
        ) {
            while logs.len() > self.chunk {
                let (c, tail_cols) = cols.split_at(self.chunk);
                let (v, tail_logs) = logs.split_at(self.chunk);
                self.accumulate_block(sums, c, v, rhs, stride);
                for sum in &mut *sums {
                    *sum = self.reduce(*sum);
                }
                (cols, logs) = (tail_cols, tail_logs);
            }
            self.accumulate_block(sums, cols, logs, rhs, stride);
        }

        #[inline]
        fn row_sum(&self, columns: &[usize], values: &[u16], rhs: &[u32]) -> u64 {
            if values.len() <= self.chunk {
                return self.accumulate(0, columns, values, rhs);
            }
            self.long_row_sum(columns, values, rhs)
        }

        #[inline(never)]
        fn long_row_sum(&self, mut columns: &[usize], mut values: &[u16], rhs: &[u32]) -> u64 {
            let mut sum = 0;
            while values.len() > self.chunk {
                let (cols, remaining_cols) = columns.split_at(self.chunk);
                let (logs, remaining_logs) = values.split_at(self.chunk);
                sum = self.reduce(self.accumulate(sum, cols, logs, rhs));
                columns = remaining_cols;
                values = remaining_logs;
            }
            self.accumulate(sum, columns, values, rhs)
        }
    }

    #[cfg(not(verify_lean))]
    impl<F: FiniteField> SpFieldMatrix<F> {
        fn log_witness(&self) -> Option<&F> {
            if matches!(self.cached_logs(), Some(None)) {
                return None;
            }
            self.values.first()
        }

        /// `permit` precedes the read of retained logarithms, and a declined
        /// admission leaves the slot unset.
        /// Racing callers each allocate 2 bytes per stored entry. Only the
        /// winner retains its buffer. The others free theirs before returning.
        fn matrix_logs(
            &self,
            codec: &impl PowerCoordinates<F>,
            permit: &TablePermit,
            plan: Option<&Plan>,
        ) -> Option<&MatrixLogs> {
            #[cfg(test)]
            TableKind::MatrixLogs.record_lock(self.products.get().is_none());
            let slot = &self.products.get_or_init(Default::default).logs;
            if let Some(retained) = slot.get() {
                #[cfg(test)]
                if retained.is_some() {
                    TableKind::MatrixLogs.record(|counts| counts.local += 1);
                }
                return retained.as_ref();
            }
            let Some(tables) = codec.permitted_tables(permit) else {
                // A field without these tables stays without them.
                #[cfg(test)]
                TableKind::MatrixLogs.record_lock(slot.get().is_none());
                return slot.get_or_init(|| None).as_ref();
            };
            let powers: &PackedPowers = &tables;
            #[cfg(test)]
            LOG_PACK_STRIPS.set(Some(plan.map_or(1, Plan::strip_count)));
            // Finish pool work before publication. A worker awaiting strips
            // can steal another first product of this matrix.
            let values = Plan::encode(
                plan.map(|p| p.entries(&self.row_ptr)),
                &self.values,
                0u16,
                || (),
                |(), v| Some(codec.log(powers, v)? as u16),
            );
            #[cfg(test)]
            TableKind::MatrixLogs.record_lock(slot.get().is_none());
            slot.get_or_init(|| {
                let values = values?;
                #[cfg(test)]
                TableKind::MatrixLogs.record(|counts| counts.build += 1);
                Some(MatrixLogs {
                    values,
                    tables: tables.retain(),
                })
            })
            .as_ref()
        }

        /// Encodes the entries where the field's packed powers are admitted.
        pub(super) fn prepare_logs(&self) -> bool {
            self.log_witness()
                .and_then(coordinates)
                .is_some_and(|choice| {
                    with_coordinates!(choice, |codec| codec
                        .permit(0, 0)
                        .is_some_and(|permit| self.matrix_logs(&codec, &permit, None).is_some()))
                })
        }

        fn log_rows<'a>(
            &'a self,
            matrix: &'a MatrixLogs,
            rows: Range<usize>,
        ) -> impl Iterator<Item = (&'a [usize], &'a [u16])> {
            self.row_ptr[rows.start..=rows.end]
                .windows(2)
                .map(move |bounds| {
                    let range = bounds[0]..bounds[1];
                    (&self.col_idx[range.clone()], &matrix.values[range])
                })
        }

        #[inline(always)]
        pub(super) fn table_product<const POOL: bool>(
            &self,
            choice: Routes,
            x: &FieldVec<F>,
            transpose: bool,
            shared: bool,
            strips: RowStrips,
        ) -> Option<FieldVec<F>> {
            let witness = self.log_witness()?;
            with_coordinates!(coordinates(witness)?, |codec| self
                .table_product_with::<POOL>(choice, x, transpose, shared, strips, codec))
        }

        /// The rows of a vector product on the pool. It takes the encoded `rhs` as
        /// a slice: a vector that a strip refers to stays in memory for the serial
        /// loop of the caller as well.
        #[inline(never)]
        fn table_strips(
            &self,
            plan: Plan,
            matrix: &MatrixLogs,
            rhs: &[u32],
            write: impl Fn(&mut F, u64) + Sync,
        ) -> FieldVec<F> {
            plan.rows(1, &self.values[0].zero_like(), |rows, out| {
                for ((cols, values), cell) in self.log_rows(matrix, rows).zip(out) {
                    write(cell, matrix.tables.row_sum(cols, values, rhs));
                }
            })
            .into()
        }

        fn table_product_with<const POOL: bool>(
            &self,
            choice: Routes,
            x: &FieldVec<F>,
            transpose: bool,
            shared: bool,
            strips: RowStrips,
            codec: impl PowerCoordinates<F>,
        ) -> Option<FieldVec<F>> {
            let permit = codec.permit(0, choice.table_budget)?;
            let strips = if POOL { strips } else { RowStrips::Serial };
            let plan = if transpose {
                None
            } else {
                strips
                    .plan_rows(&self.row_ptr, 1)
                    .filter(|p| p.shares_logs(x.as_slice().len(), 1))
            };
            let matrix = self.matrix_logs(&codec, &permit, plan.as_ref())?;
            let tables: &PackedPowers = &matrix.tables;
            let rhs = codec.logs(tables, x.as_slice(), shared, strips)?;
            if !transpose
                && !general_sparse_decode_forced()
                && (F::zero_hint().is_some()
                    || codec.presentation().layout() == CoordinateLayout::FixedPrimeQuotient)
            {
                // A static carrier degree makes the lanes constant.
                let lanes = PackedLanes::new(self.values[0].extension_degree());
                #[cfg(test)]
                MATVEC_COORDINATES.set(Some(MatvecCoordinates::Fixed));
                if let Some(plan) = plan {
                    let codec = &codec;
                    let write = move |cell: &mut F, sum| codec.write_fixed(cell, sum, lanes);
                    return Some(self.table_strips(plan, matrix, &rhs, write));
                }
                let decode = |sum| codec.fixed_element(sum, lanes);
                return Some(
                    self.log_rows(matrix, 0..self.rows)
                        .map(|(cols, values)| decode(tables.row_sum(cols, values, &rhs)))
                        .collect(),
                );
            }
            let unpack = |sum| codec.element(tables, sum, tables.lanes);
            if !transpose {
                #[cfg(test)]
                MATVEC_COORDINATES.set(Some(MatvecCoordinates::General));
                if let Some(plan) = plan {
                    let write = |cell: &mut F, sum| codec.write(cell, tables, sum, tables.lanes);
                    return Some(self.table_strips(plan, matrix, &rhs, write));
                }
                return Some(
                    self.log_rows(matrix, 0..self.rows)
                        .map(|(cols, values)| unpack(tables.row_sum(cols, values, &rhs)))
                        .collect(),
                );
            }
            let rows = self.log_rows(matrix, 0..self.rows);
            let mut sums = vec![0; self.cols];
            // A column receives at most one product per CSR row.
            let mut counts = if self.rows > tables.chunk {
                vec![0; self.cols]
            } else {
                Vec::new()
            };
            let powers = tables.powers();
            for ((cols, values), b) in rows.zip(rhs) {
                for (&col, &a) in cols.iter().zip(values) {
                    if let Some(count) = counts.get_mut(col) {
                        if *count == tables.chunk {
                            sums[col] = tables.reduce(sums[col]);
                            *count = 0;
                        }
                        *count += 1;
                    }
                    sums[col] += PackedPowers::product_in(powers, u32::from(a), b);
                }
            }
            Some(sums.into_iter().map(unpack).collect())
        }

        /// Whether the visited pairs reach the logs of the operands plus one
        /// decoded period. A prepared operand is free and one used twice is
        /// charged once. Logs an earlier product retained are charged too, so
        /// the route is independent of call history.
        fn matmul_pairs_amortise(&self, other: &Self, period: usize) -> bool {
            let charge = |m: &Self| if m.is_prepared() { 0 } else { m.values.len() };
            let other_cost = if std::ptr::eq(self, other) {
                0
            } else {
                charge(other)
            };
            let needed = charge(self)
                .saturating_add(other_cost)
                .saturating_add(period);
            let mut pairs = 0usize;
            for &k in &self.col_idx {
                pairs = pairs.saturating_add(other.row_ptr[k + 1] - other.row_ptr[k]);
                if pairs >= needed {
                    return true;
                }
            }
            false
        }

        fn pair_logs<'a>(
            &'a self,
            other: &'a Self,
            codec: &impl PowerCoordinates<F>,
            permit: &TablePermit,
        ) -> Option<(&'a MatrixLogs, &'a MatrixLogs)> {
            let left = self.matrix_logs(codec, permit, None)?;
            // The caller resolved both operands to the one policy of `permit`.
            let right =
                with_coordinates!(coordinates(other.values.first()?)?, |right_codec| other
                    .matrix_logs(&right_codec, permit, None))?;
            if !left.tables.encodes_like(&right.tables) {
                return None;
            }
            Some((left, right))
        }

        // A fitting power table supplies the polynomial products already
        // folded, leaving a single packed addition per pair.
        pub(super) fn packed_power_matmul(&self, other: &Self, budget: usize) -> Option<Self> {
            let witness = self.log_witness()?;
            with_coordinates!(coordinates(witness)?, |codec| self
                .packed_power_matmul_with(other, budget, codec))
        }

        fn packed_power_matmul_with(
            &self,
            other: &Self,
            budget: usize,
            codec: impl PowerCoordinates<F>,
        ) -> Option<Self> {
            let permit = codec.permit(0, budget)?;
            let q = codec.presentation().small_order()? as usize;
            if !self.matmul_pairs_amortise(other, q - 1) {
                return None;
            }
            let (left, right) = self.pair_logs(other, &codec, &permit)?;
            let chunk = left.tables.chunk;
            if self.row_ptr.windows(2).any(|r| r[1] - r[0] > chunk) {
                return None;
            }
            let lanes = PackedLanes::new(self.values[0].extension_degree());
            #[cfg(test)]
            MATMUL_PACKED.set(Some(PackedMatmulRoute::Powers));
            Some(self.matmul_rows(
                other,
                0..self.rows,
                PowerSums {
                    left: &left.values,
                    right: &right.values,
                    powers: left.tables.powers(),
                    sums: vec![0; other.cols],
                    lanes,
                    codec,
                },
            ))
        }

        pub(super) fn table_matmul(&self, other: &Self, choice: Routes) -> Option<Self> {
            // Heap-owning carriers would allocate on every cloned product.
            if choice.sparse_product == SparseProduct::Carrier || std::mem::needs_drop::<F>() {
                return None;
            }
            let witness = self.log_witness()?;
            other.values.first()?;
            with_coordinates!(coordinates(witness)?, |codec| self
                .table_matmul_with(other, codec, choice))
        }

        fn table_matmul_with(
            &self,
            other: &Self,
            codec: impl PowerCoordinates<F>,
            choice: Routes,
        ) -> Option<Self> {
            let q = codec.presentation().small_order()? as usize;
            let period = q - 1;
            // The decoded period shares the cap of the packed powers.
            let decoded = period.checked_mul(size_of::<F>())?;
            let permit = codec.permit(decoded, choice.table_budget)?;
            if choice.sparse_product != SparseProduct::Table
                && !self.matmul_pairs_amortise(other, period)
            {
                return None;
            }
            let (left, right) = self.pair_logs(other, &codec, &permit)?;
            let tables: &PackedPowers = &left.tables;
            #[cfg(test)]
            TableKind::DecodedPowers.record(|counts| counts.build += 1);
            let powers: Vec<F> =
                if codec.presentation().layout() == CoordinateLayout::FixedPrimeQuotient {
                    let lanes = PackedLanes::new(self.values[0].extension_degree());
                    (0..tables.period())
                        .map(|log| codec.fixed_element(tables.power(log), lanes))
                        .collect()
                } else {
                    (0..tables.period())
                        .map(|log| codec.element(tables, tables.power(log), tables.lanes))
                        .collect()
                };
            #[cfg(test)]
            MATMUL_TABLE.set(true);
            Some(self.matmul_with(
                other,
                PowerPairs {
                    a: &left.values,
                    b: &right.values,
                    powers: &powers,
                },
            ))
        }

        pub(super) fn table_matmat<const POOL: bool>(
            &self,
            choice: Routes,
            b: &FieldMatrix<F>,
            shared: bool,
            strips: RowStrips,
        ) -> Option<FieldMatrix<F>> {
            with_coordinates!(coordinates(self.log_witness()?)?, |codec| self
                .table_matmat_with::<POOL>(choice, b, shared, strips, codec))
        }

        // Outlined once per product to isolate the row loop’s register allocation.
        #[inline(never)]
        fn table_matmat_with<const POOL: bool>(
            &self,
            choice: Routes,
            b: &FieldMatrix<F>,
            shared: bool,
            strips: RowStrips,
            codec: impl PowerCoordinates<F>,
        ) -> Option<FieldMatrix<F>> {
            let permit = codec.permit(0, choice.table_budget)?;
            let strips = if POOL { strips } else { RowStrips::Serial };
            let width = b.cols();
            let plan = strips
                .plan_rows(&self.row_ptr, width)
                .filter(|p| p.shares_logs(b.as_data_slice().len(), width));
            let matrix = self.matrix_logs(&codec, &permit, plan.as_ref())?;
            let tables: &PackedPowers = &matrix.tables;
            let rhs = codec.logs(tables, b.as_data_slice(), shared, strips)?;
            let block = width.min(tables.column_block(choice.table_budget));
            #[cfg(test)]
            MATMAT_BLOCK.set(Some(block));
            let witness = &self.values[0];
            // A static carrier degree makes packed-lane extraction constant shifts.
            let lanes = PackedLanes::new(witness.extension_degree());
            if !general_sparse_decode_forced()
                && codec.presentation().layout() == CoordinateLayout::FixedPrimeQuotient
            {
                let codec = &codec;
                let element = move |sum| codec.fixed_element(sum, lanes);
                let write = move |cell: &mut F, sum| codec.write_fixed(cell, sum, lanes);
                #[cfg(test)]
                MATMAT_DECODER.set(Some(MatmatDecoder::Fixed));
                let decode = (element, write);
                return Some(self.table_matmat_with_decoder(
                    matrix,
                    &rhs,
                    (width, block),
                    plan,
                    decode,
                ));
            }
            #[cfg(test)]
            MATMAT_DECODER.set(Some(MatmatDecoder::General));
            let codec = &codec;
            let element = move |sum| codec.element(tables, sum, lanes);
            let write = move |cell: &mut F, sum| codec.write(cell, tables, sum, lanes);
            Some(self.table_matmat_with_decoder(
                matrix,
                &rhs,
                (width, block),
                plan,
                (element, write),
            ))
        }

        // Inlined so each decoder keeps the caller's constant lane shifts.
        #[inline(always)]
        fn table_matmat_with_decoder(
            &self,
            matrix: &MatrixLogs,
            rhs: &[u32],
            (width, block): (usize, usize),
            plan: Option<Plan>,
            (element, write): (impl Fn(u64) -> F, impl Fn(&mut F, u64) + Sync),
        ) -> FieldMatrix<F> {
            if let Some(plan) = plan {
                return self.table_matmat_strips(plan, matrix, rhs, (width, block), write);
            }
            let mut out = Vec::with_capacity(self.rows * width);
            self.table_blocks(matrix, rhs, (width, block), 0..self.rows, |sums| {
                out.extend(sums.iter_mut().map(|sum| element(std::mem::take(sum))));
            });
            FieldMatrix::from_raw_parts(self.rows, width, out.into())
        }

        #[inline(never)]
        fn table_matmat_strips(
            &self,
            plan: Plan,
            matrix: &MatrixLogs,
            rhs: &[u32],
            (width, block): (usize, usize),
            write: impl Fn(&mut F, u64) + Sync,
        ) -> FieldMatrix<F> {
            let out = plan.rows(width, &self.values[0].zero_like(), |rows, out| {
                let mut cells = out.iter_mut();
                self.table_blocks(matrix, rhs, (width, block), rows, |sums| {
                    for (sum, cell) in sums.iter_mut().zip(&mut cells) {
                        write(cell, std::mem::take(sum));
                    }
                });
            });
            FieldMatrix::from_raw_parts(self.rows, width, out.into())
        }

        /// Hands the packed sums of `rows` to `emit`, at most `block` of the
        /// `width` columns at a time. `emit` zeroes what it reads.
        #[inline(always)]
        fn table_blocks(
            &self,
            matrix: &MatrixLogs,
            rhs: &[u32],
            (width, block): (usize, usize),
            rows: Range<usize>,
            mut emit: impl FnMut(&mut [u64]),
        ) {
            let tables: &PackedPowers = &matrix.tables;
            let mut sums = vec![0; block];
            for (cols, logs) in self.log_rows(matrix, rows) {
                let mut start = 0;
                while start < width {
                    let sums = &mut sums[..block.min(width - start)];
                    if logs.len() <= tables.chunk {
                        tables.accumulate_block(sums, cols, logs, &rhs[start..], width);
                    } else {
                        tables.accumulate_long_block(sums, cols, logs, &rhs[start..], width);
                    }
                    start += sums.len();
                    emit(sums);
                }
            }
        }
    }

    #[cfg(test)]
    #[test]
    fn prime_fields_keep_native_products() {
        use crate::gfp::Fp;
        let matrix = SpFieldMatrix::<Fp<3>>::identity(2);
        assert!(Fp::<3>::zero().presentation_coordinates().is_some());
        assert!(matrix
            .table_product::<false>(
                Routes::AUTOMATIC,
                &FieldVec::from(vec![Fp::<3>::one(); 2]),
                false,
                false,
                RowStrips::Serial
            )
            .is_none());
    }

    #[cfg(all(test, feature = "parallel", not(verify_lean)))]
    #[test]
    fn row_strip_logs_match_serial_including_foreign_entries() {
        use crate::field::FieldPoly;
        use crate::gfp::Fp;
        use crate::gfpn::QuotientField;

        let field = |constant| {
            let modulus = [constant, 2, 0, 0, 0, 1].map(Fp::<3>::new);
            QuotientField::new(Fp::zero(), FieldPoly::new(modulus.to_vec())).unwrap()
        };
        let (home, foreign) = (field(1), field(2));
        let witness = home.indeterminate();
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(4)
            .build()
            .unwrap();
        pool.install(|| {
            with_coordinates!(coordinates(&witness).unwrap(), |codec| {
                let permit = codec.permit(0, 0).unwrap();
                let check = |weights: &[usize], bad: Option<usize>| {
                    let entries = weights
                        .iter()
                        .enumerate()
                        .flat_map(|(r, &n)| (0..n).map(move |c| (r, c)));
                    let entries = entries.enumerate().map(|(i, (r, c))| {
                        let f = if Some(i) == bad { &foreign } else { &home };
                        let v = f.element(vec![Fp::new(i as u64), Fp::one()]).unwrap();
                        (r, c, v)
                    });
                    let cols = weights.iter().copied().max().unwrap_or(0);
                    let a = SpFieldMatrix::from_coo(weights.len(), cols, entries);
                    let plan = RowStrips::Rayon.plan_rows(&a.row_ptr, 1);
                    if bad.is_some() {
                        assert!(plan.is_some());
                    }
                    for split in [None, plan.as_ref()] {
                        let m = a.clone();
                        crate::field::resources::take_table_observations();
                        let logs = m.matrix_logs(&codec, &permit, split);
                        let counts = crate::field::resources::take_table_observations();
                        assert_eq!(
                            counts[TableKind::MatrixLogs].build,
                            usize::from(bad.is_none())
                        );
                        assert_eq!(logs.is_none(), bad.is_some());
                        assert_eq!(m.cached_logs().map(Option::is_none), Some(bad.is_some()));
                        if let Some(logs) = logs {
                            assert_eq!(logs.values.capacity(), m.nnz());
                            let expected: Vec<_> = m
                                .values
                                .iter()
                                .map(|v| codec.log(&logs.tables, v).unwrap() as u16)
                                .collect();
                            assert_eq!(logs.values, expected);
                        }
                    }
                };
                for weights in [
                    vec![],
                    vec![0; 65],
                    vec![65],
                    vec![0, 0, 65, 0],
                    vec![1, 0, 63, 2, 0, 64, 0, 65, 1],
                ] {
                    check(&weights, None);
                }
                // Four equal strips of sixteen entries.
                for bad in [1, 33, 63] {
                    check(&[4; 16], Some(bad));
                }
            });
        });
    }

    #[cfg(test)]
    #[test]
    fn public_products_prepare_the_csr_logs() {
        use crate::gfpn::quotient::Gf9;
        let matrix = SpFieldMatrix::<Gf9>::identity(2);
        let x = FieldVec::from(vec![Gf9::one(); 2]);
        let b = FieldMatrix::from_rows(vec![x.clone(); 2]);
        assert_eq!(matrix.matmat(&b), b);
        let logs = matrix
            .cached_logs()
            .and_then(Option::as_ref)
            .expect("matmat prepares the CSR logs");
        let block = logs.tables.column_block(0);
        let mut wide = FieldMatrix::new(2, block + 1, Gf9::one());
        wide.set(1, block, Gf9::zero());
        assert_eq!(matrix.matmat(&wide), wide);
        assert_eq!(matrix.matvec(&x), x);
        assert!(matrix.cached_logs().is_some_and(Option::is_some));
        assert_eq!(matrix.matvec_transpose(&x), x);
    }

    #[cfg(test)]
    mod matvec_routes {
        use super::*;
        use crate::gfp::Fp;
        use crate::gfpn::quotient::{
            ConstGf125, ConstGf81, ConstQuotient, ConstQuotientConfig, Gf9,
        };
        use crate::reference::{Routes, SparseProduct};
        use crate::tuning::{self, CoreSelectors, CoreTuning};
        use MatmatDecoder::{Fixed as FixedMatmat, General as GeneralMatmat};
        use MatvecCoordinates::{Fixed, General};

        mod support {
            use crate as gf2_core;
            include!("../../tests/support/core_tuning.rs");
        }

        /// Every table that fits memory, whatever the host's private cache.
        const LARGE: Routes = Routes::AUTOMATIC.with_table_budget(Some(usize::MAX));

        fn assert_route<F: FiniteField>(
            routes: Routes,
            one: F,
            coordinates: Option<MatvecCoordinates>,
        ) {
            let matrix = SpFieldMatrix::from_coo(2, 2, [(0, 0, one.clone())]);
            let x = FieldVec::from(vec![one.clone(), one.clone()]);
            let expected = FieldVec::from(vec![one.clone(), one.zero_like()]);
            assert_eq!(routes.on(&matrix).matvec(&x), expected);
            assert_eq!(MATVEC_COORDINATES.take(), coordinates);
            assert_eq!(routes.on(&matrix).matvec_transpose(&x), expected);
            assert_eq!(MATVEC_COORDINATES.take(), None);
        }

        fn matmul_bytes<F>(q: usize) -> usize {
            PackedPowers::bytes(q) + (q - 1) * size_of::<F>()
        }

        fn table_taken<F: FiniteField>(
            routes: Routes,
            a: &SpFieldMatrix<F>,
            b: &SpFieldMatrix<F>,
        ) -> bool {
            MATMUL_TABLE.take();
            MATMUL_PACKED.take();
            let product = routes.on(a).matmul(b);
            assert_eq!(MATMUL_PACKED.take(), None);
            assert_eq!(product, a.matmul_generic(b));
            MATMUL_TABLE.take()
        }

        fn packed_taken<F: FiniteField>(
            routes: Routes,
            a: &SpFieldMatrix<F>,
            b: &SpFieldMatrix<F>,
        ) -> Option<PackedMatmulRoute> {
            MATMUL_PACKED.take();
            assert_eq!(routes.on(a).matmul(b), a.matmul_generic(b));
            MATMUL_PACKED.take()
        }

        fn assert_convolution<const D: usize, C: ConstQuotientConfig<D>>(
            overlap: usize,
            expected: bool,
        ) {
            let x = ConstQuotient::<D, C>::one();
            let a = SpFieldMatrix::from_coo(1, overlap, (0..overlap).map(|k| (0, k, x)));
            let b = SpFieldMatrix::from_coo(overlap, 1, (0..overlap).map(|k| (k, 0, x)));
            assert_eq!(
                packed_taken(LARGE, &a, &b),
                expected.then_some(PackedMatmulRoute::Convolution),
                "characteristic {:?}, modulus {:?}, overlap {overlap}",
                x.characteristic(),
                C::MODULUS,
            );
        }

        /// `rows × 1` ones times a `1 × 2` row: `2·rows` pairs against
        /// `rows + 2` cold logs.
        fn column_times_row<F: FiniteField>(one: &F, rows: usize) -> [SpFieldMatrix<F>; 2] {
            [
                SpFieldMatrix::from_coo(rows, 1, (0..rows).map(|r| (r, 0, one.clone()))),
                SpFieldMatrix::from_coo(1, 2, [(0, 0, one.clone()), (0, 1, one.clone())]),
            ]
        }

        /// The issue's GF(243) presentation, x⁵ + 2x + 1 over GF(3).
        struct Gf243;
        impl ConstQuotientConfig<5> for Gf243 {
            type BaseField = Fp<3>;
            const MODULUS: [Fp<3>; 5] =
                [Fp::new(1), Fp::new(2), Fp::new(0), Fp::new(0), Fp::new(0)];
        }

        /// GF(2⁸) as x⁸ + x⁴ + x³ + x² + 1 over GF(2).
        struct Binary8;
        impl ConstQuotientConfig<8> for Binary8 {
            type BaseField = Fp<2>;
            const MODULUS: [Fp<2>; 8] = [
                Fp::new(1),
                Fp::new(0),
                Fp::new(1),
                Fp::new(1),
                Fp::new(1),
                Fp::new(0),
                Fp::new(0),
                Fp::new(0),
            ];
        }

        /// Table route of the prime-base quotients at `rows` rows of
        /// [`column_times_row`].
        fn quotient_routes(routes: Routes, rows: usize) -> [bool; 2] {
            let [a, b] = column_times_row(&ConstQuotient::<5, Gf243>::one(), rows);
            let gf243 = table_taken(routes, &a, &b);
            let [a, b] = column_times_row(&ConstQuotient::<8, Binary8>::one(), rows);
            [gf243, table_taken(routes, &a, &b)]
        }

        fn mixed_fixture<F: FiniteField>(generator: &F) -> [SpFieldMatrix<F>; 2] {
            // High powers wrap the log sum; opposite signs cancel a collision.
            let power = |e: usize| (0..e).fold(generator.one_like(), |acc, _| acc * generator);
            let a = SpFieldMatrix::from_coo(
                5,
                4,
                [
                    (0, 0, power(3)),
                    (0, 1, power(11)),
                    (0, 3, -power(11)),
                    (1, 2, power(123)),
                    (3, 0, power(122)),
                    (3, 3, power(7)),
                    (4, 3, generator.one_like()),
                ],
            );
            let b = SpFieldMatrix::from_coo(
                4,
                6,
                [
                    (0, 5, power(2)),
                    (0, 0, power(123)),
                    (1, 1, power(9)),
                    (1, 4, power(100)),
                    (2, 2, power(1)),
                    (3, 1, power(9)),
                    (3, 4, power(100)),
                    (3, 0, power(50)),
                ],
            );
            [a, b]
        }

        fn assert_matmat_route<F: FiniteField>(
            routes: Routes,
            one: F,
            decoder: Option<MatmatDecoder>,
        ) {
            let matrix = SpFieldMatrix::from_coo(2, 2, [(0, 0, one.clone())]);
            let rhs = FieldMatrix::new(2, 2, one.clone());
            let mut expected = FieldMatrix::new(2, 2, one.zero_like());
            expected.set(0, 0, one.clone());
            expected.set(0, 1, one.clone());
            assert_eq!(routes.on(&matrix).matmat(&rhs), expected);
            assert_eq!(MATMAT_DECODER.take(), decoder);
        }

        #[test]
        fn column_blocks_keep_sums_beside_the_table() {
            const L1D: usize = 48 << 10;
            const L2: usize = 1 << 20;
            let block = |table, budget| column_block(table, budget, L2, L1D);
            let columns = |bytes: usize| (bytes / 12).max(1);
            // Structural blocks share the private cache with the table.
            assert_eq!(block(0, 0), columns(L1D));
            for (rest, bytes) in [(L1D + 1, L1D), (L1D, L1D), (L1D - 12, L1D - 12), (0, 0)] {
                assert_eq!(block(L2 - rest, 0), columns(bytes), "{rest} bytes left");
            }
            // Up to the private cache the default block equals that of an
            // explicit L2 budget. Above it, a cap would leave one column.
            for (l2, l1d) in [(256 << 10, 32 << 10), (512 << 10, 32 << 10), (L2, L1D)] {
                for table in (0..=l2)
                    .step_by(997)
                    .chain([l2 - l1d - 1, l2 - l1d, l2 - 1, l2])
                {
                    let capped = columns(l2.saturating_sub(table).min(l1d));
                    assert_eq!(column_block(table, 0, l2, l1d), capped, "{table} of {l2}");
                    assert_eq!(column_block(table, l2, l2, l1d), capped, "{table} of {l2}");
                }
                assert_eq!(column_block(l2 + 1, 0, l2, l1d), columns(l1d));
                assert_eq!(column_block(l2 + 1, l2, l2, l1d), 1);
            }
            // Only Prepare admits a table above L2 under structural admission.
            assert_eq!(block(L2 + 1, 0), columns(L1D));
            // An explicit budget bounds the block, as an explicit L2 does.
            for (table, budget, bytes) in [
                (100, 1, 0),
                (100, 1300, 1200),
                (100, usize::MAX, L1D),
                (L2, L2, 0),
                (L2 - 24, L2, 24),
            ] {
                assert_eq!(block(table, budget), columns(bytes), "{table}, {budget}");
            }
        }

        #[test]
        fn automatic_product_preserves_packed_routes() {
            for (rows, expected) in [
                (1, PackedMatmulRoute::Convolution),
                (126, PackedMatmulRoute::Powers),
            ] {
                let [a, b] = column_times_row(&ConstGf125::one(), rows);
                assert_eq!(packed_taken(Routes::AUTOMATIC, &a, &b), Some(expected));
                let [a, b] = column_times_row(&ConstGf125::one(), rows);
                assert_eq!(Routes::AUTOMATIC.on(&a).matmul(&b), a.matmul_generic(&b));
                assert_eq!(MATMUL_PACKED.take(), Some(expected));
            }
        }

        support::fresh_tuning_test!(
            forward_matvec_fixed_coordinates,
            {
                assert_route(LARGE, ConstGf125::one(), Some(Fixed));
                assert_route(LARGE, ConstGf81::one(), Some(Fixed));
                assert_route(LARGE, Gf9::one(), Some(Fixed));
                assert_route(LARGE, Fp::<3>::one(), None);
                let binary = crate::gf2m::Gf2mField::gf256();
                assert_route(LARGE, binary.one(), None);
                assert_matmat_route(LARGE, binary.one(), None);
                assert_route(LARGE, Fp::<7>::one(), None);
                assert_matmat_route(LARGE, ConstGf125::one(), Some(FixedMatmat));
                assert_matmat_route(LARGE, ConstGf81::one(), Some(GeneralMatmat));

                let runtime = ConstGf125::runtime_field().unwrap();
                let one = runtime.element(vec![Fp::one()]).unwrap();
                assert_route(LARGE, one.clone(), Some(General));
                assert_matmat_route(LARGE, one, Some(GeneralMatmat));

                struct Linear;
                impl ConstQuotientConfig<1> for Linear {
                    type BaseField = Fp<3>;
                    const MODULUS: [Fp<3>; 1] = [Fp::new(1)];
                }
                let one = ConstQuotient::<1, Linear>::one();
                assert!(!one
                    .presentation_coordinates()
                    .unwrap()
                    .admits_packed_powers());
                assert_route(LARGE, one, None);

                // 2 is a noncube modulo 67, so x³ − 2 is irreducible.
                struct AboveTableLimit;
                impl ConstQuotientConfig<3> for AboveTableLimit {
                    type BaseField = Fp<67>;
                    const MODULUS: [Fp<67>; 3] = [Fp::new(65), Fp::new(0), Fp::new(0)];
                }
                let one = ConstQuotient::<3, AboveTableLimit>::one();
                assert!(!one
                    .presentation_coordinates()
                    .unwrap()
                    .admits_packed_powers());
                assert_route(LARGE, one, None);
            },
            forward_table_decoders_can_be_forced_general,
            {
                let one = ConstGf125::one();
                let z = ConstGf125::indeterminate();
                let matrix = SpFieldMatrix::from_coo(2, 2, [(0, 0, z), (0, 1, one)]);
                let x = FieldVec::from(vec![z, one]);
                let b = FieldMatrix::from_rows(vec![x.clone(), vec![one, z].into()]);
                let products = || (LARGE.on(&matrix).matvec(&x), LARGE.on(&matrix).matmat(&b));
                let fixed = products();
                assert_eq!(
                    (MATVEC_COORDINATES.take(), MATMAT_DECODER.take()),
                    (Some(Fixed), Some(FixedMatmat))
                );
                force_general_sparse_decode(true);
                assert_eq!(products(), fixed);
                assert_eq!(
                    (MATVEC_COORDINATES.take(), MATMAT_DECODER.take()),
                    (Some(General), Some(GeneralMatmat))
                );
            },
            forward_matvec_without_tables,
            {
                let routes = Routes::AUTOMATIC.with_table_budget(Some(1));
                assert_route(routes, ConstGf125::one(), None);
                assert_matmat_route(routes, ConstGf125::one(), None);
            },
            matmul_conservative,
            {
                tuning::install(support::prepared_core(CoreTuning::from_selectors(
                    CoreSelectors::CONSERVATIVE,
                )))
                .unwrap();
                automatic_product_preserves_packed_routes();
            },
            matmul_forced_table,
            {
                let routes = LARGE.with_sparse_product(SparseProduct::Table);
                assert_eq!(quotient_routes(routes, 1), [true, true]);
                let x = ConstGf125::new([Fp::new(0), Fp::new(1), Fp::new(0)]);
                let [a, b] = mixed_fixture(&x);
                assert!(table_taken(routes, &a, &b));
                assert!(table_taken(routes, &a, &b), "warm logs");
                assert!(table_taken(
                    routes,
                    &routes.on(&b).matmul(&b.transpose().to_sparse()),
                    &a.transpose().to_sparse()
                ));
                assert!(
                    table_taken(
                        routes,
                        &routes.on(&a).matmul(&b),
                        &b.transpose().to_sparse()
                    ),
                    "product as operand"
                );
                let [a, b] = column_times_row(&ConstGf125::one(), 1);
                assert!(table_taken(routes, &a, &b), "below the reuse threshold");
                assert!(table_taken(routes, &b.transpose().to_sparse(), &b));
                assert!(table_taken(routes, &a, &a.transpose().to_sparse()));
                let y = Gf9::new(Fp::new(1), Fp::new(1));
                let [a, b] = column_times_row(&y, 3);
                assert!(table_taken(routes, &a, &b));
                let one = ConstGf125::one();
                let square = SpFieldMatrix::from_coo(1, 1, [(0, 0, one)]);
                assert!(table_taken(routes, &square, &square), "aliased logs");
                let field = ConstGf125::runtime_field().unwrap();
                let [a, b] = column_times_row(&field.element(vec![Fp::one()]).unwrap(), 1);
                assert!(!table_taken(routes, &a, &b), "heap-owning carrier");
                assert!(a.cached_logs().is_none());

                // Drop-free carriers have a fixed field. Supply the logs of the
                // same singleton in a different field to exercise incompatibility.
                let foreign = SpFieldMatrix::from_coo(1, 1, [(0, 0, Gf9::one())]);
                assert!(table_taken(routes, &foreign, &foreign));
                let mut rhs = square.clone();
                rhs.products = foreign.products;
                assert!(!table_taken(routes, &square, &rhs));
                let [a, b] = column_times_row(&Fp::<3>::one(), 200);
                assert!(!table_taken(routes, &a, &b));
                let empty = SpFieldMatrix::<ConstGf125>::zeros(2, 2);
                let [a, _] = column_times_row(&ConstGf125::one(), 2);
                assert!(!table_taken(routes, &a.transpose().to_sparse(), &empty));
                assert!(!table_taken(routes, &empty, &empty));
            },
            matmul_table_budget_cutoff,
            {
                let bytes = matmul_bytes::<ConstGf125>(125);
                let routes = Routes::AUTOMATIC
                    .with_sparse_product(SparseProduct::Table)
                    .with_table_budget(Some(bytes));
                let [a, b] = column_times_row(&ConstGf125::one(), 1);
                assert!(table_taken(routes, &a, &b));
            },
            matmul_table_budget_below_cutoff,
            {
                let bytes = matmul_bytes::<ConstGf125>(125);
                let routes = Routes::AUTOMATIC
                    .with_sparse_product(SparseProduct::Table)
                    .with_table_budget(Some(bytes - 1));
                let [a, b] = column_times_row(&ConstGf125::one(), 1);
                // Warm CSR logs do not bypass the combined footprint.
                let x = FieldVec::from(vec![ConstGf125::one()]);
                assert_eq!(LARGE.on(&a).matvec(&x).len(), 1);
                assert!(a.cached_logs().is_some_and(Option::is_some));
                assert!(!table_taken(routes, &a, &b));
            },
            matmul_auto_prefers_bounded_odd_digits,
            {
                let [a, b] = column_times_row(&ConstQuotient::<5, Gf243>::one(), 257);
                assert_eq!(packed_taken(LARGE, &a, &b), Some(PackedMatmulRoute::Powers));
                assert!(a.cached_logs().is_some_and(Option::is_some));
                assert!(b.cached_logs().is_some_and(Option::is_some));
            },
            matmul_auto_convolution_bounds,
            {
                struct Gaussian<const P: u64>;
                impl<const P: u64> ConstQuotientConfig<2> for Gaussian<P> {
                    type BaseField = Fp<P>;
                    const MODULUS: [Fp<P>; 2] = [Fp::new(1), Fp::new(0)];
                }
                struct Octic;
                impl ConstQuotientConfig<8> for Octic {
                    type BaseField = Fp<7>;
                    const MODULUS: [Fp<7>; 8] = {
                        let mut coefficients = [Fp::new(0); 8];
                        coefficients[0] = Fp::new(3);
                        coefficients[1] = Fp::new(1);
                        coefficients
                    };
                }
                struct Gf343;
                impl ConstQuotientConfig<3> for Gf343 {
                    type BaseField = Fp<7>;
                    const MODULUS: [Fp<7>; 3] = [Fp::new(4), Fp::new(0), Fp::new(6)];
                }
                assert_convolution::<2, Gaussian<32719>>(4, true);
                assert_convolution::<8, Octic>(11, true);
                assert_convolution::<3, Gf343>(11, true);
                assert_convolution::<2, Gaussian<32719>>(5, false);
                assert_convolution::<2, Gaussian<65539>>(2, false);
            },
            matmul_auto_tries_powers_after_convolution_capacity,
            {
                struct Gf251Squared;
                impl ConstQuotientConfig<2> for Gf251Squared {
                    type BaseField = Fp<251>;
                    const MODULUS: [Fp<251>; 2] = [Fp::new(126); 2];
                }
                // x² − 125x − 125 has nonsquare discriminant 61 in Fp<251>.
                let x = ConstQuotient::<2, Gf251Squared>::new([Fp::new(125); 2]);
                let fold_bound = (2 + 125) * 125 * 125;
                let overlap = i32::MAX as usize / fold_bound + 1;
                let a = SpFieldMatrix::from_coo(
                    301,
                    overlap,
                    (0..overlap)
                        .map(|k| (0, k, x))
                        .chain((1..=300).map(|r| (r, 0, x))),
                );
                // Row zero exceeds the convolution capacity at column zero.
                // The other rows visit 300 × 251 pairs, covering cold logs and the period.
                let b = SpFieldMatrix::from_coo(
                    overlap,
                    251,
                    (0..overlap)
                        .map(|k| (k, 0, x))
                        .chain((1..251).map(|c| (0, c, x))),
                );
                assert_eq!(packed_taken(LARGE, &a, &b), Some(PackedMatmulRoute::Powers));
            },
            matmul_auto_amortisation,
            {
                let routes = LARGE.with_sparse_product(SparseProduct::Unpacked);
                // Periods 242 and 255 first amortise at 244 and 257 rows.
                assert_eq!(quotient_routes(routes, 243), [false, false]);
                assert_eq!(quotient_routes(routes, 244), [true, false]);
                assert_eq!(quotient_routes(routes, 257), [true, true]);
                let one = ConstGf125::one();
                // 2·rows ≥ rows + 2 + 124 first holds at 126 rows.
                let [a, b] = column_times_row(&one, 125);
                assert!(!table_taken(routes, &a, &b));
                let [a, b] = column_times_row(&one, 126);
                assert!(table_taken(routes, &a, &b));
                // Prepared operands only charge the period: 2·62 = 124 pairs.
                // Logs retained by earlier products change no route.
                for (rows, prepared) in [(62, true), (61, false)] {
                    let [mut a, mut b] = column_times_row(&one, rows);
                    assert!(!table_taken(routes, &a, &b), "cold logs");
                    let _ = (
                        a.table_product::<false>(
                            LARGE,
                            &FieldVec::from(vec![one]),
                            false,
                            false,
                            RowStrips::Serial,
                        ),
                        b.table_product::<false>(
                            LARGE,
                            &FieldVec::from(vec![one, one]),
                            false,
                            false,
                            RowStrips::Serial,
                        ),
                    );
                    assert!([&a, &b].iter().all(|m| m.cached_logs().is_some()));
                    assert!(!table_taken(routes, &a, &b), "warm logs");
                    a.prepare_resources();
                    b.prepare_resources();
                    assert_eq!(table_taken(routes, &a, &b), prepared);
                }
                // A full first row and column: 2n − 1 logs and n² + n − 1 pairs.
                // Charged once, n² − n ≥ 124 first holds at n = 12; charged
                // twice, n = 12 would need 170 pairs against 155.
                let arrow = |n: usize| {
                    SpFieldMatrix::from_coo(
                        n,
                        n,
                        (0..n)
                            .map(|r| (r, 0, one))
                            .chain((1..n).map(|c| (0, c, one))),
                    )
                };
                let a = arrow(12);
                assert!(!table_taken(routes, &a, &a.clone()));
                assert!(table_taken(routes, &a, &a));
                let a = arrow(11);
                assert!(!table_taken(routes, &a, &a));
            },
            matmul_generic_route,
            {
                let routes = LARGE.with_sparse_product(SparseProduct::Carrier);
                assert_eq!(quotient_routes(routes, 1000), [false, false]);
                let [a, b] = column_times_row(&ConstGf125::one(), 1000);
                assert!(!table_taken(routes, &a, &b));
                assert!(a.cached_logs().is_none());
            }
        );
    }
}

impl<F: FiniteField> SpFieldMatrix<F> {
    /// Creates a structurally empty `rows × cols` sparse matrix (no stored
    /// non-zeros).
    ///
    /// # Complexity
    ///
    /// O(rows) — only the `row_ptr` array is allocated.
    ///
    /// # Panics
    ///
    /// Panics if `rows + 1` overflows `usize`.
    pub fn zeros(rows: usize, cols: usize) -> Self {
        let offsets = rows
            .checked_add(1)
            .expect("SpFieldMatrix::zeros: rows + 1 overflows usize");
        Self {
            prepared: false,
            one_handle: Default::default(),
            products: Default::default(),
            rows,
            cols,
            row_ptr: vec![0; offsets],
            col_idx: Vec::new(),
            values: Vec::new(),
        }
    }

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

    /// Returns the number of stored non-zero entries.
    #[inline]
    pub fn nnz(&self) -> usize {
        self.values.len()
    }

    /// Returns the value stored at `(row, col)`, or `F::zero()` if the entry
    /// is structurally absent.
    ///
    /// # Panics
    ///
    /// Panics if `row >= self.rows()` or `col >= self.cols()`. Also panics
    /// if the stored `F` is a runtime-context field with no zero witness and
    /// the queried cell is structurally zero — callers on such fields should
    /// keep at least one non-zero in the matrix or use [`ConstField`].
    ///
    /// # Complexity
    ///
    /// `O(log k)` where `k` is the number of non-zeros in the target row,
    /// via binary search on the sorted column-index slice.
    pub fn get(&self, row: usize, col: usize) -> F {
        assert!(
            row < self.rows,
            "SpFieldMatrix::get: row {row} out of bounds (rows={})",
            self.rows
        );
        assert!(
            col < self.cols,
            "SpFieldMatrix::get: col {col} out of bounds (cols={})",
            self.cols
        );
        let start = self.row_ptr[row];
        let end = self.row_ptr[row + 1];
        let slice = &self.col_idx[start..end];
        match slice.binary_search(&col) {
            Ok(off) => self.values[start + off].clone(),
            Err(_) => zero_witness(&self.values),
        }
    }

    /// Iterates over the non-zero entries of `row` as `(col, &value)` pairs,
    /// sorted by `col`.
    ///
    /// # Panics
    ///
    /// Panics if `row >= self.rows()`.
    ///
    /// # Complexity
    ///
    /// O(nnz_in_row).
    pub fn row_iter(&self, row: usize) -> impl ExactSizeIterator<Item = (usize, &F)> + '_ {
        assert!(
            row < self.rows,
            "SpFieldMatrix::row_iter: row {row} out of bounds (rows={})",
            self.rows
        );
        let start = self.row_ptr[row];
        let end = self.row_ptr[row + 1];
        self.col_idx[start..end]
            .iter()
            .copied()
            .zip(self.values[start..end].iter())
    }

    /// Returns `(row_ptr, col_idx, values)` as borrowed slices; `row_ptr`
    /// has length `rows + 1`.
    #[inline]
    pub fn as_raw_parts(&self) -> (&[usize], &[usize], &[F]) {
        (&self.row_ptr, &self.col_idx, &self.values)
    }

    /// Builds a CSR matrix from COO entries `(row, col, value)` in any order,
    /// canonicalising the result: duplicate `(row, col)` pairs are **summed**
    /// (field arithmetic), entries that are or sum to zero are dropped, and
    /// column indices are sorted ascending within each row.
    ///
    /// Use [`Self::from_csr`] for canonical CSR arrays.
    /// Elements the algorithm does not read are not validated.
    ///
    /// # Panics
    ///
    /// Panics on out-of-bounds indices.
    ///
    /// # Complexity
    ///
    /// O(nnz log(nnz/rows)) from the per-row sort, plus O(nnz) for the
    /// duplicate-merge and zero-drop pass.
    pub fn from_coo<I>(rows: usize, cols: usize, entries: I) -> Self
    where
        I: IntoIterator<Item = (usize, usize, F)>,
    {
        let mut per_row: Vec<Vec<(usize, F)>> = (0..rows).map(|_| Vec::new()).collect();
        for (r, c, v) in entries {
            assert!(
                r < rows,
                "SpFieldMatrix::from_coo: row {r} out of bounds (rows={rows})"
            );
            assert!(
                c < cols,
                "SpFieldMatrix::from_coo: col {c} out of bounds (cols={cols})"
            );
            per_row[r].push((c, v));
        }

        let mut row_ptr = Vec::with_capacity(rows + 1);
        let mut col_idx: Vec<usize> = Vec::new();
        let mut values: Vec<F> = Vec::new();
        row_ptr.push(0);

        for bucket in &mut per_row {
            bucket.sort_by_key(|&(c, _)| c);
            // Over prime fields, indexing the entries costs less than consuming the bucket.
            if F::zero_hint().is_some() {
                let mut i = 0;
                while i < bucket.len() {
                    let c = bucket[i].0;
                    let mut sum = bucket[i].1.clone();
                    i += 1;
                    while i < bucket.len() && bucket[i].0 == c {
                        sum += &bucket[i].1;
                        i += 1;
                    }
                    if !sum.is_zero() {
                        col_idx.push(c);
                        values.push(sum);
                    }
                }
                row_ptr.push(values.len());
                continue;
            }
            // A clone of a runtime element counts a reference; a move does not.
            let mut entries = std::mem::take(bucket).into_iter();
            while let Some((c, mut sum)) = entries.next() {
                while entries.as_slice().first().is_some_and(|next| next.0 == c) {
                    sum += &entries.next().expect("a peeked entry").1;
                }
                if !sum.is_zero() {
                    col_idx.push(c);
                    values.push(sum);
                }
            }
            row_ptr.push(values.len());
        }

        Self {
            prepared: false,
            one_handle: Default::default(),
            products: Default::default(),
            rows,
            cols,
            row_ptr,
            col_idx,
            values,
        }
    }

    /// Builds a matrix using the supplied CSR arrays as storage, the inverse
    /// of [`Self::as_raw_parts`]. Use [`Self::from_coo`] for unordered entries.
    /// Construction does not check whether values belong to different runtime fields.
    ///
    /// # Panics
    ///
    /// Panics unless `row_ptr` has length `rows + 1` (which must fit in `usize`),
    /// starts at zero, is nondecreasing, and ends at `nnz`. The `col_idx` and
    /// `values` arrays must both have length `nnz`. Within each row, columns must
    /// be strictly ascending and less than `cols`, and values must be nonzero.
    ///
    /// # Complexity
    ///
    /// O(rows + nnz) comparisons.
    pub fn from_csr(
        rows: usize,
        cols: usize,
        row_ptr: Vec<usize>,
        col_idx: Vec<usize>,
        values: Vec<F>,
    ) -> Self {
        let offsets = rows
            .checked_add(1)
            .expect("SpFieldMatrix::from_csr: rows + 1 overflows usize");
        assert!(
            row_ptr.len() == offsets,
            "SpFieldMatrix::from_csr: row_ptr length must equal rows + 1"
        );
        assert!(
            row_ptr[0] == 0,
            "SpFieldMatrix::from_csr: row_ptr must start at 0"
        );
        let nnz = values.len();
        assert!(
            col_idx.len() == nnz,
            "SpFieldMatrix::from_csr: col_idx and values lengths differ"
        );
        assert!(
            row_ptr[rows] == nnz,
            "SpFieldMatrix::from_csr: row_ptr must end at nnz"
        );

        for (row, bounds) in row_ptr.windows(2).enumerate() {
            let start = bounds[0];
            let end = bounds[1];
            assert!(
                start <= end,
                "SpFieldMatrix::from_csr: row_ptr decreases at row {row}"
            );
            assert!(
                end <= nnz,
                "SpFieldMatrix::from_csr: row_ptr exceeds nnz at row {row}"
            );
            let mut min_col = 0;
            for (&col, value) in col_idx[start..end].iter().zip(&values[start..end]) {
                assert!(
                    col < cols,
                    "SpFieldMatrix::from_csr: col {col} out of bounds (cols={cols})"
                );
                assert!(
                    col >= min_col,
                    "SpFieldMatrix::from_csr: columns must be strictly ascending in row {row}"
                );
                assert!(
                    !value.is_zero(),
                    "SpFieldMatrix::from_csr: stored zero at ({row}, {col})"
                );
                min_col = col + 1;
            }
        }

        Self {
            prepared: false,
            one_handle: Default::default(),
            products: Default::default(),
            rows,
            cols,
            row_ptr,
            col_idx,
            values,
        }
    }

    /// Builds a sparse matrix by scanning a dense [`FieldMatrix<F>`] and
    /// recording non-zero cells in row-major order.
    ///
    /// Elements the algorithm does not read are not validated.
    ///
    /// # Complexity
    ///
    /// O(rows · cols) scalar comparisons; allocates exactly `nnz`
    /// `(col_idx, value)` pairs.
    pub fn from_dense(m: &FieldMatrix<F>) -> Self {
        let rows = m.rows();
        let cols = m.cols();
        let mut row_ptr = Vec::with_capacity(rows + 1);
        let mut col_idx: Vec<usize> = Vec::new();
        let mut values: Vec<F> = Vec::new();
        row_ptr.push(0);
        for r in 0..rows {
            for c in 0..cols {
                let v = m.get(r, c);
                if !v.is_zero() {
                    col_idx.push(c);
                    values.push(v);
                }
            }
            row_ptr.push(values.len());
        }
        Self {
            prepared: false,
            one_handle: Default::default(),
            products: Default::default(),
            rows,
            cols,
            row_ptr,
            col_idx,
            values,
        }
    }

    /// Materialises a dense [`FieldMatrix<F>`].
    ///
    /// # Panics
    ///
    /// Panics on a non-empty shape with no stored entries when `F` provides
    /// no [`FiniteField::zero_hint`] witness.
    ///
    /// # Complexity
    ///
    /// O(rows · cols) — the dense back-buffer is zero-filled and then the
    /// `nnz` stored entries are scattered into place.
    pub fn to_dense(&self) -> FieldMatrix<F> {
        if self.rows == 0 || self.cols == 0 {
            return FieldMatrix::<F>::from_raw_parts(self.rows, self.cols, FieldVec::new());
        }
        let zero = zero_witness(&self.values);
        let mut out = FieldMatrix::<F>::from_raw_parts(
            self.rows,
            self.cols,
            FieldVec::zeros_from(self.rows * self.cols, &zero),
        );
        for r in 0..self.rows {
            let start = self.row_ptr[r];
            let end = self.row_ptr[r + 1];
            for k in start..end {
                out.set(r, self.col_idx[k], self.values[k].clone());
            }
        }
        out
    }

    /// Converts this CSR matrix to a [`SpFieldMatrixCsc`] of the same
    /// shape.
    ///
    /// # Complexity
    ///
    /// O(nnz + rows + cols).
    pub fn to_csc(&self) -> SpFieldMatrixCsc<F> {
        let nnz = self.values.len();
        let mut counts = vec![0usize; self.cols];
        for &c in &self.col_idx {
            counts[c] += 1;
        }
        let mut col_ptr = Vec::with_capacity(self.cols + 1);
        col_ptr.push(0);
        for i in 0..self.cols {
            col_ptr.push(col_ptr[i] + counts[i]);
        }
        // Working write-heads, initialised to the start of each column run.
        let mut next = col_ptr.clone();
        // Initial entries cloned from an existing value keep the storage
        // type-correct without requiring `F: ConstField`.
        let mut row_idx = vec![0usize; nnz];
        let mut values: Vec<F> = if nnz == 0 {
            Vec::new()
        } else {
            (0..nnz).map(|_| self.values[0].clone()).collect()
        };

        // Row-major scatter. CSR was built with rows in natural order, so
        // the emitted row indices per column are already ascending.
        for r in 0..self.rows {
            let start = self.row_ptr[r];
            let end = self.row_ptr[r + 1];
            for k in start..end {
                let c = self.col_idx[k];
                let pos = next[c];
                row_idx[pos] = r;
                values[pos] = self.values[k].clone();
                next[c] += 1;
            }
        }

        SpFieldMatrixCsc {
            rows: self.rows,
            cols: self.cols,
            col_ptr,
            row_idx,
            values,
        }
    }

    /// Creates the `n × n` identity matrix.
    pub fn identity(n: usize) -> Self
    where
        F: ConstField,
    {
        let row_ptr: Vec<usize> = (0..=n).collect();
        let col_idx: Vec<usize> = (0..n).collect();
        let values: Vec<F> = (0..n).map(|_| F::one()).collect();
        Self {
            prepared: false,
            one_handle: Default::default(),
            products: Default::default(),
            rows: n,
            cols: n,
            row_ptr,
            col_idx,
            values,
        }
    }

    fn cached_logs(&self) -> Option<&Option<log_products::MatrixLogs>> {
        self.products.get()?.logs.get()
    }

    /// Returns the forward-product representation this matrix retains and its
    /// CSR value bytes. It inspects the cache, which earlier products and
    /// [`prepare_resources`](Self::prepare_resources) fill. If the matrix
    /// retains both logarithms and a convolution packing, the report covers
    /// only the logarithms. The route of a product can differ from the
    /// reported representation. Calling this method builds nothing.
    pub fn product_packing(&self) -> (SparseProductPacking, usize) {
        if self.cached_logs().is_some_and(Option::is_some) {
            return (
                SparseProductPacking::PackedPowers,
                self.nnz() * size_of::<u16>(),
            );
        }
        #[cfg(not(verify_lean))]
        if let Some(Some(packing)) = self.products.get().and_then(|p| p.convolution.get()) {
            return packing.report();
        }
        #[cfg(not(verify_lean))]
        if let Some(Some(flat)) = self.products.get().and_then(|p| p.flat_convolution.get()) {
            return flat.packing.report();
        }
        (SparseProductPacking::Native, 0)
    }

    /// Whether all stored entries share a handle. The entries never change, so
    /// one scan serves every product of this matrix.
    fn values_share_handle(&self) -> bool {
        *self.one_handle.get_or_init(|| {
            let first = self.values.first();
            first.is_none_or(|first| one_handle(first, &self.values))
        })
    }

    /// Whether `out` holds the product with the dense `rhs` of `width` columns,
    /// computed while the handles were compared. Its cells carry the handle of
    /// the first stored entry, if any. On `false` they are zero and the general
    /// routes resolve the policies.
    #[inline(always)]
    fn one_policy_product(
        &self,
        strips: RowStrips,
        rhs: &[F],
        width: usize,
        out: &mut [F],
    ) -> bool {
        if F::zero_hint().is_some() {
            return false;
        }
        let (Some(left), Some(&col)) = (self.values.first(), self.col_idx.first()) else {
            return false;
        };
        let csr = (&self.row_ptr[..], &self.col_idx[..], &self.values[..]);
        let handles = (left, &rhs[col * width]);
        if let Some(plan) = strips.plan_rows(&self.row_ptr, width) {
            // Every strip uses the same two witnesses. An empty range checks
            // that the field has this kernel before handing work to the pool.
            if F::try_one_policy_rows_unchecked(csr, rhs, width, handles, 0..0, &mut [])
                != RowsOutcome::Matched
            {
                return false;
            }
            let valid = plan.fill(width, out, |rows, cells| {
                F::try_one_policy_rows_unchecked(csr, rhs, width, handles, rows, cells)
                    == RowsOutcome::Matched
            });
            if !valid {
                out.fill(left.zero_like());
            }
            return valid;
        }
        match F::try_one_policy_rows_unchecked(csr, rhs, width, handles, 0..self.rows, out) {
            RowsOutcome::Declined => false,
            RowsOutcome::Matched => true,
            RowsOutcome::Mixed => {
                out.fill(left.zero_like());
                false
            }
        }
    }

    /// Resolves this matrix with the dense entries `rhs`. Operands of one
    /// handle each are settled by one entry of either. Others are settled by
    /// `participants`, the [`mixed_witness`] of the entries that take part.
    fn resolve_dense<'a>(
        &'a self,
        rhs: &'a [F],
        participants: impl FnOnce() -> Option<&'a F>,
    ) -> Resolved<'a, F> {
        let (None, Some(left), Some(right)) = (F::zero_hint(), self.values.first(), rhs.first())
        else {
            return Resolved::UNIFORM;
        };
        let shared = one_handle(right, rhs);
        let winner = if shared && self.values_share_handle() {
            mixed_witness([left, right])
        } else {
            participants()
        };
        Resolved { winner, shared }
    }

    /// Whether sparse products may treat the logarithms as already paid for.
    #[cfg(not(verify_lean))]
    fn is_prepared(&self) -> bool {
        self.prepared
            || self
                .values
                .first()
                .is_some_and(|v| v.resource_policy() == ResourcePolicy::Prepare)
    }

    /// Prepares the tables this matrix determines on the calling thread and
    /// marks it as prepared, so that products stop charging its logarithms
    /// against their pair count.
    ///
    /// The field of the entries is prepared first. Where its packed powers
    /// are admitted, the matrix then retains one `u16` logarithm per stored
    /// entry (2 bytes). Preparation then skips convolution packing. Without
    /// admitted powers, a field whose forward products convolve retains two packed
    /// halves per stored entry (16 bytes) once any row fits the convolution.
    /// Other fields retain nothing in the matrix. The packing of a tower in
    /// flat coordinates (16 bytes per stored entry) depends on the basis and
    /// waits for the first product. A product under a
    /// [table budget](crate::reference::Routes::with_table_budget) that
    /// excludes the packed powers may build a convolution packing on demand.
    ///
    /// The mark is copied by [`Clone`] and stays with each copy. Results of
    /// products are unmarked. Entries under
    /// [`Prohibit`](ResourcePolicy::Prohibit) make this a no-op, and matrices
    /// over a [`Prepare`](ResourcePolicy::Prepare) field act as marked.
    #[cfg(not(verify_lean))]
    pub fn prepare_resources(&mut self) {
        let mixed = mixed_slices([&self.values]);
        let Some(witness) = mixed.or(self.values.first()) else {
            return;
        };
        if witness.resource_policy() == ResourcePolicy::Prohibit {
            return;
        }
        witness.prepare_resources();
        // Products of mixed entries rebind them and use no retained packing.
        if mixed.is_none() && !self.prepare_logs() {
            self.prepare_convolution();
        }
        self.prepared = true;
    }

    /// Whether products by dense operands consult tables of this presentation.
    #[cfg(not(verify_lean))]
    fn has_table_presentation(&self) -> bool {
        self.values.first().is_some_and(|v| {
            v.presentation_coordinates().is_some_and(|codec| {
                use crate::field::{CoordinateLayout, PresentationCoordinates};
                matches!(
                    PresentationCoordinates::<F>::layout(&codec),
                    CoordinateLayout::FixedPrimeQuotient | CoordinateLayout::Extension
                )
            })
        })
    }

    /// Internal conversions of one operand keep its preparation mark.
    #[cfg(not(verify_lean))]
    fn map_values<G: FiniteField>(&self, map: impl FnOnce(&[F]) -> Vec<G>) -> SpFieldMatrix<G> {
        SpFieldMatrix {
            rows: self.rows,
            cols: self.cols,
            row_ptr: self.row_ptr.clone(),
            col_idx: self.col_idx.clone(),
            values: map(&self.values),
            prepared: self.prepared,
            one_handle: Default::default(),
            products: Default::default(),
        }
    }

    #[cfg(not(verify_lean))]
    fn into_mapped_values<G: FiniteField>(
        self,
        map: impl FnOnce(Vec<F>) -> Vec<G>,
    ) -> SpFieldMatrix<G> {
        SpFieldMatrix {
            rows: self.rows,
            cols: self.cols,
            row_ptr: self.row_ptr,
            col_idx: self.col_idx,
            values: map(self.values),
            prepared: false,
            one_handle: Default::default(),
            products: Default::default(),
        }
    }

    /// Computes `y = A · x` using CSR row iteration.
    ///
    /// Entries without a stored partner may be skipped.
    /// Elements the algorithm does not read are not validated.
    ///
    /// # Panics
    ///
    /// Panics if `x.len() != self.cols()`. Also panics on a `rows > 0`,
    /// `cols == 0` matrix if `F::zero_hint()` returns `None`.
    ///
    /// # Complexity
    ///
    /// O(nnz) multiply-adds. Eligible small extensions cache one log per
    /// stored entry on the first product and encode the input on each call.
    /// With an admitted table, forward matvec uses fixed decoding when
    /// [`FiniteField::zero_hint`] supplies zero or the coordinate layout is
    /// [`FixedPrimeQuotient`](crate::field::CoordinateLayout::FixedPrimeQuotient).
    /// Other presentations and transpose products use general decoding.
    /// The cache holds one `u16` per stored entry (2·nnz bytes) and shares,
    /// per field of order q, a `u16` log table and a doubled `u64` power
    /// table, about 18q bytes.
    ///
    /// After the small-field route, polynomial quotients over a prime base can
    /// pack two halves with at least two coefficients each. For degree `d`,
    /// half length `h = ceil(d/2)` and `b = floor(64/h)` bits per digit, a row
    /// of weight `w` fits when `4 h w (p−1)² < 2ᵇ`. Longer rows use native
    /// arithmetic. Each fitting row accumulates three widening products per
    /// entry and folds the polynomial once per output. A shared matrix packs
    /// once on first use (16 bytes per nonzero), in the row strips of that
    /// product. Concurrent first products each pack, and the matrix retains
    /// one packing. Each call packs its own RHS.
    /// With `parallel`, encoding and rows may split over the current Rayon pool
    /// when the work leaving the caller covers the hand-over cost. A row is
    /// never subdivided. See [`Routes::with_row_strips`].
    /// [Native forward products](crate::reference::SparseForward::Native) skip convolution.
    pub fn matvec(&self, x: &FieldVec<F>) -> FieldVec<F> {
        self.matvec_dispatch(Routes::AUTOMATIC, x)
    }

    #[inline(always)]
    pub(crate) fn matvec_dispatch(&self, choice: Routes, x: &FieldVec<F>) -> FieldVec<F> {
        if choice.row_strips.uses_pool(self, choice.tower, 1) {
            self.matvec_with::<true>(choice, x)
        } else {
            self.matvec_with::<false>(choice, x)
        }
    }

    // Keep the pool closures and their captures out of the one-worker kernel.
    fn matvec_with<const POOL: bool>(&self, choice: Routes, x: &FieldVec<F>) -> FieldVec<F> {
        let strips = if POOL {
            choice.row_strips
        } else {
            RowStrips::Serial
        };
        assert_eq!(
            x.len(),
            self.cols,
            "SpFieldMatrix::matvec: x.len() ({}) != cols ({})",
            x.len(),
            self.cols
        );
        #[cfg(not(verify_lean))]
        if let Some(FlatPresentation(plan)) = F::flat_presentation(FlatShape::sparse(
            choice,
            self.nnz(),
            self.nnz().saturating_add(self.rows).saturating_add(x.len()),
        )) {
            if let Some(product) = plan.packed_csr_product(choice, self, x.as_slice(), 1, strips) {
                return product;
            }
            let x = strips.convert(x.as_slice(), |v| plan.enter(v));
            return plan.csr_product(self, &x, strips);
        }

        #[cfg(all(test, not(verify_lean)))]
        record_sparse_carrier::<F>();
        if self.rows == 0 {
            return FieldVec::new();
        }
        let rhs = x.as_slice();
        #[cfg(verify_lean)]
        let tabled = false;
        #[cfg(not(verify_lean))]
        let tabled = F::zero_hint().is_none() && self.has_table_presentation();
        let resolve = || {
            self.resolve_dense(rhs, || {
                csr_dense_witness(&self.values, &self.col_idx, rhs, 1)
            })
        };
        // The policies of all participating entries precede any table access.
        let Resolved { mut winner, shared } = if tabled { resolve() } else { Resolved::UNIFORM };
        #[cfg(verify_lean)]
        let _ = shared;
        #[cfg(not(verify_lean))]
        if winner.is_none() {
            let product = self
                .table_product::<POOL>(choice, x, false, shared, strips)
                .or_else(|| self.convolution_product::<POOL>(choice, rhs, 1, shared, strips));
            if let Some(product) = product {
                return product;
            }
        }
        let zero: F = zero_witness_pair(self.values.as_slice(), x.as_slice());
        let mut y = vec![zero.clone(); self.rows];
        if winner.is_none() && self.one_policy_product(strips, rhs, 1, &mut y) {
            return y.into();
        }
        if winner.is_some() || !F::try_simd_spmv(self.as_raw_parts(), rhs, &mut y, strips) {
            if !tabled {
                winner = resolve().winner;
            }
            if F::zero_hint().is_none() {
                self.runtime_product(strips, rhs, 1, zero, winner, &mut y);
                return y.into();
            }
            self.native_matvec(strips, rhs, &zero, &mut y);
        }
        FieldVec::from(y)
    }

    #[inline(always)]
    fn native_matvec(&self, strips: RowStrips, rhs: &[F], zero: &F, out: &mut [F]) {
        strips.fill_rows(
            &self.row_ptr,
            1,
            Self::native_units(1, zero),
            out,
            |ptr, cells| {
                csr_matvec_into(
                    (ptr, &self.col_idx, &self.values),
                    rhs,
                    zero,
                    |v| v,
                    add_whole_product,
                    cells,
                );
            },
        );
    }

    /// Computes `y = Aᵀ · x`, with `x.len() == self.rows()` and
    /// `y.len() == self.cols()`.
    ///
    /// Entries without a stored partner may be skipped.
    /// Elements the algorithm does not read are not validated.
    ///
    /// # Panics
    ///
    /// Panics if `x.len() != self.rows()`. Also panics on
    /// `(rows == 0, cols > 0)` runtime-field shape if `F::zero_hint()` is
    /// `None`.
    ///
    /// # Complexity
    ///
    /// O(nnz) multiply-adds. Eligible small extensions cache one log per
    /// stored entry on the first product and encode the input on each call.
    /// The cache holds one `u16` per stored entry (2·nnz bytes) and shares,
    /// per field of order q, a `u16` log table and a doubled `u64` power
    /// table, about 18q bytes.
    pub fn matvec_transpose(&self, x: &FieldVec<F>) -> FieldVec<F> {
        self.matvec_transpose_dispatch(Routes::AUTOMATIC, x)
    }

    pub(crate) fn matvec_transpose_dispatch(&self, choice: Routes, x: &FieldVec<F>) -> FieldVec<F> {
        #[cfg(verify_lean)]
        let _ = choice;
        assert_eq!(
            x.len(),
            self.rows,
            "SpFieldMatrix::matvec_transpose: x.len() ({}) != rows ({})",
            x.len(),
            self.rows
        );
        if self.cols == 0 {
            return FieldVec::new();
        }
        let participating_rhs = || {
            let rows = self.row_ptr.windows(2).zip(x.as_slice());
            rows.filter_map(|(bounds, xr)| (bounds[0] != bounds[1]).then_some(xr))
        };
        let resolved = self.resolve_dense(x.as_slice(), || {
            mixed_witness(self.values.iter().chain(participating_rhs()))
        });
        if let Some(winner) = resolved.winner {
            return self.transpose_product(x, winner, |v| v.rebind_like(winner));
        }
        #[cfg(not(verify_lean))]
        if let Some(product) =
            self.table_product::<false>(choice, x, true, resolved.shared, RowStrips::Serial)
        {
            return product;
        }
        let zero: F = zero_witness_pair(self.values.as_slice(), x.as_slice());
        self.transpose_product(x, &zero, F::clone)
    }

    fn transpose_product(
        &self,
        x: &FieldVec<F>,
        witness: &F,
        left: impl Fn(&F) -> F,
    ) -> FieldVec<F> {
        let mut y: FieldVec<F> = FieldVec::zeros_from(self.cols, witness);
        for (r, xr) in x.as_slice().iter().enumerate().take(self.rows) {
            let start = self.row_ptr[r];
            let end = self.row_ptr[r + 1];
            if start == end {
                continue;
            }
            for k in start..end {
                let c = self.col_idx[k];
                y.as_mut_slice()[c] += &(left(&self.values[k]) * xr);
            }
        }
        y
    }

    /// Computes `C = A · B` where `A` is this sparse matrix and `B` is a
    /// dense [`FieldMatrix`]. The result `C` is dense and has shape
    /// `self.rows × B.cols`.
    ///
    /// Entries without a stored partner may be skipped.
    /// Elements the algorithm does not read are not validated.
    ///
    /// # Panics
    ///
    /// Panics if `self.cols() != b.rows()`. Also panics if `self.cols() == 0`,
    /// both result dimensions are non-zero and `F::zero_hint()` returns
    /// `None`.
    ///
    /// # Complexity
    ///
    /// O(nnz · B.cols) multiply-adds — one pass per stored non-zero of `A`
    /// and per column of `B`. Eligible small extensions share the CSR and field
    /// tables described by [`Self::matvec`]. Each call encodes all `B.rows · B.cols`
    /// entries once (four bytes each), accumulates one packed `u64` per column
    /// in the current block, and decodes `self.rows · B.cols` results. With an
    /// admitted table, a [`FixedPrimeQuotient`](crate::field::CoordinateLayout::FixedPrimeQuotient)
    /// layout fuses lane reduction with coefficient construction. Other
    /// layouts use general decoding.
    /// Larger eligible quotients share the cached halves and row kernel of [`Self::matvec`].
    /// With `parallel`, encoding and rows follow the same split rule as [`Self::matvec`].
    /// A runtime field settles its resource policy by one entry of each operand
    /// when each operand shares one handle: `A` is scanned by its first product
    /// and `B` by every product. Otherwise it resolves the rows of `B` that `A`
    /// indexes, and for two or more columns it marks them in a scratch bitset
    /// of one bit per row of `B`.
    pub fn matmat(&self, b: &FieldMatrix<F>) -> FieldMatrix<F> {
        self.matmat_dispatch(Routes::AUTOMATIC, b)
    }

    #[inline(always)]
    pub(crate) fn matmat_dispatch(&self, choice: Routes, b: &FieldMatrix<F>) -> FieldMatrix<F> {
        if choice.row_strips.uses_pool(self, choice.tower, b.cols()) {
            self.matmat_with::<true>(choice, b)
        } else {
            self.matmat_with::<false>(choice, b)
        }
    }

    // Keep the pool closures and their captures out of the one-worker kernel.
    fn matmat_with<const POOL: bool>(&self, choice: Routes, b: &FieldMatrix<F>) -> FieldMatrix<F> {
        let strips = if POOL {
            choice.row_strips
        } else {
            RowStrips::Serial
        };
        assert_eq!(
            self.cols,
            b.rows(),
            "SpFieldMatrix::matmat: A.cols ({}) != B.rows ({})",
            self.cols,
            b.rows()
        );
        #[cfg(not(verify_lean))]
        if let Some(FlatPresentation(plan)) = F::flat_presentation(FlatShape::sparse(
            choice,
            self.nnz().saturating_mul(b.cols()),
            self.nnz()
                .saturating_add(b.rows().saturating_add(self.rows).saturating_mul(b.cols())),
        )) {
            let (rhs, width) = (b.as_data_slice(), b.cols());
            if let Some(product) = plan.packed_csr_product(choice, self, rhs, width, strips) {
                return FieldMatrix::from_raw_parts(self.rows, width, product);
            }
            let enter = |v: &[F]| strips.convert(v, |v| plan.enter(v));
            let product =
                self.map_values(enter)
                    .matmat_native::<POOL>(choice, &b.map_entries(enter), strips);
            if POOL {
                let leave = |v: &[_]| plan.leave(v.to_vec());
                if let Some(product) = strips.convert_strips(product.as_data_slice(), leave) {
                    return FieldMatrix::from_raw_parts(self.rows, width, product.into());
                }
            }
            return plan.leave_matrix(product);
        }

        self.matmat_native::<POOL>(choice, b, strips)
    }

    #[inline(always)]
    fn matmat_native<const POOL: bool>(
        &self,
        choice: Routes,
        b: &FieldMatrix<F>,
        strips: RowStrips,
    ) -> FieldMatrix<F> {
        #[cfg(all(test, not(verify_lean)))]
        record_sparse_carrier::<F>();
        #[cfg(verify_lean)]
        let _ = choice;
        let out_cols = b.cols();
        if self.rows == 0 || out_cols == 0 {
            return FieldMatrix::<F>::from_raw_parts(self.rows, out_cols, FieldVec::new());
        }
        let rhs = b.as_data_slice();
        #[cfg(verify_lean)]
        let tabled = false;
        #[cfg(not(verify_lean))]
        let tabled = F::zero_hint().is_none() && self.has_table_presentation();
        let resolve = || {
            self.resolve_dense(rhs, || {
                csr_dense_witness(&self.values, &self.col_idx, rhs, out_cols)
            })
        };
        // The policies of all participating entries precede any table access.
        let Resolved { winner, shared } = if tabled { resolve() } else { Resolved::UNIFORM };
        #[cfg(verify_lean)]
        let _ = shared;
        #[cfg(not(verify_lean))]
        if winner.is_none() {
            if let Some(product) = self.table_matmat::<POOL>(choice, b, shared, strips) {
                return product;
            }
            if let Some(product) =
                self.convolution_product::<POOL>(choice, rhs, out_cols, shared, strips)
            {
                return FieldMatrix::from_raw_parts(self.rows, out_cols, product);
            }
        }
        let zero = if let Some(v) = self.values.first() {
            v.zero_like()
        } else if b.rows() > 0 && b.cols() > 0 {
            b.get(0, 0).zero_like()
        } else if let Some(z) = F::zero_hint() {
            z
        } else {
            panic!(
                "SpFieldMatrix::matmat: no zero witness; use F: ConstField \
                 or supply at least one non-zero operand"
            );
        };
        let mut out = vec![zero.clone(); self.rows * out_cols];
        if winner.is_none() && self.one_policy_product(strips, rhs, out_cols, &mut out) {
            return FieldMatrix::from_raw_parts(self.rows, out_cols, out.into());
        }
        let data = if winner.is_none()
            && F::try_simd_spmm(self.as_raw_parts(), rhs, out_cols, &mut out, strips)
        {
            out.into()
        } else if F::zero_hint().is_none() {
            let winner = winner.or_else(|| (!tabled).then(resolve)?.winner);
            self.runtime_product(strips, rhs, out_cols, zero, winner, &mut out);
            out.into()
        } else {
            // An element of a compile-time extension field is plain data. Its own
            // copy keeps several coefficients in registers while the accumulator
            // is written.
            let rows = if zero.extension_degree() > 1 {
                Self::matmat_rows::<true>
            } else {
                Self::matmat_rows::<false>
            };
            let units = Self::native_units(out_cols, &zero);
            strips.fill_rows(&self.row_ptr, out_cols, units, &mut out, |ptr, cells| {
                rows(self, ptr, rhs, out_cols, &zero, cells);
            });
            out.into()
        };
        FieldMatrix::from_raw_parts(self.rows, out_cols, data)
    }

    /// Work per stored entry of the native product with `width` columns.
    #[inline(always)]
    fn native_units(width: usize, zero: &F) -> usize {
        width.saturating_mul(
            zero.product_units::<false>(crate::reference::TowerPresentation::Native),
        )
    }

    /// The native product over a runtime field. `winner` is resolved over the
    /// whole product, so that no strip depends on the entries of another.
    #[inline(always)]
    fn runtime_product(
        &self,
        strips: RowStrips,
        rhs: &[F],
        width: usize,
        zero: F,
        winner: Option<&F>,
        out: &mut [F],
    ) {
        if let Some(plan) = strips.plan_rows(&self.row_ptr, Self::native_units(width, &zero)) {
            plan.fill(width, out, |rows, cells| {
                self.runtime_rows(rhs, width, zero.clone(), winner, rows.start, cells);
                true
            });
        } else {
            self.runtime_rows(rhs, width, zero, winner, 0, out);
        }
    }

    /// Writes the rows from `first_row` that `out` holds, reusing a single
    /// scratch element. Outlined so that both dense products share one loop.
    #[inline(never)]
    fn runtime_rows(
        &self,
        rhs: &[F],
        width: usize,
        mut scratch: F,
        winner: Option<&F>,
        first_row: usize,
        out: &mut [F],
    ) {
        debug_assert!(
            out.len().is_multiple_of(width) && first_row + out.len() / width <= self.rows,
            "the output strip holds whole rows of the product"
        );
        // Holds one left entry at a time on the resolved handle. Copying from
        // `zero` and adding the entry keep that handle, so no entry updates the
        // reference count that all strips share.
        let mut rebound = winner.map(|handle| {
            let zero = handle.zero_like();
            out.fill(zero.clone());
            (zero.clone(), zero)
        });
        // A declined dense hook may have written any cell. On policy ties the
        // first left product decides the handle, or the original zero witness
        // for an empty row. Scratch need not remain a field value after use.
        let witness = self
            .values
            .first()
            .or_else(|| rhs.first())
            .expect("runtime zero witness");
        let rows = self.row_ptr[first_row..].windows(2);
        for (bounds, cells) in rows.zip(out.chunks_exact_mut(width)) {
            let range = bounds[0]..bounds[1];
            let values = &self.values[range.clone()];
            let handle = values.first().unwrap_or(witness);
            if winner.is_none()
                && cells
                    .iter()
                    .any(|cell| !cell.shares_handle(handle) || !cell.is_zero())
            {
                cells.fill(handle.zero_like());
            }
            for (left, &k) in values.iter().zip(&self.col_idx[range]) {
                // The products of an entry are on the resolved handle before
                // any multiply reads a table.
                let a = match &mut rebound {
                    Some((entry, zero)) if !left.shares_handle(zero) => {
                        entry.clone_from(zero);
                        *entry += left;
                        &*entry
                    }
                    _ => left,
                };
                for (cell, b) in cells.iter_mut().zip(&rhs[k * width..][..width]) {
                    cell.mul_add_assign(a, b, &mut scratch);
                }
            }
        }
    }

    /// Sets every cell of the rows of `row_ptr`. Several coefficients per
    /// element, `BY_VALUE`, put the inner loops into functions of their own.
    ///
    /// Outlined at one call per product or strip, so that the caller does not
    /// decide the register allocation of the row loops.
    #[inline(never)]
    fn matmat_rows<const BY_VALUE: bool>(
        &self,
        row_ptr: &[usize],
        rhs: &[F],
        out_cols: usize,
        zero: &F,
        out: &mut [F],
    ) {
        let kmax = F::max_unreduced_additions().max(1);
        let mut wide_row = vec![zero.to_wide(); out_cols];
        let rows = out.chunks_exact_mut(out_cols);
        for (bounds, cells) in row_ptr.windows(2).zip(rows) {
            let range = bounds[0]..bounds[1];
            if range.is_empty() {
                cells.fill(zero.clone());
                continue;
            }
            let mut first = true;
            for (cols, values) in self.col_idx[range.clone()]
                .chunks(kmax)
                .zip(self.values[range].chunks(kmax))
            {
                if BY_VALUE {
                    Self::products_by_value(&mut wide_row, cols, values, rhs, out_cols);
                    Self::reduce_row_outlined(&wide_row, cells, first);
                } else {
                    Self::accumulate_products(&mut wide_row, cols, values, rhs, out_cols, &|v| v);
                    Self::reduce_row(&wide_row, cells, first);
                }
                first = false;
            }
        }
    }

    // The loops over the products and over the reductions each need most
    // registers. Functions of their own keep the state of one out of the other.
    #[inline(never)]
    fn products_by_value(
        wide_row: &mut [F::Wide],
        cols: &[usize],
        values: &[F],
        rhs: &[F],
        out_cols: usize,
    ) {
        Self::accumulate_products(wide_row, cols, values, rhs, out_cols, &F::clone);
    }

    #[inline(never)]
    fn reduce_row_outlined(wide_row: &[F::Wide], cells: &mut [F], first: bool) {
        Self::reduce_row(wide_row, cells, first);
    }

    /// Stores the reduced sums, or adds them after the `first` chunk of a row.
    #[inline(always)]
    fn reduce_row(wide_row: &[F::Wide], cells: &mut [F], first: bool) {
        let reduced = wide_row.iter().map(F::reduce_product_sum_wide);
        if first {
            for (cell, sum) in cells.iter_mut().zip(reduced) {
                *cell = sum;
            }
        } else {
            for (cell, sum) in cells.iter_mut().zip(reduced) {
                *cell += sum;
            }
        }
    }

    /// Sets `wide_row` to the unreduced sum of the products of one chunk of a row.
    #[inline(always)]
    fn accumulate_products<'a, B: Borrow<F>>(
        wide_row: &mut [F::Wide],
        cols: &[usize],
        values: &'a [F],
        rhs: &[F],
        out_cols: usize,
        bind: &impl Fn(&'a F) -> B,
    ) {
        let right_row = |k: usize| &rhs[k * out_cols..][..out_cols];
        let first = bind(&values[0]);
        for (w, bkj) in wide_row.iter_mut().zip(right_row(cols[0])) {
            *w = first.borrow().mul_product_sum_wide(bkj);
        }
        for (&k, a) in cols[1..].iter().zip(&values[1..]) {
            let a = bind(a);
            for (w, bkj) in wide_row.iter_mut().zip(right_row(k)) {
                *w += a.borrow().mul_product_sum_wide(bkj);
            }
        }
    }

    /// Returns the dense transpose of this matrix as an owned
    /// [`FieldMatrix<F>`], the `Owned` type the [`MatrixLike<F>`] contract
    /// fixes for both sparse layouts. [`SpFieldMatrix::to_csc`] flips
    /// the layout instead.
    ///
    /// # Complexity
    ///
    /// O(rows · cols) because the output is dense.
    pub fn transpose(&self) -> FieldMatrix<F> {
        self.to_dense().transpose()
    }

    /// Computes `C = A · B` as a sparse-times-sparse product, returning
    /// canonical CSR output (column indices sorted ascending within each
    /// row, no stored zeros, no duplicate `(row, col)` keys).
    ///
    /// Entries without a stored partner may be skipped.
    /// Elements the algorithm does not read are not validated.
    ///
    /// # Panics
    ///
    /// Panics if `self.cols() != other.rows()`.
    ///
    /// # Complexity
    ///
    /// `O(Σ_i Σ_{k ∈ row_i(A)} nnz(row_k(B)))` field operations and
    /// `O(B.cols)` scatter slots per worker. A row scans its column bitmap
    /// when it visits at least one pair per word. Lighter rows sort the
    /// touched columns. The convolution guard makes an extra pass over
    /// visited pairs to count column overlaps in rows whose weight exceeds
    /// the accumulator capacity.
    ///
    /// By default odd prime-base quotients within the digit and fold bounds
    /// try packed powers first. This route requires an admitted table, enough
    /// pairs to cover its setup, and left rows that fit the packed lanes.
    /// Bounded convolution packs centred coefficients into one signed word
    /// per nonzero. Each digit must fit its share of the word and each
    /// column's sums through polynomial reduction must fit signed 32-bit
    /// slots. Convolution can partition rows across the active Rayon pool.
    ///
    /// When neither packed route applies, small extensions of order q with
    /// drop-free elements can use one lookup in q − 1 decoded generator
    /// powers per multiplication. The CSR logs and field tables described
    /// by [`Self::matvec`] have a footprint of about q·(18 + `size_of::<F>()`) bytes, which
    /// the [resource policy](ResourcePolicy) must admit. This route also
    /// requires at least as many visited pairs as
    /// stored entries of the distinct operands plus q − 1, disregarding
    /// [prepared](Self::prepare_resources) operands. Carrier arithmetic is
    /// the final fallback.
    /// A runtime field settles its resource policy by one entry of each operand
    /// when each operand shares one handle, which its first product determines.
    /// Otherwise it resolves the rows of `other` that `self` indexes, marking
    /// them in a scratch bitset of one bit per row of `other`.
    pub fn matmul(&self, other: &Self) -> Self {
        self.matmul_dispatch(other, Routes::AUTOMATIC)
    }

    pub(crate) fn matmul_dispatch(&self, other: &Self, choice: Routes) -> Self {
        #[cfg(not(verify_lean))]
        {
            let pairs = self.nnz().saturating_mul(other.nnz()) / other.rows.max(1);
            if let Some(FlatPresentation(plan)) = F::flat_presentation(FlatShape::sparse(
                choice,
                pairs,
                // The result holds at most one entry per visited pair.
                self.nnz()
                    .saturating_add(other.nnz())
                    .saturating_add(pairs.min(self.rows.saturating_mul(other.cols))),
            )) {
                let b = other.map_values(|v| plan.enter(v));
                return self
                    .map_values(|v| plan.enter(v))
                    .matmul_native(&b, choice)
                    .into_mapped_values(|v| plan.leave(v));
            }
        }

        self.matmul_native(other, choice)
    }

    fn matmul_native(&self, other: &Self, choice: Routes) -> Self {
        #[cfg(all(test, not(verify_lean)))]
        record_sparse_carrier::<F>();
        assert_eq!(
            self.cols, other.rows,
            "SpFieldMatrix::matmul: A.cols ({}) != B.rows ({})",
            self.cols, other.rows
        );
        if self.rows == 0 || other.cols == 0 {
            return Self::zeros(self.rows, other.cols);
        }
        if let Some(winner) = self.matmul_witness(other) {
            return self.matmul_with(
                other,
                NativePairs {
                    left: |i: usize| self.values[i].rebind_like(winner),
                    right: &other.values,
                },
            );
        }
        #[cfg(verify_lean)]
        let _ = choice.sparse_product;
        #[cfg(not(verify_lean))]
        {
            if choice.sparse_product == SparseProduct::Automatic {
                if let Some(product) = self.packed_matmul(other, choice.table_budget) {
                    return product;
                }
            }
            if let Some(product) = self.table_matmul(other, choice) {
                return product;
            }
        }
        self.matmul_generic(other)
    }

    fn matmul_witness<'a>(&'a self, other: &'a Self) -> Option<&'a F> {
        if F::zero_hint().is_some() || self.nnz() == 0 || other.nnz() == 0 {
            return None;
        }
        let left = || {
            let entries = self.col_idx.iter().zip(&self.values);
            entries.filter_map(|(&k, a)| (other.row_ptr[k] != other.row_ptr[k + 1]).then_some(a))
        };
        let right = || {
            indexed_rows(&self.col_idx, other.rows)
                .flat_map(|k| &other.values[other.row_ptr[k]..other.row_ptr[k + 1]])
        };
        if self.values_share_handle() && other.values_share_handle() {
            // Without a participating pair the product is empty either way.
            return mixed_witness([&self.values[0], &other.values[0]]);
        }
        mixed_witness(left().chain(right()))
    }

    fn matmul_generic(&self, other: &Self) -> Self {
        self.matmul_with(
            other,
            NativePairs {
                left: |i: usize| &self.values[i],
                right: &other.values,
            },
        )
    }

    /// The CSR scatter of [`Self::matmul`] for nonempty output shapes.
    #[inline]
    fn matmul_with(&self, other: &Self, pairs: impl PairProducts<F>) -> Self {
        self.matmul_rows(
            other,
            0..self.rows,
            FieldSums {
                pairs,
                sums: vec![None; other.cols],
            },
        )
    }

    #[inline]
    fn matmul_rows(
        &self,
        other: &Self,
        rows: std::ops::Range<usize>,
        mut sums: impl RowSums<F>,
    ) -> Self {
        let mut output = Self::zeros(rows.len(), other.cols);
        let mut touched = vec![0u64; other.cols.div_ceil(u64::BITS as usize)];
        let mut list = Vec::new();
        for (r, row) in rows.enumerate() {
            let start = self.row_ptr[row];
            let keys = &self.col_idx[start..self.row_ptr[row + 1]];
            // Scan the bitmap if it costs at most one word per visited pair.
            let pairs = keys.iter().fold(0usize, |n, &k| {
                n.saturating_add(other.row_ptr[k + 1] - other.row_ptr[k])
            });
            let scan = pairs >= touched.len();
            for (a, &k) in (start..).zip(keys) {
                let range = other.row_ptr[k]..other.row_ptr[k + 1];
                if range.is_empty() {
                    continue;
                }
                let left = sums.left(a);
                for (b, &c) in range.clone().zip(&other.col_idx[range]) {
                    sums.add(&left, b, c);
                    let word = &mut touched[c >> 6];
                    let bit = 1u64 << (c & 63);
                    if !scan && *word & bit == 0 {
                        list.push(c);
                    }
                    *word |= bit;
                }
            }

            let mut emit = |c| {
                let value = sums.take(c);
                if !value.is_zero() {
                    output.col_idx.push(c);
                    output.values.push(value);
                }
            };
            if scan {
                for (i, word) in touched.iter_mut().enumerate() {
                    let mut bits = std::mem::take(word);
                    while bits != 0 {
                        emit((i << 6) + bits.trailing_zeros() as usize);
                        bits &= bits - 1;
                    }
                }
            } else {
                list.sort_unstable();
                for c in list.drain(..) {
                    touched[c >> 6] = 0;
                    emit(c);
                }
            }
            output.row_ptr[r + 1] = output.values.len();
        }
        output
    }

    /// Computes the reduced row-echelon form via sparse Gauss–Jordan
    /// elimination, returning a new sparse matrix in canonical CSR form
    /// (column indices sorted ascending within each row, no stored zeros).
    ///
    /// The pivot column set is the leftmost linearly-independent subset
    /// of `self`'s columns, every pivot entry is `F::one()`, every
    /// non-pivot entry in a pivot column is `F::zero()`, and rows are
    /// ordered by pivot column.
    ///
    /// Elimination may leave entire rows untouched.
    /// Elements the algorithm does not read are not validated.
    ///
    /// # Algorithm
    ///
    /// The shortest remaining row supplies the pivot, with ties favoring the
    /// leftmost leading column, so that even a distant singleton can avoid
    /// fill. A pivot of weight `w` introduces at most `w - 1` columns per
    /// merge. Pivots clear unused rows first, then clear earlier pivot rows in
    /// reverse order to avoid propagating intermediate entries. Each selected
    /// pivot remains its row's leading entry, so sorting by that column yields
    /// canonical RREF. Pivot scaling and merges use direct products over quadratic
    /// extensions and the field's batch hook elsewhere.
    ///
    /// # Panics
    ///
    /// Does not panic on any valid input. Zero-dimension shapes
    /// (`0 × n` or `m × 0`) return an empty canonical CSR immediately.
    ///
    /// # Complexity
    ///
    /// Worst-case `O(rows · cols · min(rows, cols))` field operations.
    pub fn rref(&self) -> Self {
        self.rref_dispatch(Routes::AUTOMATIC)
    }

    pub(crate) fn rref_dispatch(&self, choice: Routes) -> Self {
        #[cfg(not(verify_lean))]
        if let Some(FlatPresentation(plan)) = F::flat_presentation(FlatShape::sparse_elimination(
            choice,
            self.nnz(),
            self.rows,
            self.cols,
        )) {
            return self
                .map_values(|v| plan.enter(v))
                .rref_native(choice)
                .into_mapped_values(|v| plan.leave(v));
        }

        self.rref_native(choice)
    }

    fn rref_native(&self, choice: Routes) -> Self {
        #[cfg(all(test, not(verify_lean)))]
        record_sparse_carrier::<F>();
        let m = self.rows;
        let n = self.cols;

        if m == 0 || n == 0 {
            return Self {
                prepared: false,
                one_handle: Default::default(),
                products: Default::default(),
                rows: m,
                cols: n,
                row_ptr: vec![0; m + 1],
                col_idx: Vec::new(),
                values: Vec::new(),
            };
        }

        #[cfg(not(verify_lean))]
        {
            super::panel_gemm::with_retained_workspace(
                crate::tuning::active().gemm().panel_workspace_limit(),
                |w| {
                    let (workspace, fields) = w.elimination_scratch();
                    self.rref_in(workspace, fields, choice)
                },
            )
        }
        #[cfg(verify_lean)]
        self.rref_in(
            &mut RrefWorkspace::default(),
            &mut Default::default(),
            choice,
        )
    }

    /// `fields` is lent to the field's batch AXPY hook.
    fn rref_in(
        &self,
        workspace: &mut RrefWorkspace<F>,
        fields: &mut WorkspacePart,
        choice: Routes,
    ) -> Self {
        let m = self.rows;
        let n = self.cols;
        let RrefWorkspace {
            rows,
            merged,
            products,
            pivot_values,
        } = workspace;
        // Working copy: each row as a sorted `Vec<(usize, F)>` of non-zeros.
        let winner = mixed_slices([&self.values]);
        rows.resize_with(m, Vec::new);
        for (row, bounds) in rows.iter_mut().zip(self.row_ptr.windows(2)) {
            let range = bounds[0]..bounds[1];
            row.extend(
                self.col_idx[range.clone()].iter().copied().zip(
                    self.values[range]
                        .iter()
                        .map(|v| winner.map_or_else(|| v.clone(), |w| v.rebind_like(w))),
                ),
            );
        }

        fn find_at<G: FiniteField>(row: &[(usize, G)], col: usize) -> Option<usize> {
            let first = row.first()?.0;
            if first == col {
                return Some(0);
            }
            if col < first || col > row.last()?.0 {
                return None;
            }
            // Bracket pivots near the front before binary-searching the remaining interval.
            let mut end = 1;
            while end < row.len() && row[end].0 < col {
                end *= 2;
            }
            let start = end / 2 + 1;
            row[start..row.len().min(end + 1)]
                .binary_search_by_key(&col, |&(c, _)| c)
                .ok()
                .map(|offset| start + offset)
        }

        fn scale_values<G: FiniteField>(
            choice: Routes,
            values: &[G],
            factor: &G,
            scaled: &mut Vec<G>,
            batch: bool,
            fields: &mut WorkspacePart,
        ) {
            debug_assert!(scaled.is_empty());
            if batch {
                // x + (factor - 1) x reuses the batch AXPY hook for scaling.
                scaled.extend_from_slice(values);
                let adjustment = factor.clone() - factor.one_like();
                if G::try_simd_axpy_with_workspace(
                    choice,
                    scaled,
                    &adjustment,
                    values,
                    Some(fields),
                ) {
                    return;
                }
                scaled.clear();
            }
            scaled.extend(
                values
                    .iter()
                    .map(|v| G::reduce_product_sum_wide(&v.mul_product_sum_wide(factor))),
            );
        }

        // `factor` must be non-zero, so no entry becomes zero.
        fn scale_row<G: FiniteField>(
            choice: Routes,
            row: &mut [(usize, G)],
            factor: &G,
            batch: bool,
            fields: &mut WorkspacePart,
        ) {
            let values: Vec<_> = row.iter().map(|(_, v)| v.clone()).collect();
            let mut scaled = Vec::new();
            scale_values(choice, &values, factor, &mut scaled, batch, fields);
            for ((_, out), value) in row.iter_mut().zip(scaled) {
                *out = value;
            }
        }

        // Merge a precomputed scaled pivot row, dropping cancellations.
        fn axpy<G: FiniteField>(
            target: &mut Vec<(usize, G)>,
            source: &[(usize, G)],
            pos: usize,
            products: &[G],
            merged: &mut Vec<(usize, G)>,
        ) {
            merged.clear();
            merged.reserve(target.len() + source.len());
            // The normalized pivot cancels target[pos].
            let source = &source[1..];
            let products = &products[..source.len()];
            merged.extend_from_slice(&target[..pos]);
            let (mut ti, mut si) = (pos + 1, 0);
            while ti < target.len() && si < source.len() {
                let (tc, value) = &target[ti];
                let sc = source[si].0;
                if *tc == sc {
                    let v = value.clone() - &products[si];
                    if !v.is_zero() {
                        merged.push((sc, v));
                    }
                    ti += 1;
                    si += 1;
                } else if *tc < sc {
                    merged.push(target[ti].clone());
                    ti += 1;
                } else {
                    merged.push((sc, -products[si].clone()));
                    si += 1;
                }
            }
            merged.extend_from_slice(&target[ti..]);
            merged.extend(
                source[si..]
                    .iter()
                    .zip(&products[si..])
                    .map(|((col, _), v)| (*col, -v.clone())),
            );
            std::mem::swap(target, merged);
        }

        // A reduced panel pivot has no entries in the other panel pivot columns.
        // Each multiplier can therefore be read from the original target row.
        #[allow(clippy::too_many_arguments)]
        fn reduce_panel<G: FiniteField>(
            choice: Routes,
            rows: &mut [Vec<(usize, G)>],
            start: usize,
            pivot_at: &mut [usize],
            dense: &mut [G],
            zero: &G,
            batch: bool,
            fields: &mut WorkspacePart,
        ) {
            let rank = rows.len();
            for (i, row) in rows.iter().enumerate().skip(start) {
                pivot_at[row[0].0] = i;
            }
            let mut values = Vec::new();
            let mut scaled = Vec::new();
            for i in (0..rank - 1).rev() {
                let (head, later) = rows.split_at_mut(i + 1);
                let target = &mut head[i];
                let mut factors = target
                    .iter()
                    .filter(|(col, _)| pivot_at[*col] > i && pivot_at[*col] < rank)
                    .peekable();
                if factors.peek().is_none() {
                    continue;
                }
                for (col, value) in target.iter() {
                    dense[*col] = value.clone();
                }
                for (col, factor) in factors {
                    let pivot = &later[pivot_at[*col] - i - 1][1..];
                    dense[*col] = zero.clone();
                    if factor.is_one() {
                        for (c, x) in pivot {
                            dense[*c] -= x;
                        }
                    } else if batch {
                        values.clear();
                        values.extend(pivot.iter().map(|(_, x)| x.clone()));
                        scaled.clear();
                        scale_values(choice, &values, factor, &mut scaled, true, fields);
                        for ((c, _), v) in pivot.iter().zip(&scaled) {
                            dense[*c] -= v;
                        }
                    } else {
                        for (c, x) in pivot {
                            dense[*c] -=
                                &G::reduce_product_sum_wide(&x.mul_product_sum_wide(factor));
                        }
                    }
                }
                target.clear();
                target.extend(dense.iter_mut().enumerate().filter_map(|(col, v)| {
                    (!v.is_zero()).then(|| (col, std::mem::replace(v, zero.clone())))
                }));
            }
            for row in &rows[start..] {
                pivot_at[row[0].0] = usize::MAX;
            }
        }

        use crate::reference::PivotProducts;
        // A degree-d map stages 2d coefficients for d² products per entry.
        // Prime fields already have a native batch hook.
        let batch = match choice.pivot_products {
            PivotProducts::Automatic => self
                .values
                .first()
                .is_some_and(|v| v.extension_degree() != 2),
            PivotProducts::Direct => false,
            PivotProducts::Batch => true,
        };
        let mut eliminate =
            |pivot: &[(usize, F)], targets: &mut [Vec<(usize, F)>], fields: &mut WorkspacePart| {
                let pc = pivot[0].0;
                pivot_values.clear();
                pivot_values.extend(pivot.iter().map(|(_, v)| v.clone()));
                // The batch hook sizes its packed buffers from the whole pivot row.
                // Direct scaling can omit the entry that cancels at pos.
                let (to_scale, first_product) = if batch {
                    (pivot_values.as_slice(), 1)
                } else {
                    (&pivot_values[1..], 0)
                };
                for target in targets {
                    if let Some(pos) = find_at(target, pc) {
                        if target[pos].1.is_one() {
                            axpy(target, pivot, pos, &pivot_values[1..], merged);
                        } else {
                            products.clear();
                            scale_values(choice, to_scale, &target[pos].1, products, batch, fields);
                            axpy(target, pivot, pos, &products[first_product..], merged);
                        }
                    }
                }
            };

        let lookahead = match choice.pivot_window {
            PivotWindow::Automatic => usize::MAX,
            PivotWindow::Within(offset) => offset,
        };
        let mut dense_panel = None;
        let mut rank = 0;
        while let Some(first) = rows[rank..]
            .iter()
            .filter_map(|row| row.first().map(|e| e.0))
            .min()
        {
            let last = first.saturating_add(lookahead);
            let start = rank;
            while let Some((_, _, offset)) = rows[rank..]
                .iter()
                .enumerate()
                .filter_map(|(i, row)| {
                    let &(col, _) = row.first()?;
                    (col <= last).then_some((row.len(), col, i))
                })
                .min()
            {
                rows.swap(rank, rank + offset);
                let (pivots, unused) = rows.split_at_mut(rank + 1);
                let pivot = &mut pivots[rank];
                let value = &pivot[0].1;
                if !value.is_one() {
                    let inv = value
                        .inv()
                        .expect("SpFieldMatrix::rref: non-zero pivot must invert in a field");
                    scale_row(choice, pivot, &inv, batch, fields);
                }
                eliminate(pivot, unused, fields);
                rank += 1;
            }
            // Bound column-indexed scratch by the sparse input size.
            if rank - start > 1 && n <= self.nnz() {
                let (pivot_at, dense, zero) = dense_panel.get_or_insert_with(|| {
                    let zero = winner.unwrap_or(&self.values[0]).zero_like();
                    (vec![usize::MAX; n], vec![zero.clone(); n], zero)
                });
                reduce_panel(
                    choice,
                    &mut rows[..rank],
                    start,
                    pivot_at,
                    dense,
                    zero,
                    batch,
                    fields,
                );
            } else {
                for i in (start..rank).rev() {
                    let (earlier, rest) = rows.split_at_mut(i);
                    eliminate(&rest[0], earlier, fields);
                }
            }
        }
        rows[..rank].sort_unstable_by_key(|row| row[0].0);

        let nnz = rows.iter().map(Vec::len).sum();
        let mut row_ptr = Vec::with_capacity(m + 1);
        let mut col_idx = Vec::with_capacity(nnz);
        let mut values = Vec::with_capacity(nnz);
        row_ptr.push(0);
        for row in rows {
            for (c, v) in row.drain(..) {
                col_idx.push(c);
                values.push(v);
            }
            row_ptr.push(values.len());
        }

        Self {
            prepared: false,
            one_handle: Default::default(),
            products: Default::default(),
            rows: m,
            cols: n,
            row_ptr,
            col_idx,
            values,
        }
    }
}

impl<F: FiniteField> SpFieldMatrixCsc<F> {
    /// Creates a structurally empty CSC matrix.
    ///
    /// # Complexity
    ///
    /// O(cols).
    ///
    /// # Panics
    ///
    /// Panics if `cols + 1` overflows `usize`.
    pub fn zeros(rows: usize, cols: usize) -> Self {
        let offsets = cols
            .checked_add(1)
            .expect("SpFieldMatrixCsc::zeros: cols + 1 overflows usize");
        Self {
            rows,
            cols,
            col_ptr: vec![0; offsets],
            row_idx: Vec::new(),
            values: Vec::new(),
        }
    }

    /// Number of rows.
    #[inline]
    pub fn rows(&self) -> usize {
        self.rows
    }

    /// Number of columns.
    #[inline]
    pub fn cols(&self) -> usize {
        self.cols
    }

    /// Returns `(rows, cols)`.
    #[inline]
    pub fn shape(&self) -> (usize, usize) {
        (self.rows, self.cols)
    }

    /// Number of stored non-zero entries.
    #[inline]
    pub fn nnz(&self) -> usize {
        self.values.len()
    }

    /// Returns the value stored at `(row, col)`, or `F::zero()` if absent.
    ///
    /// # Panics
    ///
    /// Panics if `row >= self.rows()` or `col >= self.cols()`. Also panics
    /// on pure runtime-context fields with no zero witness when the queried
    /// cell is structurally zero — use [`ConstField`] if that matters.
    ///
    /// # Complexity
    ///
    /// O(log k) where k is the per-column non-zero count.
    pub fn get(&self, row: usize, col: usize) -> F {
        assert!(
            row < self.rows,
            "SpFieldMatrixCsc::get: row {row} out of bounds (rows={})",
            self.rows
        );
        assert!(
            col < self.cols,
            "SpFieldMatrixCsc::get: col {col} out of bounds (cols={})",
            self.cols
        );
        let start = self.col_ptr[col];
        let end = self.col_ptr[col + 1];
        let slice = &self.row_idx[start..end];
        match slice.binary_search(&row) {
            Ok(off) => self.values[start + off].clone(),
            Err(_) => zero_witness(&self.values),
        }
    }

    /// Iterates over the non-zero entries of column `col` as `(row, &value)`
    /// pairs in ascending row order.
    ///
    /// # Panics
    ///
    /// Panics if `col >= self.cols()`.
    ///
    /// # Complexity
    ///
    /// O(nnz_in_col).
    pub fn col_iter(&self, col: usize) -> impl ExactSizeIterator<Item = (usize, &F)> + '_ {
        assert!(
            col < self.cols,
            "SpFieldMatrixCsc::col_iter: col {col} out of bounds (cols={})",
            self.cols
        );
        let start = self.col_ptr[col];
        let end = self.col_ptr[col + 1];
        self.row_idx[start..end]
            .iter()
            .copied()
            .zip(self.values[start..end].iter())
    }

    /// Converts to CSR with the same shape.
    ///
    /// # Complexity
    ///
    /// O(nnz + rows + cols).
    pub fn to_csr(&self) -> SpFieldMatrix<F> {
        let nnz = self.values.len();
        let mut counts = vec![0usize; self.rows];
        for &r in &self.row_idx {
            counts[r] += 1;
        }
        let mut row_ptr = Vec::with_capacity(self.rows + 1);
        row_ptr.push(0);
        for i in 0..self.rows {
            row_ptr.push(row_ptr[i] + counts[i]);
        }
        let mut next = row_ptr.clone();
        let mut col_idx = vec![0usize; nnz];
        let mut values: Vec<F> = if nnz == 0 {
            Vec::new()
        } else {
            (0..nnz).map(|_| self.values[0].clone()).collect()
        };
        // Column-major scatter: columns are already in ascending order, so
        // within each row the emitted column indices come out sorted.
        for c in 0..self.cols {
            let start = self.col_ptr[c];
            let end = self.col_ptr[c + 1];
            for k in start..end {
                let r = self.row_idx[k];
                let pos = next[r];
                col_idx[pos] = c;
                values[pos] = self.values[k].clone();
                next[r] += 1;
            }
        }
        SpFieldMatrix {
            prepared: false,
            one_handle: Default::default(),
            products: Default::default(),
            rows: self.rows,
            cols: self.cols,
            row_ptr,
            col_idx,
            values,
        }
    }

    /// Materialises the dense counterpart.
    ///
    /// # Complexity
    ///
    /// O(rows · cols).
    pub fn to_dense(&self) -> FieldMatrix<F> {
        self.to_csr().to_dense()
    }

    /// Returns `(col_ptr, row_idx, values)`.
    #[inline]
    pub fn as_raw_parts(&self) -> (&[usize], &[usize], &[F]) {
        (&self.col_ptr, &self.row_idx, &self.values)
    }
}

impl<F: FiniteField> MatrixLike<F> for SpFieldMatrix<F> {
    type Owned = FieldMatrix<F>;

    #[inline]
    fn rows(&self) -> usize {
        SpFieldMatrix::rows(self)
    }

    #[inline]
    fn cols(&self) -> usize {
        SpFieldMatrix::cols(self)
    }

    #[inline]
    fn get(&self, row: usize, col: usize) -> F {
        SpFieldMatrix::get(self, row, col)
    }

    #[inline]
    fn transpose(&self) -> Self::Owned {
        SpFieldMatrix::transpose(self)
    }
}

impl<F: FiniteField> MatrixLike<F> for SpFieldMatrixCsc<F> {
    type Owned = FieldMatrix<F>;

    #[inline]
    fn rows(&self) -> usize {
        SpFieldMatrixCsc::rows(self)
    }

    #[inline]
    fn cols(&self) -> usize {
        SpFieldMatrixCsc::cols(self)
    }

    #[inline]
    fn get(&self, row: usize, col: usize) -> F {
        SpFieldMatrixCsc::get(self, row, col)
    }

    #[inline]
    fn transpose(&self) -> Self::Owned {
        self.to_dense().transpose()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::field::matrix::FieldMatrix;
    use crate::gf2m::{DvbT2Degree16, Gf2mWide, Poly11b};
    use crate::gfp::Fp;

    type F7 = Fp<7>;
    type F65521 = Fp<65521>;
    const M31: u64 = (1u64 << 31) - 1;

    type G8 = Gf2mWide<1, Poly11b>;

    use crate::field::test_random_matrix::{
        dense_random_fp_sparse, direct_rref_oracle_fp as direct_rref_reference_fp_shared,
        random_fp_vec, random_gf2m_wide_1_vec,
    };

    fn dense_random_fp<const P: u64>(
        rows: usize,
        cols: usize,
        density: f64,
        seed: u64,
    ) -> FieldMatrix<Fp<P>> {
        dense_random_fp_sparse::<P>(rows, cols, density, seed)
    }

    fn dense_random_g8(rows: usize, cols: usize, density: f64, seed: u64) -> FieldMatrix<G8> {
        use rand::{Rng, SeedableRng};
        let mut rng = rand::rngs::StdRng::seed_from_u64(seed);
        let mut m = FieldMatrix::<G8>::zeros(rows, cols);
        for r in 0..rows {
            for c in 0..cols {
                if rng.gen::<f64>() < density {
                    let w = (rng.gen::<u64>() & 0xFF).max(1);
                    m.set(r, c, G8::new([w]));
                }
            }
        }
        m
    }

    #[test]
    #[should_panic(expected = "rows + 1 overflows usize")]
    fn zeros_rejects_an_overflowing_row_count() {
        SpFieldMatrix::<F7>::zeros(usize::MAX, 1);
    }

    #[test]
    #[should_panic(expected = "cols + 1 overflows usize")]
    fn csc_zeros_rejects_an_overflowing_column_count() {
        SpFieldMatrixCsc::<F7>::zeros(1, usize::MAX);
    }

    #[test]
    fn test_roundtrip_from_dense_to_dense_fp7() {
        let m = dense_random_fp::<7>(5, 7, 0.4, 0xAAA);
        let s = SpFieldMatrix::from_dense(&m);
        assert_eq!(s.to_dense(), m);
    }

    #[test]
    fn test_roundtrip_from_dense_to_dense_fp65521() {
        let m = dense_random_fp::<65521>(4, 9, 0.3, 0xBBB);
        let s = SpFieldMatrix::from_dense(&m);
        assert_eq!(s.to_dense(), m);
    }

    #[test]
    fn test_roundtrip_from_dense_to_dense_m31() {
        let m = dense_random_fp::<M31>(8, 8, 0.2, 0xCCC);
        let s = SpFieldMatrix::from_dense(&m);
        assert_eq!(s.to_dense(), m);
    }

    #[test]
    fn test_roundtrip_from_dense_to_dense_g8() {
        let m = dense_random_g8(6, 10, 0.3, 0xDDD);
        let s = SpFieldMatrix::from_dense(&m);
        assert_eq!(s.to_dense(), m);
    }

    #[test]
    fn test_csr_csc_roundtrip_fp7() {
        let m = dense_random_fp::<7>(6, 5, 0.5, 0xE1);
        let csr = SpFieldMatrix::from_dense(&m);
        let csc = csr.to_csc();
        let csr_back = csc.to_csr();
        assert_eq!(csr, csr_back);
        assert_eq!(csc.to_dense(), m);
    }

    #[test]
    fn test_csr_csc_roundtrip_g8() {
        let m = dense_random_g8(7, 4, 0.4, 0xE2);
        let csr = SpFieldMatrix::from_dense(&m);
        let csc = csr.to_csc();
        assert_eq!(csc.to_dense(), m);
        assert_eq!(csc.to_csr(), csr);
    }

    #[test]
    fn test_matvec_matches_dense_fp7() {
        let m = dense_random_fp::<7>(8, 11, 0.3, 0x11);
        let s = SpFieldMatrix::from_dense(&m);
        let x = random_fp_vec::<7>(11, 0x22);
        assert_eq!(s.matvec(&x), m.matvec(&x));
    }

    #[test]
    fn test_matvec_matches_dense_fp65521() {
        let m = dense_random_fp::<65521>(6, 7, 0.25, 0x33);
        let s = SpFieldMatrix::from_dense(&m);
        let x = random_fp_vec::<65521>(7, 0x44);
        assert_eq!(s.matvec(&x), m.matvec(&x));
    }

    #[test]
    fn test_matvec_matches_dense_m31() {
        let m = dense_random_fp::<M31>(9, 13, 0.2, 0x55);
        let s = SpFieldMatrix::from_dense(&m);
        let x = random_fp_vec::<M31>(13, 0x66);
        assert_eq!(s.matvec(&x), m.matvec(&x));
    }

    #[test]
    fn test_matvec_matches_dense_g8() {
        let m = dense_random_g8(5, 12, 0.35, 0x77);
        let s = SpFieldMatrix::from_dense(&m);
        let x = random_gf2m_wide_1_vec::<Poly11b>(12, 0x88);
        assert_eq!(s.matvec(&x), m.matvec(&x));
    }

    #[test]
    fn test_matvec_transpose_matches_dense_fp7() {
        let m = dense_random_fp::<7>(6, 9, 0.4, 0x99);
        let s = SpFieldMatrix::from_dense(&m);
        let x = random_fp_vec::<7>(6, 0xAA);
        assert_eq!(s.matvec_transpose(&x), m.matvec_transpose(&x));
    }

    #[test]
    fn test_matvec_transpose_matches_dense_fp65521() {
        let m = dense_random_fp::<65521>(5, 8, 0.3, 0xBB);
        let s = SpFieldMatrix::from_dense(&m);
        let x = random_fp_vec::<65521>(5, 0xCC);
        assert_eq!(s.matvec_transpose(&x), m.matvec_transpose(&x));
    }

    #[test]
    fn test_matvec_transpose_matches_dense_m31() {
        let m = dense_random_fp::<M31>(7, 10, 0.25, 0xDD);
        let s = SpFieldMatrix::from_dense(&m);
        let x = random_fp_vec::<M31>(7, 0xEE);
        assert_eq!(s.matvec_transpose(&x), m.matvec_transpose(&x));
    }

    #[test]
    fn test_matvec_transpose_matches_dense_g8() {
        let m = dense_random_g8(4, 11, 0.35, 0xFF);
        let s = SpFieldMatrix::from_dense(&m);
        let x = random_gf2m_wide_1_vec::<Poly11b>(4, 0x101);
        assert_eq!(s.matvec_transpose(&x), m.matvec_transpose(&x));
    }

    #[test]
    fn test_matmat_matches_dense_fp7() {
        let a = dense_random_fp::<7>(5, 8, 0.3, 0x201);
        let b = dense_random_fp::<7>(8, 4, 0.5, 0x202);
        let s = SpFieldMatrix::from_dense(&a);
        let got = s.matmat(&b);
        let expected: FieldMatrix<F7> = (&a * &b).into();
        assert_eq!(got, expected);
    }

    #[test]
    fn test_matmat_matches_dense_fp65521() {
        let a = dense_random_fp::<65521>(4, 6, 0.25, 0x203);
        let b = dense_random_fp::<65521>(6, 3, 0.6, 0x204);
        let s = SpFieldMatrix::from_dense(&a);
        let expected: FieldMatrix<Fp<65521>> = (&a * &b).into();
        assert_eq!(s.matmat(&b), expected);
    }

    #[test]
    fn test_matmat_matches_dense_m31() {
        let a = dense_random_fp::<M31>(6, 7, 0.2, 0x205);
        let b = dense_random_fp::<M31>(7, 5, 0.4, 0x206);
        let s = SpFieldMatrix::from_dense(&a);
        let expected: FieldMatrix<Fp<M31>> = (&a * &b).into();
        assert_eq!(s.matmat(&b), expected);
    }

    #[test]
    fn test_matmat_matches_dense_g8() {
        let a = dense_random_g8(4, 6, 0.3, 0x207);
        let b = dense_random_g8(6, 5, 0.4, 0x208);
        let s = SpFieldMatrix::from_dense(&a);
        let expected: FieldMatrix<_> = (&a * &b).into();
        assert_eq!(s.matmat(&b), expected);
    }

    #[test]
    fn test_from_coo_sums_duplicates() {
        let s = SpFieldMatrix::<F7>::from_coo(
            2,
            2,
            [
                (0usize, 0usize, F7::new(2)),
                (0, 0, F7::new(3)),
                (1, 1, F7::new(1)),
            ],
        );
        assert_eq!(s.get(0, 0), F7::new(5));
        assert_eq!(s.get(1, 1), F7::new(1));
        assert_eq!(s.nnz(), 2);
    }

    #[test]
    fn test_from_coo_drops_zero_sum() {
        // 3 + 4 ≡ 0 (mod 7) — the (0, 0) cell must disappear.
        let s =
            SpFieldMatrix::<F7>::from_coo(2, 2, [(0usize, 0usize, F7::new(3)), (0, 0, F7::new(4))]);
        assert_eq!(s.nnz(), 0);
    }

    #[test]
    fn test_from_coo_drops_explicit_zeros() {
        let s =
            SpFieldMatrix::<F7>::from_coo(2, 2, [(0usize, 0usize, F7::new(0)), (1, 1, F7::new(2))]);
        assert_eq!(s.nnz(), 1);
    }

    #[test]
    fn test_from_coo_sorts_within_row() {
        let s = SpFieldMatrix::<F7>::from_coo(
            1,
            4,
            [
                (0usize, 3usize, F7::new(1)),
                (0, 0, F7::new(2)),
                (0, 2, F7::new(3)),
            ],
        );
        let (_rp, ci, _vs) = s.as_raw_parts();
        assert_eq!(ci, &[0, 2, 3]);
    }

    #[test]
    #[should_panic(expected = "out of bounds")]
    fn test_from_coo_oob_row_panics() {
        let _ = SpFieldMatrix::<F7>::from_coo(2, 2, [(5usize, 0usize, F7::new(1))]);
    }

    #[test]
    fn test_identity_matvec_fp7() {
        let id = SpFieldMatrix::<F7>::identity(5);
        let x = random_fp_vec::<7>(5, 0x301);
        assert_eq!(id.matvec(&x), x);
    }

    #[test]
    fn test_empty_0x0() {
        let s: SpFieldMatrix<F7> = SpFieldMatrix::zeros(0, 0);
        assert_eq!(s.shape(), (0, 0));
        assert_eq!(s.nnz(), 0);
        let d = s.to_dense();
        assert_eq!(d.shape(), (0, 0));
    }

    #[test]
    fn test_all_zero_mxn() {
        let s: SpFieldMatrix<F7> = SpFieldMatrix::zeros(4, 7);
        assert_eq!(s.shape(), (4, 7));
        assert_eq!(s.nnz(), 0);
        let d = s.to_dense();
        assert_eq!(d.shape(), (4, 7));
        for r in 0..4 {
            for c in 0..7 {
                assert_eq!(d.get(r, c), F7::new(0));
            }
        }
        let x = random_fp_vec::<7>(7, 0x401);
        let y = s.matvec(&x);
        assert_eq!(y.len(), 4);
        for i in 0..4 {
            assert!(y[i].is_zero());
        }
    }

    #[test]
    fn test_single_nonzero() {
        let s = SpFieldMatrix::<F7>::from_coo(3, 3, [(1usize, 2usize, F7::new(4))]);
        assert_eq!(s.nnz(), 1);
        assert_eq!(s.get(1, 2), F7::new(4));
        assert_eq!(s.get(0, 0), F7::new(0));
        let m = s.to_dense();
        assert_eq!(m.get(1, 2), F7::new(4));
        let s2 = SpFieldMatrix::from_dense(&m);
        assert_eq!(s2, s);
    }

    #[test]
    fn test_diagonal_only() {
        let mut m = FieldMatrix::<F7>::zeros(5, 5);
        for i in 0..5 {
            m.set(i, i, F7::new((i as u64 + 1) % 7));
        }
        let s = SpFieldMatrix::from_dense(&m);
        assert_eq!(s.nnz(), m.diag().iter().filter(|v| !v.is_zero()).count());
        assert_eq!(s.to_dense(), m);
    }

    #[test]
    fn test_fully_dense_stored_as_sparse() {
        let mut m = FieldMatrix::<F7>::zeros(3, 4);
        for r in 0..3 {
            for c in 0..4 {
                m.set(r, c, F7::new(((r * 7 + c + 1) as u64) % 7 + 1));
            }
        }
        let s = SpFieldMatrix::from_dense(&m);
        assert_eq!(s.nnz(), 3 * 4);
        assert_eq!(s.to_dense(), m);
        let x = random_fp_vec::<7>(4, 0x501);
        assert_eq!(s.matvec(&x), m.matvec(&x));
    }

    #[test]
    fn test_very_wide_matrix() {
        let n = 10_000usize;
        let s = SpFieldMatrix::<F7>::from_coo(
            1,
            n,
            [
                (0usize, 0usize, F7::new(1)),
                (0, n / 2, F7::new(2)),
                (0, n - 1, F7::new(3)),
            ],
        );
        assert_eq!(s.shape(), (1, n));
        let m = s.to_dense();
        assert_eq!(m.shape(), (1, n));
        let x = random_fp_vec::<7>(n, 0x601);
        assert_eq!(s.matvec(&x), m.matvec(&x));
    }

    #[test]
    fn test_very_tall_matrix() {
        let rows = 1000usize;
        let mut triplets = Vec::new();
        for r in 0..rows {
            triplets.push((r, r % 5, F7::new(((r as u64) % 6) + 1)));
        }
        let s = SpFieldMatrix::<F7>::from_coo(rows, 5, triplets);
        assert_eq!(s.shape(), (rows, 5));
        let m = s.to_dense();
        let x = random_fp_vec::<7>(5, 0x701);
        assert_eq!(s.matvec(&x), m.matvec(&x));
    }

    #[test]
    fn test_transpose_matches_dense_transpose() {
        let m = dense_random_fp::<7>(4, 6, 0.4, 0x801);
        let s = SpFieldMatrix::from_dense(&m);
        let t = s.transpose();
        assert_eq!(t, m.transpose());
    }

    #[test]
    fn test_matrixlike_transpose_csc_matches_dense() {
        let m = dense_random_fp::<7>(4, 5, 0.4, 0x802);
        let csc = SpFieldMatrix::from_dense(&m).to_csc();
        let t = <SpFieldMatrixCsc<F7> as MatrixLike<F7>>::transpose(&csc);
        assert_eq!(t, m.transpose());
    }

    #[test]
    fn test_matrixlike_csr_basic() {
        let m = dense_random_fp::<7>(3, 4, 0.4, 0x901);
        let s = SpFieldMatrix::from_dense(&m);
        assert_eq!(<SpFieldMatrix<F7> as MatrixLike<F7>>::rows(&s), 3);
        assert_eq!(<SpFieldMatrix<F7> as MatrixLike<F7>>::cols(&s), 4);
        for r in 0..3 {
            for c in 0..4 {
                assert_eq!(
                    <SpFieldMatrix<F7> as MatrixLike<F7>>::get(&s, r, c),
                    m.get(r, c)
                );
            }
        }
    }

    #[test]
    fn test_matrixlike_csc_basic() {
        let m = dense_random_fp::<65521>(3, 4, 0.4, 0x902);
        let s = SpFieldMatrix::from_dense(&m).to_csc();
        assert_eq!(
            <SpFieldMatrixCsc<F65521> as MatrixLike<F65521>>::rows(&s),
            3
        );
        assert_eq!(
            <SpFieldMatrixCsc<F65521> as MatrixLike<F65521>>::cols(&s),
            4
        );
        for r in 0..3 {
            for c in 0..4 {
                assert_eq!(
                    <SpFieldMatrixCsc<F65521> as MatrixLike<F65521>>::get(&s, r, c),
                    m.get(r, c)
                );
            }
        }
    }

    #[test]
    fn test_field_matrix_to_sparse_returns_csr() {
        let m = dense_random_fp::<7>(4, 5, 0.3, 0xA01);
        let s = m.to_sparse();
        assert_eq!(s.shape(), m.shape());
        assert_eq!(s.to_dense(), m);
    }

    fn sparse_from_dense_g8(m: &FieldMatrix<G8>) -> SpFieldMatrix<G8> {
        SpFieldMatrix::from_dense(m)
    }

    #[test]
    fn test_matmul_identity_left_fp7() {
        let id = SpFieldMatrix::<F7>::identity(4);
        let m = dense_random_fp::<7>(4, 5, 0.4, 0x1001);
        let a = SpFieldMatrix::from_dense(&m);
        assert_eq!(id.matmul(&a).to_dense(), m);
    }

    #[test]
    fn test_matmul_identity_right_fp7() {
        let m = dense_random_fp::<7>(5, 4, 0.4, 0x1002);
        let a = SpFieldMatrix::from_dense(&m);
        let id = SpFieldMatrix::<F7>::identity(4);
        assert_eq!(a.matmul(&id).to_dense(), m);
    }

    #[test]
    fn test_matmul_matches_dense_fp7() {
        let a_dense = dense_random_fp::<7>(5, 7, 0.3, 0x1100);
        let a = SpFieldMatrix::from_dense(&a_dense);
        for cols in [0, 1, 63, 64, 65] {
            let b_dense = dense_random_fp::<7>(7, cols, 0.4, 0x1101);
            let b = SpFieldMatrix::from_dense(&b_dense);
            let expected: FieldMatrix<F7> = (&a_dense * &b_dense).into();
            assert_eq!(a.matmul(&b).to_dense(), expected);
        }
    }

    #[test]
    fn test_matmul_matches_dense_fp65521() {
        let a_dense = dense_random_fp::<65521>(6, 5, 0.25, 0x1110);
        let b_dense = dense_random_fp::<65521>(5, 7, 0.35, 0x1111);
        let a = SpFieldMatrix::from_dense(&a_dense);
        let b = SpFieldMatrix::from_dense(&b_dense);
        let expected: FieldMatrix<F65521> = (&a_dense * &b_dense).into();
        assert_eq!(a.matmul(&b).to_dense(), expected);
    }

    #[test]
    fn test_matmul_matches_dense_m31() {
        let a_dense = dense_random_fp::<M31>(7, 6, 0.2, 0x1120);
        let b_dense = dense_random_fp::<M31>(6, 8, 0.3, 0x1121);
        let a = SpFieldMatrix::from_dense(&a_dense);
        let b = SpFieldMatrix::from_dense(&b_dense);
        let expected: FieldMatrix<Fp<M31>> = (&a_dense * &b_dense).into();
        assert_eq!(a.matmul(&b).to_dense(), expected);
    }

    #[test]
    fn test_matmul_matches_dense_g8() {
        let a_dense = dense_random_g8(4, 6, 0.3, 0x1130);
        let b_dense = dense_random_g8(6, 5, 0.4, 0x1131);
        let a = sparse_from_dense_g8(&a_dense);
        let b = sparse_from_dense_g8(&b_dense);
        let expected: FieldMatrix<G8> = (&a_dense * &b_dense).into();
        assert_eq!(a.matmul(&b).to_dense(), expected);
    }

    #[test]
    fn test_matmul_empty_inner() {
        let a = SpFieldMatrix::<F7>::zeros(3, 0);
        let b = SpFieldMatrix::<F7>::zeros(0, 4);
        let c = a.matmul(&b);
        assert_eq!(c.shape(), (3, 4));
        assert_eq!(c.nnz(), 0);
    }

    #[test]
    fn test_matmul_empty_rows() {
        let a = SpFieldMatrix::<F7>::zeros(0, 3);
        let b_dense = dense_random_fp::<7>(3, 5, 0.4, 0x1201);
        let b = SpFieldMatrix::from_dense(&b_dense);
        let c = a.matmul(&b);
        assert_eq!(c.shape(), (0, 5));
        assert_eq!(c.nnz(), 0);
    }

    #[test]
    fn test_matmul_empty_cols() {
        let a_dense = dense_random_fp::<7>(4, 3, 0.4, 0x1202);
        let a = SpFieldMatrix::from_dense(&a_dense);
        let b = SpFieldMatrix::<F7>::zeros(3, 0);
        let c = a.matmul(&b);
        assert_eq!(c.shape(), (4, 0));
        assert_eq!(c.nnz(), 0);
    }

    #[test]
    fn test_matmul_zero_drops_in_fp7() {
        // a = [[1, 1]], b = [[3], [4]]: c = [[3 + 4]] ≡ [[0]] (mod 7).
        let a =
            SpFieldMatrix::<F7>::from_coo(1, 2, [(0usize, 0usize, F7::new(1)), (0, 1, F7::new(1))]);
        let b =
            SpFieldMatrix::<F7>::from_coo(2, 1, [(0usize, 0usize, F7::new(3)), (1, 0, F7::new(4))]);
        let c = a.matmul(&b);
        assert_eq!(c.shape(), (1, 1));
        assert_eq!(c.nnz(), 0);
        assert_eq!(c.get(0, 0), F7::new(0));
    }

    #[test]
    fn test_matmul_canonical_csr_invariants() {
        let a_dense = dense_random_fp::<7>(6, 5, 0.4, 0x1301);
        let b_dense = dense_random_fp::<7>(5, 8, 0.5, 0x1302);
        let a = SpFieldMatrix::from_dense(&a_dense);
        let b = SpFieldMatrix::from_dense(&b_dense);
        let c = a.matmul(&b);
        let (rp, ci, vs) = c.as_raw_parts();
        assert_eq!(rp.len(), c.rows() + 1);
        for r in 0..c.rows() {
            let s = rp[r];
            let e = rp[r + 1];
            for w in s..e.saturating_sub(1) {
                assert!(ci[w] < ci[w + 1], "col_idx not strictly ascending");
            }
            for v in vs.iter().take(e).skip(s) {
                assert!(!v.is_zero(), "stored value must be non-zero");
            }
        }
    }

    #[test]
    #[should_panic(expected = "A.cols")]
    fn test_matmul_dim_mismatch_panics() {
        let a = SpFieldMatrix::<F7>::zeros(2, 3);
        let b = SpFieldMatrix::<F7>::zeros(4, 2);
        let _ = a.matmul(&b);
    }

    #[test]
    fn test_rref_identity_g8() {
        let id = SpFieldMatrix::<G8>::identity(5);
        let r = id.rref();
        assert_eq!(r, id);
    }

    #[test]
    fn test_rref_matches_dense_g8() {
        let a_dense = dense_random_g8(5, 7, 0.4, 0x2001);
        let a = sparse_from_dense_g8(&a_dense);
        let got = a.rref();
        let expected = a_dense.rref().0;
        assert_eq!(got.to_dense(), expected);
    }

    #[test]
    fn test_rref_matches_dense_g8_square() {
        let a_dense = dense_random_g8(6, 6, 0.35, 0x2002);
        let a = sparse_from_dense_g8(&a_dense);
        let got = a.rref();
        let expected = a_dense.rref().0;
        assert_eq!(got.to_dense(), expected);
    }

    #[test]
    fn test_rref_matches_dense_g8_tall() {
        let a_dense = dense_random_g8(8, 4, 0.3, 0x2003);
        let a = sparse_from_dense_g8(&a_dense);
        let got = a.rref();
        let expected = a_dense.rref().0;
        assert_eq!(got.to_dense(), expected);
    }

    #[test]
    fn test_rref_matches_dense_fp7() {
        let a_dense = dense_random_fp::<7>(5, 7, 0.4, 0x2010);
        let a = SpFieldMatrix::from_dense(&a_dense);
        let got = a.rref();
        let expected = a_dense.rref().0;
        assert_eq!(got.to_dense(), expected);
    }

    #[test]
    fn test_rref_matches_dense_fp65521() {
        let a_dense = dense_random_fp::<65521>(4, 6, 0.35, 0x2011);
        let a = SpFieldMatrix::from_dense(&a_dense);
        let got = a.rref();
        let expected = a_dense.rref().0;
        assert_eq!(got.to_dense(), expected);
    }
    type G16 = Gf2mWide<1, DvbT2Degree16>;

    fn dense_random_g16(rows: usize, cols: usize, density: f64, seed: u64) -> FieldMatrix<G16> {
        use rand::{Rng, SeedableRng};
        let mut rng = rand::rngs::StdRng::seed_from_u64(seed);
        let mut m = FieldMatrix::<G16>::zeros(rows, cols);
        for r in 0..rows {
            for c in 0..cols {
                if rng.gen::<f64>() < density {
                    let w = (rng.gen::<u64>() & 0xFFFF).max(1);
                    m.set(r, c, G16::new([w]));
                }
            }
        }
        m
    }

    #[test]
    fn test_rref_matches_dense_g16() {
        let a_dense = dense_random_g16(4, 6, 0.35, 0x2020);
        let a = SpFieldMatrix::from_dense(&a_dense);
        let got = a.rref();
        let expected = a_dense.rref().0;
        assert_eq!(got.to_dense(), expected);
    }

    #[test]
    fn test_rref_empty_matrix() {
        let a: SpFieldMatrix<F7> = SpFieldMatrix::zeros(0, 0);
        let r = a.rref();
        assert_eq!(r.shape(), (0, 0));
        assert_eq!(r.nnz(), 0);
    }

    #[test]
    fn test_rref_zero_rows() {
        let a: SpFieldMatrix<F7> = SpFieldMatrix::zeros(4, 3);
        let r = a.rref();
        assert_eq!(r.shape(), (4, 3));
        assert_eq!(r.nnz(), 0);
    }

    #[test]
    fn test_rref_canonical_csr_invariants() {
        let a_dense = dense_random_fp::<7>(6, 6, 0.4, 0x2101);
        let a = SpFieldMatrix::from_dense(&a_dense);
        let r = a.rref();
        let (rp, ci, vs) = r.as_raw_parts();
        assert_eq!(rp.len(), r.rows() + 1);
        for row in 0..r.rows() {
            let s = rp[row];
            let e = rp[row + 1];
            for w in s..e.saturating_sub(1) {
                assert!(ci[w] < ci[w + 1], "RREF col_idx not strictly ascending");
            }
            for v in vs.iter().take(e).skip(s) {
                assert!(!v.is_zero(), "RREF stored value must be non-zero");
            }
        }
    }

    #[test]
    fn test_rref_idempotent_g8() {
        let a_dense = dense_random_g8(5, 5, 0.4, 0x2200);
        let a = sparse_from_dense_g8(&a_dense);
        let r1 = a.rref();
        let r2 = r1.rref();
        assert_eq!(r1, r2);
    }

    #[test]
    fn test_rref_idempotent_fp7() {
        let a_dense = dense_random_fp::<7>(5, 6, 0.45, 0x2201);
        let a = SpFieldMatrix::from_dense(&a_dense);
        let r1 = a.rref();
        let r2 = r1.rref();
        assert_eq!(r1, r2);
    }

    fn direct_rref_reference_fp<const P: u64>(a: &FieldMatrix<Fp<P>>) -> FieldMatrix<Fp<P>> {
        direct_rref_reference_fp_shared::<P>(a)
    }

    /// Column-by-column Gauss–Jordan oracle over GF(2^8).
    #[cfg(test)]
    fn direct_rref_reference_g8(a: &FieldMatrix<G8>) -> FieldMatrix<G8> {
        let (m, n) = a.shape();
        let mut e = a.clone();
        let zero = G8::new([0]);
        let one = G8::new([1]);
        let mut next_pivot_row = 0usize;
        for col in 0..n {
            if next_pivot_row >= m {
                break;
            }
            let mut pivot_row: Option<usize> = None;
            for i in next_pivot_row..m {
                if e.get(i, col) != zero {
                    pivot_row = Some(i);
                    break;
                }
            }
            let Some(p) = pivot_row else {
                continue;
            };
            if p != next_pivot_row {
                for c in 0..n {
                    let tmp = e.get(next_pivot_row, c);
                    e.set(next_pivot_row, c, e.get(p, c));
                    e.set(p, c, tmp);
                }
            }
            let piv = e.get(next_pivot_row, col);
            if piv != one {
                let inv = piv.inv().unwrap();
                for c in 0..n {
                    let v = e.get(next_pivot_row, c) * inv;
                    e.set(next_pivot_row, c, v);
                }
            }
            for k in 0..m {
                if k == next_pivot_row {
                    continue;
                }
                let factor = e.get(k, col);
                if factor == zero {
                    continue;
                }
                for c in 0..n {
                    let v = e.get(k, c) - factor * e.get(next_pivot_row, c);
                    e.set(k, c, v);
                }
            }
            next_pivot_row += 1;
        }
        e
    }

    #[test]
    fn test_rref_markowitz_1x1_single_entry_fp7() {
        let a = SpFieldMatrix::<F7>::from_coo(1, 1, [(0usize, 0usize, F7::new(3))]);
        let r = a.rref();
        let expected = direct_rref_reference_fp(&a.to_dense());
        assert_eq!(r.to_dense(), expected);
    }

    #[test]
    fn test_rref_markowitz_tall_deficient_fp7() {
        let a_dense = dense_random_fp::<7>(8, 4, 0.3, 0x5CE1_BAE0);
        let a = SpFieldMatrix::from_dense(&a_dense);
        let r = a.rref();
        let expected = direct_rref_reference_fp(&a_dense);
        assert_eq!(r.to_dense(), expected);
    }

    #[test]
    fn test_rref_markowitz_wide_fp7() {
        let a_dense = dense_random_fp::<7>(4, 12, 0.25, 0x5CE1_BAE1);
        let a = SpFieldMatrix::from_dense(&a_dense);
        let r = a.rref();
        let expected = direct_rref_reference_fp(&a_dense);
        assert_eq!(r.to_dense(), expected);
    }

    /// Density `1/64`: one entry per row on average.
    #[test]
    fn test_rref_markowitz_word_boundary_n64_fp7() {
        let a_dense = dense_random_fp::<7>(64, 64, 1.0 / 64.0, 0x5CE1_BAE2);
        let a = SpFieldMatrix::from_dense(&a_dense);
        let r = a.rref();
        let expected = direct_rref_reference_fp(&a_dense);
        assert_eq!(r.to_dense(), expected);
    }

    #[test]
    fn test_rref_markowitz_word_boundary_n65_fp65521() {
        let a_dense = dense_random_fp::<65521>(65, 65, 0.05, 0x5CE1_BAE3);
        let a = SpFieldMatrix::from_dense(&a_dense);
        let r = a.rref();
        let expected = direct_rref_reference_fp(&a_dense);
        assert_eq!(r.to_dense(), expected);
    }

    #[test]
    fn test_rref_markowitz_sweep_fp7() {
        for seed in 0u64..32 {
            for &(rows, cols) in &[
                (0usize, 0usize),
                (1, 1),
                (3, 5),
                (5, 3),
                (8, 8),
                (15, 17),
                (24, 24),
            ] {
                for &density in &[0.0_f64, 0.05, 0.25, 0.5, 0.9] {
                    let a_dense = dense_random_fp::<7>(rows, cols, density, seed ^ 0xF1AB_CAFE);
                    let a = SpFieldMatrix::from_dense(&a_dense);
                    let got = a.rref();
                    let expected = direct_rref_reference_fp(&a_dense);
                    assert_eq!(
                        got.to_dense(),
                        expected,
                        "Markowitz RREF != direct reference @ seed={seed} rows={rows} cols={cols} density={density}"
                    );
                    let got2 = got.rref();
                    assert_eq!(got, got2);
                }
            }
        }
    }

    #[test]
    fn test_rref_markowitz_sweep_fp65521() {
        for seed in 0u64..16 {
            for &(rows, cols) in &[(4usize, 4usize), (8, 8), (16, 16), (8, 20)] {
                for &density in &[0.05_f64, 0.3, 0.7] {
                    let a_dense = dense_random_fp::<65521>(rows, cols, density, seed ^ 0xCAFE_F1AB);
                    let a = SpFieldMatrix::from_dense(&a_dense);
                    let got = a.rref();
                    let expected = direct_rref_reference_fp(&a_dense);
                    assert_eq!(
                        got.to_dense(),
                        expected,
                        "Markowitz RREF != direct reference @ seed={seed} rows={rows} cols={cols} density={density}"
                    );
                }
            }
        }
    }

    #[test]
    fn test_rref_markowitz_sweep_g8() {
        for seed in 0u64..16 {
            for &(rows, cols) in &[(4usize, 4usize), (8, 8), (12, 16)] {
                for &density in &[0.1_f64, 0.4, 0.8] {
                    let a_dense = dense_random_g8(rows, cols, density, seed ^ 0xBEEF_5CE1);
                    let a = sparse_from_dense_g8(&a_dense);
                    let got = a.rref();
                    let expected = direct_rref_reference_g8(&a_dense);
                    assert_eq!(
                        got.to_dense(),
                        expected,
                        "Markowitz RREF != direct reference @ seed={seed} rows={rows} cols={cols} density={density}"
                    );
                }
            }
        }
    }
}

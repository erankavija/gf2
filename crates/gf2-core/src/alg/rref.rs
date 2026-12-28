//! Reduced row echelon form over GF(2): [`BitMatrix::rref`] pivots in a fixed direction,
//! and [`ordered_column_elimination`] follows an explicit column preference
//! and returns the row transform that produced the reduced matrix.

use std::fmt;

use super::{aligned_capacity, aligned_words, alignment_bytes};
use crate::bitvec::packed_window;
use crate::field::ple::Permutation;
use crate::matrix::BitMatrix;
use crate::reference::{Choices, Ordinary};
use crate::BitVec;

/// A reduced row echelon form and its pivot information.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rref<M> {
    /// Matrix in reduced row echelon form.
    pub matrix: M,
    /// Number of pivots.
    pub rank: usize,
    /// Pivot columns in ascending order. Row `i` pivots at `pivot_cols[i]`.
    pub pivot_cols: Vec<usize>,
    /// Input row indices tracked through swaps and final row ordering.
    pub row_perm: Permutation,
}

/// Direction of the column search for each pivot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PivotOrder {
    /// Selects the leftmost independent columns.
    #[default]
    LeftToRight,
    /// Selects the rightmost independent columns.
    RightToLeft,
}

impl BitMatrix {
    /// Returns `(reduced_matrix, rank)` over GF(2), searching for pivots from
    /// left to right. Use [`Self::rref_with_metadata`] for the pivot columns
    /// and row permutation. See [`Self::rref_with_order`] for the cost.
    #[inline]
    pub fn rref(&self) -> (Self, usize) {
        if self.rows() == 0 || self.cols() == 0 {
            return (self.clone(), 0);
        }
        if self.fits_pivot_table() {
            return self.reduce_word_rows(PivotOrder::LeftToRight, |_, _, _| {});
        }
        let mut storage = Vec::new();
        let (work, rank) = EliminationRows::reduced(&mut storage, self);
        let stride = work.stride;
        (compact(storage, self, stride), rank)
    }

    /// Returns the left-to-right [`Self::rref`] together with ascending pivot
    /// columns and the row permutation tracked through elimination.
    #[inline]
    pub fn rref_with_metadata(&self) -> Rref<Self> {
        self.rref_with_order(PivotOrder::LeftToRight)
    }

    /// Reduces the matrix in the given pivot order. Each pivot is the first
    /// set bit of its row in search order. Both orders return ascending pivot columns.
    ///
    /// One-word rows fitting together in two vectors (the zero and pivot rows
    /// of the smallest combination table) use direct Gauss–Jordan elimination
    /// on a compact clone. [`Self::rref_with_schedule`] forces blocked elimination.
    ///
    /// Blocked M4RI elimination (`@/citation/AlbrechtBard2026`) clears a stripe
    /// of pivots with at most one row XOR per combination table and target row.
    /// A dense `m × n` matrix costs O(m² × ⌈n/64⌉) word operations.
    pub fn rref_with_order(&self, order: PivotOrder) -> Rref<BitMatrix> {
        if self.fits_pivot_table() {
            let mut row_perm: Vec<_> = (0..self.rows()).collect();
            let mut pivot_cols = Vec::with_capacity(self.rows().min(self.cols()));
            let (matrix, rank) = self.reduce_word_rows(order, |row, src, col| {
                row_perm.swap(row, src);
                pivot_cols.push(col);
            });
            if order == PivotOrder::RightToLeft {
                pivot_cols.reverse();
                row_perm[..rank].reverse();
            }
            return Rref {
                matrix,
                rank,
                pivot_cols,
                row_perm: Permutation::from_indices(row_perm),
            };
        }
        let (rows, cols) = (self.rows(), self.cols());
        let schedule = match order {
            PivotOrder::LeftToRight => TableSchedule::for_shape(rows, cols),
            PivotOrder::RightToLeft => TableSchedule::for_right_pivot(rows, cols),
        };
        self.rref_with_schedule(order, schedule)
    }

    /// Reduces the matrix with an explicit table schedule. Right-to-left
    /// elimination uses only `table_bits`.
    ///
    /// Costs O(m² × ⌈n/64⌉) word operations for dense `m × n` matrices,
    /// plus up to `2^table_bits` table-row XORs per table.
    pub fn rref_with_schedule(
        &self,
        order: PivotOrder,
        schedule: TableSchedule,
    ) -> Rref<BitMatrix> {
        self.rref_dispatch(Ordinary, order, schedule)
    }

    pub(crate) fn rref_dispatch(
        &self,
        choice: impl Choices,
        order: PivotOrder,
        schedule: TableSchedule,
    ) -> Rref<BitMatrix> {
        let m = self.rows();
        let n = self.cols();

        if m == 0 || n == 0 {
            return Rref {
                matrix: self.clone(),
                pivot_cols: Vec::new(),
                row_perm: Permutation::identity(m),
                rank: 0,
            };
        }

        let mut storage = Vec::new();
        let mut work = EliminationRows::from_matrix(&mut storage, self);
        let mut row_perm: Vec<_> = (0..m).collect();
        let swap = |a, b| row_perm.swap(a, b);
        let mut pivot_cols = if order == PivotOrder::RightToLeft {
            blocked_rows::<false>(choice, &mut work, n, |i| n - 1 - i, schedule.bits(), swap)
        } else {
            ascending_elimination(choice, &mut work, n, schedule, swap)
        };
        let rank = pivot_cols.len();
        if order == PivotOrder::RightToLeft {
            pivot_cols.reverse();
            row_perm[..rank].reverse();
            for row in 0..rank / 2 {
                work.swap_rows(row, rank - row - 1);
            }
        }
        let stride = work.stride;
        Rref {
            matrix: compact(storage, self, stride),
            pivot_cols,
            row_perm: Permutation::from_indices(row_perm),
            rank,
        }
    }

    /// Returns the dimension of the row space, at the cost of one reduction.
    /// Uses the same layout as [`Self::rref_with_order`]. For an explicit
    /// blocked schedule, take the rank from [`Self::rref_with_schedule`].
    pub fn rank(&self) -> usize {
        if self.rows() == 0 || self.cols() == 0 {
            return 0;
        }
        if self.fits_pivot_table() {
            return self
                .reduce_word_rows(PivotOrder::LeftToRight, |_, _, _| {})
                .1;
        }
        EliminationRows::reduced(&mut Vec::new(), self).1
    }

    fn fits_pivot_table(&self) -> bool {
        self.stride_words() == 1 && self.rows() <= 2 * vector_words()
    }

    fn reduce_word_rows(
        &self,
        order: PivotOrder,
        mut record_pivot: impl FnMut(usize, usize, usize),
    ) -> (Self, usize) {
        let rows = self.rows();
        let mut words = self.row_words_block(0, rows).to_vec();
        let mut rank = 0;
        for i in 0..self.cols() {
            if rank == rows {
                break;
            }
            let col = match order {
                PivotOrder::LeftToRight => i,
                PivotOrder::RightToLeft => self.cols() - 1 - i,
            };
            let mask = 1 << col;
            let Some(src) = (rank..rows).find(|&r| words[r] & mask != 0) else {
                continue;
            };
            words.swap(rank, src);
            record_pivot(rank, src, col);
            let pivot = words[rank];
            for (r, word) in words.iter_mut().enumerate() {
                if r != rank && *word & mask != 0 {
                    *word ^= pivot;
                }
            }
            rank += 1;
        }
        if order == PivotOrder::RightToLeft {
            words[..rank].reverse();
        }
        (Self::from_row_words(rows, self.cols(), words), rank)
    }

    /// Returns a basis of the right null space, one vector per free column
    /// in ascending order. Each vector sets its own free coordinate to one.
    pub fn nullspace(&self) -> Vec<BitVec> {
        let reduced = self.rref_with_metadata();
        let mut pivots = reduced.pivot_cols.iter().copied().peekable();
        let mut basis = Vec::with_capacity(self.cols() - reduced.rank);
        for free in 0..self.cols() {
            if pivots.next_if_eq(&free).is_some() {
                continue;
            }
            let mut vector = BitVec::zeros(self.cols());
            vector.set(free, true);
            for (row, &pivot) in reduced.pivot_cols.iter().enumerate() {
                vector.set(pivot, reduced.matrix.get(row, free));
            }
            basis.push(vector);
        }
        basis
    }
}

/// Runs [`BitMatrix::rref`] with one table of `block_size` pivots per stripe, clamped to
/// `1..=10`; `block_size = 1` eliminates one pivot per stripe.
#[doc(hidden)]
#[cfg(any(test, feature = "test-support"))]
pub fn rref_with_block_size_for_test(
    matrix: &BitMatrix,
    order: PivotOrder,
    block_size: usize,
) -> Rref<BitMatrix> {
    matrix.rref_with_schedule(order, TableSchedule::new(block_size, 0))
}

/// Pivot-stripe schedule of the blocked GF(2) elimination behind [`BitMatrix::rref`],
/// [`BitMatrix::ple`], [`BitMatrix::inv`] and [`ordered_column_elimination`].
///
/// A table holds the combinations of up to `table_bits` pivot rows. Ascending
/// elimination can fuse several tables, each covering `table_bits` consecutive
/// columns. The table count per ascending stripe is bounded by `table_bytes`,
/// one 64-column window and the eight tables of one row update, with a minimum
/// of one table. Right pivots and ordered elimination use one full-width
/// table per stripe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TableSchedule {
    /// Pivots per combination table, clamped to `1..=10`.
    pub table_bits: usize,
    /// Byte budget for the tables of one stripe.
    pub table_bytes: usize,
}

impl TableSchedule {
    /// Creates a schedule with `table_bits` pivots per table and a
    /// `table_bytes` budget per stripe.
    pub fn new(table_bits: usize, table_bytes: usize) -> Self {
        Self {
            table_bits,
            table_bytes,
        }
    }

    /// The default for left-pivot [`BitMatrix::rref`] and blocked inversion, from the
    /// matrix shape and detected per-core caches.
    ///
    /// With rows of `r = 8·⌈cols/64⌉` bytes, `table_bits` is the `b ≤ 10`
    /// minimising `(2^b + rows) / b`, the table builds plus row applications
    /// per pivot, capped so that one stripe's tables fit the cache level above
    /// the one the rows live in. Rows within L2 get two full-width tables of
    /// `r · 2^b` bytes, bounded together by L1d, so every data-dependent
    /// table read hits L1d while the rows stream from L2. Rows beyond L2 get
    /// the L2 capacity per stripe and `b` capped so that the fused maximum of
    /// tables fits it. The 2026-12-07 benchmark-window sweep of
    /// `experiments/elimination-schedule` recorded on @/issue/6b6e0658
    /// motivated this rule.
    pub fn for_shape(rows: usize, cols: usize) -> Self {
        Self::for_caches(rows, cols, crate::tuning::host_caches())
    }

    fn for_caches(rows: usize, cols: usize, caches: crate::compute::HostCaches) -> Self {
        let row_bytes = cols.div_ceil(64) * 8;
        let count_bits = Self::count_bits(rows);
        if rows.saturating_mul(row_bytes) <= caches.l2 {
            let bits = count_bits.min(Self::cache_bits(2, row_bytes, caches.l1d));
            Self::new(bits, 2 * (row_bytes << bits))
        } else {
            let bits = count_bits.min(Self::cache_bits(FUSED_SOURCES, row_bytes, caches.l2));
            Self::new(bits, caches.l2)
        }
    }

    /// The default schedule for right-to-left [`BitMatrix::rref_with_order`], motivated by the
    /// 2026-12-08 shape sweep on @/issue/6b6e0658.
    ///
    /// One full-width table stays resident while all rows stream through it
    /// once per stripe. The width is the smallest `b` in `1..=10` minimising
    /// `(2^b + rows) / b`, capped so one table fits in a quarter of L2, with
    /// a minimum width of one. `table_bytes` is the size of that one table,
    /// `8·⌈cols/64⌉·2^b` bytes.
    pub fn for_right_pivot(rows: usize, cols: usize) -> Self {
        Self::for_right_pivot_with_caches(rows, cols, crate::tuning::host_caches())
    }

    fn for_right_pivot_with_caches(
        rows: usize,
        cols: usize,
        caches: crate::compute::HostCaches,
    ) -> Self {
        let row_bytes = cols.div_ceil(64) * 8;
        let bits = Self::count_bits(rows).min(Self::cache_bits(1, row_bytes, caches.l2 / 4));
        Self::new(bits, row_bytes << bits)
    }

    fn for_augmented_rows(rows: usize, cols: usize, caches: crate::compute::HostCaches) -> Self {
        let row_bytes = 8 * (cols.div_ceil(64) + rows.div_ceil(64));
        let limit = Self::cache_bits(2, row_bytes, caches.l2);
        let bits = Self::min_cost_bits(limit, |b| {
            let table = (row_bytes as u128) << b;
            let spill = table.saturating_sub(caches.l1d as u128);
            3 * (row_bytes as u128 * rows as u128 + table) + 2 * spill
        });
        Self::new(bits, row_bytes << bits)
    }

    /// The default for [`BitMatrix::ple`], from the trailing-row count and
    /// detected per-core caches; fitted to the fused-table sweep on @/issue/bdb6ade1.
    ///
    /// A stripe of `t` fused tables of `b` pivots builds about `t·2^b` table
    /// rows and passes once over the trailing rows, whose count falls from
    /// `m` to `m − min(m, n)` and averages `a = m − min(m, n)/2`. The width
    /// is the smallest `b ≤ 10` minimising `(2^b + a/t) / b`, capped so that
    /// `t` full-width tables of `r·2^b` bytes fit the capacity `C` and
    /// `t·b ≤ 64`; rows have `r = 8·⌈n/64⌉` bytes. The count comes from
    /// the cache tiers:
    ///
    /// - A pair with `C = L1d`, budgeted at two tables, is the start.
    /// - If the rows plus the pair fit L2 and the pair's fused count reaches
    ///   the source limit `min(8, 64/b)` on the suffix of the last pivot
    ///   under consecutive dense pivots, one table with `C = L1d` and a zero
    ///   budget, so later stripes never fuse.
    /// - Otherwise, if the rows plus the pair fit L2, the pair.
    /// - Beyond that, four tables budgeted with `C = L2`. Each source table
    ///   costs one suffix read, and a streamed destination row costs a read
    ///   and a writeback across each of the L1d–L2 and L2–outer interfaces,
    ///   so four sources balance one destination pass.
    ///
    /// The tiers choose one, two or four tables. Where the rows fit L2 beside
    /// a pair that never reaches the source limit, the pair stays although a
    /// three-table first stripe can be faster: on two-word rows the pair at
    /// width 4 fuses at most four tables on the one-word suffix. Such shapes
    /// take an explicit schedule through [`BitMatrix::ple_with_schedule`].
    pub fn for_trailing_rows(rows: usize, cols: usize) -> Self {
        Self::for_trailing_rows_with_caches(rows, cols, crate::tuning::host_caches())
    }

    fn for_trailing_rows_with_caches(
        rows: usize,
        cols: usize,
        caches: crate::compute::HostCaches,
    ) -> Self {
        let words = cols.div_ceil(64);
        let row_bytes = words * 8;
        let pivots = rows.min(cols);
        let doubled_mean = 2 * rows as u128 - pivots as u128;
        let tier = |tables: usize, capacity: usize| {
            let bits = Self::shared_count_bits(doubled_mean, 2 * tables as u128)
                .min(Self::cache_bits(tables, row_bytes, capacity))
                .min(64 / tables);
            let budget = if tables == 1 {
                0
            } else {
                tables * (row_bytes << bits)
            };
            Self::new(bits, budget)
        };
        let pair = tier(2, caches.l1d);
        if rows
            .saturating_mul(row_bytes)
            .saturating_add(pair.table_bytes)
            > caches.l2
        {
            return tier(STREAMED_SOURCES, caches.l2);
        }
        let last_suffix = words - pivots.saturating_sub(1) / 64;
        if pair.tables(last_suffix) == pair.source_limit() {
            tier(1, caches.l1d)
        } else {
            pair
        }
    }

    fn count_bits(rows: usize) -> usize {
        Self::shared_count_bits(rows as u128, 1)
    }

    /// The smallest `b` in `1..=10` minimising `(2^b + rows / tables) / b`.
    fn shared_count_bits(rows: u128, tables: u128) -> usize {
        Self::min_cost_bits(10, |b| (tables << b) + rows)
    }

    /// Compare costs per pivot exactly, preferring the narrower stripe on ties.
    fn min_cost_bits(limit: usize, stripe_cost: impl Fn(usize) -> u128) -> usize {
        (1..=limit)
            .min_by(|&a, &b| (stripe_cost(a) * b as u128).cmp(&(stripe_cost(b) * a as u128)))
            .unwrap_or(1)
    }

    fn cache_bits(tables: usize, row_bytes: usize, capacity: usize) -> usize {
        let bytes_per_table = capacity / tables;
        (1..=10)
            .rev()
            .find(|&bits| row_bytes <= bytes_per_table >> bits)
            .unwrap_or(1)
    }

    fn bits(self) -> usize {
        self.table_bits.clamp(1, 10)
    }

    /// Tables per ascending stripe whose table rows hold `suffix_words` words:
    /// as many as `table_bytes` holds, at least one and at most the fused
    /// maximum for `table_bits`.
    pub fn tables(self, suffix_words: usize) -> usize {
        let table_bytes = (suffix_words.max(1) * 8) << self.bits();
        (self.table_bytes / table_bytes).clamp(1, self.source_limit())
    }

    fn source_limit(self) -> usize {
        (64 / self.bits()).min(FUSED_SOURCES)
    }
}

/// Measured in words so the scalar layout has unit stride alignment.
fn vector_words() -> usize {
    #[cfg(feature = "simd")]
    if let Some(bundle) = crate::simd::maybe_simd() {
        return bundle.vector_words;
    }
    1
}

/// Gathers padded single words directly into the result to avoid a shrinking
/// reallocation. Other strides reuse the working allocation.
fn compact(mut storage: Vec<u64>, matrix: &BitMatrix, stride: usize) -> BitMatrix {
    let rows = matrix.rows();
    let words = matrix.stride_words();
    let offset = storage.len() - rows * stride;
    if words == stride {
        if offset != 0 {
            storage.copy_within(offset.., 0);
        }
    } else if words == 1 {
        let data = storage[offset..]
            .chunks_exact(stride)
            .map(|row| row[0])
            .collect();
        return BitMatrix::from_row_words(rows, matrix.cols(), data);
    } else {
        for row in 0..rows {
            let from = offset + row * stride;
            storage.copy_within(from..from + words, row * words);
        }
    }
    storage.truncate(rows * words);
    if storage.capacity() != storage.len() {
        storage.shrink_to_fit();
    }
    BitMatrix::from_row_words(rows, matrix.cols(), storage)
}

pub(super) struct EliminationRows<'a> {
    data: &'a mut [u64],
    rows: usize,
    cols: usize,
    stride: usize,
    alignment: usize,
}

impl<'a> EliminationRows<'a> {
    fn new(
        storage: &'a mut Vec<u64>,
        rows: usize,
        cols: usize,
        fill: impl FnOnce(&mut Vec<u64>, usize, usize),
    ) -> Self {
        let alignment = vector_words();
        let stride = cols.div_ceil(64).next_multiple_of(alignment);
        let len = rows
            .checked_mul(stride)
            .expect("elimination matrix too large");
        let required = aligned_capacity(len, alignment);
        if storage.capacity() < required {
            *storage = Vec::with_capacity(required);
        } else {
            storage.clear();
        }
        let offset = storage.as_ptr().align_offset(alignment_bytes(alignment));
        fill(storage, offset, stride);
        let data = &mut storage[offset..];
        debug_assert_eq!(data.len(), len);
        #[cfg(test)]
        tests::observe_layout(data, stride, true);
        Self {
            data,
            rows,
            cols,
            stride,
            alignment,
        }
    }

    // Inlined into each instance of its generic caller.
    #[inline(always)]
    pub(super) fn zeroed(storage: &'a mut Vec<u64>, rows: usize, cols: usize) -> Self {
        Self::new(storage, rows, cols, |data, offset, stride| {
            data.resize(offset + rows * stride, 0);
        })
    }

    fn from_matrix(storage: &'a mut Vec<u64>, matrix: &BitMatrix) -> Self {
        let rows = matrix.rows();
        Self::new(storage, rows, matrix.cols(), |data, offset, stride| {
            let words = matrix.stride_words();
            if stride == words {
                data.resize(offset, 0);
                data.extend_from_slice(matrix.row_words_block(0, rows));
            } else if words == 1 {
                data.resize(offset + rows * stride, 0);
                let input = matrix.row_words_block(0, rows);
                for (row, &word) in data[offset..].chunks_exact_mut(stride).zip(input) {
                    row[0] = word;
                }
            } else {
                data.resize(offset, 0);
                for row in 0..rows {
                    data.extend_from_slice(matrix.row_words(row));
                    data.resize(data.len() + (stride - words), 0);
                }
            }
        })
    }

    fn reduced(storage: &'a mut Vec<u64>, matrix: &BitMatrix) -> (Self, usize) {
        let mut work = Self::from_matrix(storage, matrix);
        let schedule = TableSchedule::for_shape(matrix.rows(), matrix.cols());
        let rank = ascending_rank(Ordinary, &mut work, matrix.cols(), schedule);
        (work, rank)
    }

    pub(super) fn row_words_mut(&mut self, row: usize) -> &mut [u64] {
        &mut self.data[row * self.stride..][..self.stride]
    }

    pub(super) fn row_words(&self, row: usize) -> &[u64] {
        &self.data[row * self.stride..][..self.stride]
    }

    fn row_words_block_mut(&mut self, start: usize, count: usize) -> &mut [u64] {
        &mut self.data[start * self.stride..][..count * self.stride]
    }

    fn get_unchecked(&self, row: usize, col: usize) -> bool {
        self.data[row * self.stride + col / 64] & (1 << (col % 64)) != 0
    }

    fn swap_rows(&mut self, a: usize, b: usize) {
        if a != b {
            let (left, right) = self.data.split_at_mut(a.max(b) * self.stride);
            left[a.min(b) * self.stride..][..self.stride]
                .swap_with_slice(&mut right[..self.stride]);
        }
    }

    fn row_xor_from(&mut self, dst: usize, src: usize, first: usize) {
        debug_assert_ne!(dst, src);
        crate::matrix::xor_row_from(self.data, self.stride, dst, src, first);
    }
}

fn blocked_elimination<const ASCENDING: bool>(
    choice: impl Choices,
    matrix: &mut BitMatrix,
    cols: usize,
    column_at: impl Fn(usize) -> usize,
    block_size: usize,
    record_swap: impl FnMut(usize, usize),
) -> Vec<usize> {
    let rows = matrix.rows();
    let mut work = EliminationRows {
        rows,
        cols: matrix.cols(),
        stride: matrix.stride_words(),
        alignment: 1,
        data: matrix.row_words_block_mut(0, rows),
    };
    blocked_rows::<ASCENDING>(choice, &mut work, cols, column_at, block_size, record_swap)
}

/// For ascending columns the pivot row is zero before its pivot, so updates
/// may skip whole leading words. An arbitrary order updates the entire row.
fn blocked_rows<const ASCENDING: bool>(
    choice: impl Choices,
    work: &mut EliminationRows<'_>,
    cols: usize,
    column_at: impl Fn(usize) -> usize,
    block_size: usize,
    mut record_swap: impl FnMut(usize, usize),
) -> Vec<usize> {
    let block_size = block_size.clamp(1, 10);
    let mut update = SingleTableUpdate::new(choice, work.stride);
    let mut pivots = Vec::new();
    let mut next = 0;
    while pivots.len() < work.rows && next < cols {
        let block_start = pivots.len();
        while pivots.len() < work.rows && next < cols && pivots.len() - block_start < block_size {
            let col = column_at(next);
            next += 1;
            let row = pivots.len();
            if !collect_pivot::<ASCENDING>(work, block_start, col, &mut pivots, &mut record_swap)
                && ASCENDING
                && row <= work.rows.saturating_mul(3) / 4
                && !tail_has_nonzero_from(work, row, next)
            {
                next = cols;
            }
        }
        let block = &pivots[block_start..];
        if let Some(&first) = block.first() {
            update.eliminate(
                work,
                block_start,
                block,
                if ASCENDING { first / 64 } else { 0 },
            );
        }
    }
    pivots
}

/// Extends the identity on the stripe's pivot columns if `col` is independent.
#[inline]
fn collect_pivot<const ASCENDING: bool>(
    work: &mut EliminationRows<'_>,
    start: usize,
    col: usize,
    pivots: &mut Vec<usize>,
    record_swap: &mut impl FnMut(usize, usize),
) -> bool {
    let row = pivots.len();
    let block = &pivots[start..];
    let Some(src) = find_block_pivot::<ASCENDING>(work, start, row, col, block) else {
        return false;
    };
    adopt_pivot::<ASCENDING>(work, start, src, col, pivots, record_swap);
    true
}

/// [`collect_pivot`] while the stripe's pivots are the columns `lo..col`.
/// Their rows are an identity there, so one window read of a candidate row
/// names every pivot row it adds.
#[inline]
fn collect_run_pivot(
    work: &mut EliminationRows<'_>,
    start: usize,
    lo: usize,
    col: usize,
    pivots: &mut Vec<usize>,
    record_swap: &mut impl FnMut(usize, usize),
) {
    let run = !(u64::MAX << (col - lo));
    let found = (pivots.len()..work.rows).find(|&row| {
        let mut pending = packed_window(work.row_words(row), lo) & run;
        while pending != 0 {
            let offset = pending.trailing_zeros() as usize;
            pending &= pending - 1;
            work.row_xor_from(row, start + offset, (lo + offset) / 64);
        }
        work.get_unchecked(row, col)
    });
    if let Some(src) = found {
        adopt_pivot::<true>(work, start, src, col, pivots, record_swap);
    }
}

/// Moves pivot row `src` to the stripe's next row and clears `col` from the
/// stripe's earlier rows.
#[inline(always)]
fn adopt_pivot<const ASCENDING: bool>(
    work: &mut EliminationRows<'_>,
    start: usize,
    src: usize,
    col: usize,
    pivots: &mut Vec<usize>,
    record_swap: &mut impl FnMut(usize, usize),
) {
    let row = pivots.len();
    let block = &pivots[start..];
    if src != row {
        work.swap_rows(src, row);
        record_swap(src, row);
    }
    for (offset, &pivot) in block.iter().enumerate() {
        let earlier = start + offset;
        if work.get_unchecked(earlier, col) {
            work.row_xor_from(earlier, row, if ASCENDING { pivot / 64 } else { 0 });
        }
    }
    pivots.push(col);
}

/// Reduces the leading columns in place and returns their rank.
pub(super) fn ascending_rank(
    choice: impl Choices,
    work: &mut EliminationRows<'_>,
    cols: usize,
    schedule: TableSchedule,
) -> usize {
    ascending_elimination(choice, work, cols, schedule, |_, _| {}).len()
}

/// Eliminates over the columns `0..cols` in ascending order with `schedule`.
///
/// Reduced stripe rows give identity columns at the pivots. A window of
/// destination bits therefore indexes all its tables directly.
fn ascending_elimination(
    choice: impl Choices,
    work: &mut EliminationRows<'_>,
    cols: usize,
    schedule: TableSchedule,
    record_swap: impl FnMut(usize, usize),
) -> Vec<usize> {
    let bits = schedule.bits();
    if schedule.tables(work.stride) == 1 {
        return blocked_rows::<true>(choice, work, cols, |i| i, bits, record_swap);
    }
    fused_elimination(choice, work, cols, schedule, record_swap)
}

/// The several-table stripes of [`ascending_elimination`], kept out of line
/// so that its single-table path compiles as it would alone.
#[inline(never)]
fn fused_elimination(
    choice: impl Choices,
    work: &mut EliminationRows<'_>,
    cols: usize,
    schedule: TableSchedule,
    mut record_swap: impl FnMut(usize, usize),
) -> Vec<usize> {
    let bits = schedule.bits();
    let rows = work.rows;
    let stride = work.stride;
    let xor_table_rows = crate::kernels::ops::bind_xor_table_rows(choice, stride);
    let mut storage = Vec::new();
    let mut pivots = Vec::new();
    let mut next = 0;
    while pivots.len() < rows && next < cols {
        let start = pivots.len();
        let lo = next;
        let first_word = lo / 64;
        let suffix = stride - first_word;
        let table_stride = suffix.next_multiple_of(work.alignment);
        let capacity = bits * schedule.tables(table_stride);
        let end = cols.min(lo.saturating_add(capacity));
        while pivots.len() < rows && next < end {
            if pivots.len() - start == next - lo {
                collect_run_pivot(work, start, lo, next, &mut pivots, &mut record_swap);
            } else {
                collect_pivot::<true>(work, start, next, &mut pivots, &mut record_swap);
            }
            next += 1;
        }
        let stripe = start..pivots.len();
        if !stripe.is_empty() {
            let entries = 1usize << bits;
            let groups = (next - lo).div_ceil(bits);
            let tables = aligned_words(
                &mut storage,
                (groups << bits) * table_stride,
                work.alignment,
            );
            for table in tables.chunks_exact_mut(entries * table_stride) {
                #[cfg(test)]
                tests::observe_layout(table, table_stride, false);
                table[..table_stride].fill(0);
            }
            let mut pivot_mask = 0;
            let extend = extend_kernel(choice, table_stride);
            for (row, &col) in stripe.clone().zip(&pivots[stripe.clone()]) {
                let pos = col - lo;
                pivot_mask |= 1u64 << pos;
                let group = pos / bits;
                let table = &mut tables[group * entries * table_stride..][..entries * table_stride];
                extend_table_suffix(
                    extend,
                    table,
                    table_stride,
                    pos % bits,
                    &work.row_words(row)[first_word..],
                );
            }
            for block in [0..start, stripe.end..rows] {
                let rows = work.row_words_block_mut(block.start, block.len());
                xor_table_rows(
                    rows,
                    stride,
                    lo,
                    first_word,
                    pivot_mask,
                    tables,
                    table_stride,
                    bits,
                    groups,
                );
            }
        }
        if next - lo > stripe.len()
            && pivots.len() <= rows.saturating_mul(3) / 4
            && !tail_has_nonzero_from(work, pivots.len(), next)
        {
            next = cols;
        }
    }
    pivots
}

/// Setting `bit` adds `pivot` to each combination of lower bits.
#[inline]
pub(super) fn extend_table(kernel: ExtendKernel, table: &mut [u64], bit: usize, pivot: &[u64]) {
    extend_table_suffix(kernel, table, pivot.len(), bit, pivot);
}

/// The kernel for tables of `words`-word rows, resolved once per loop of
/// extensions.
pub(super) type ExtendKernel = Option<gf2_kernels_simd::ExtendTableRowsFn>;

#[inline]
pub(super) fn extend_kernel(choice: impl Choices, words: usize) -> ExtendKernel {
    crate::kernels::ops::extend_table_kernel(choice, words)
}

#[inline]
fn extend_table_suffix(
    kernel: ExtendKernel,
    table: &mut [u64],
    words: usize,
    bit: usize,
    pivot: &[u64],
) {
    crate::kernels::ops::extend_table_rows(kernel, table, words, bit, pivot);
}

fn tail_has_nonzero_from(work: &EliminationRows<'_>, start_row: usize, start_col: usize) -> bool {
    if start_row >= work.rows || start_col >= work.cols {
        return false;
    }

    let start_word = start_col / 64;
    let start_mask = !0u64 << (start_col & 63);
    for row in start_row..work.rows {
        let words = work.row_words(row);
        if words[start_word] & start_mask != 0 {
            return true;
        }
        if words[start_word + 1..].iter().any(|&word| word != 0) {
            return true;
        }
    }
    false
}

/// Reduces candidate rows against earlier pivots before testing their column bit.
/// Outlining this search keeps the consecutive-pivot loop compact.
#[inline(never)]
fn find_block_pivot<const ASCENDING: bool>(
    work: &mut EliminationRows<'_>,
    start: usize,
    start_row: usize,
    col: usize,
    pivots: &[usize],
) -> Option<usize> {
    for row in start_row..work.rows {
        for (offset, &pivot_col) in pivots.iter().enumerate() {
            if work.get_unchecked(row, pivot_col) {
                work.row_xor_from(
                    row,
                    start + offset,
                    if ASCENDING { pivot_col / 64 } else { 0 },
                );
            }
        }
        if work.get_unchecked(row, col) {
            return Some(row);
        }
    }
    None
}

/// Tables one stripe update reads, the bound of
/// [`gf2_kernels_simd::XorTableRowsFn`].
const FUSED_SOURCES: usize = 8;

/// Fused tables of a PLE stripe whose rows stream from beyond L2, from
/// [`TableSchedule::for_trailing_rows`].
const STREAMED_SOURCES: usize = 4;

/// Reuses one combination table and its index scratch across stripes.
struct SingleTableUpdate<C> {
    choice: C,
    xor_rows: gf2_kernels_simd::XorTableRowsFn,
    xor_rows_indexed: gf2_kernels_simd::XorTableRowsIndexedFn,
    table: Vec<u64>,
    indices: Vec<usize>,
    taps: Vec<(usize, u32, u64)>,
}

impl<C: Choices> SingleTableUpdate<C> {
    pub(super) fn new(choice: C, stride: usize) -> Self {
        Self {
            choice,
            xor_rows: crate::kernels::ops::bind_xor_table_rows(choice, stride),
            xor_rows_indexed: crate::kernels::ops::bind_xor_table_rows_indexed(choice, stride),
            table: Vec::new(),
            indices: Vec::new(),
            taps: Vec::new(),
        }
    }

    fn eliminate(
        &mut self,
        work: &mut EliminationRows<'_>,
        start: usize,
        pivots: &[usize],
        first_word: usize,
    ) {
        // An indirect call in the table-build loop, even one never taken,
        // makes the inlined portable extension cost about 16 more
        // instructions per table row, so the sub-threshold stripe runs an
        // instance without it.
        let table_stride = (work.stride - first_word).next_multiple_of(work.alignment);
        match extend_kernel(self.choice, table_stride) {
            None => self.eliminate_with::<false>(None, work, start, pivots, first_word),
            kernel => self.eliminate_with::<true>(kernel, work, start, pivots, first_word),
        }
    }

    fn eliminate_with<const SIMD: bool>(
        &mut self,
        extend: ExtendKernel,
        work: &mut EliminationRows<'_>,
        start: usize,
        pivots: &[usize],
        first_word: usize,
    ) {
        let bits = pivots.len();
        let stride = work.stride;
        let table_stride = (stride - first_word).next_multiple_of(work.alignment);
        let end = start + bits;
        let rows = work.rows;
        let entries = 1 << bits;
        let mask = entries as u64 - 1;
        let first = pivots[0];
        let last = pivots[bits - 1];
        let lo = first.min(last);
        let packed = pivots.windows(2).all(|p| p[0].abs_diff(p[1]) == 1);
        // A packed key outside the first XOR word takes the table-row kernel
        // only in the padded layout, where that kernel is vectorized; the
        // compact layout keys each row and takes the indexed kernel.
        let direct = packed && (lo / 64 == first_word || work.alignment > 1);
        // A sparse key uses the indexed kernel, whose entries span the entire XOR suffix.
        let first_word = if packed {
            first_word
        } else {
            stride - table_stride
        };
        let table = aligned_words(&mut self.table, entries * table_stride, work.alignment);
        #[cfg(test)]
        tests::observe_layout(table, table_stride, false);
        table[..table_stride].fill(0);
        let extend = if SIMD { extend } else { None };
        for bit in 0..bits {
            let row = if packed && first > last {
                end - 1 - bit
            } else {
                start + bit
            };
            extend_table_suffix(
                extend,
                table,
                table_stride,
                bit,
                &work.row_words(row)[first_word..],
            );
        }
        self.taps.clear();
        if !packed {
            self.taps.extend(pivots.iter().enumerate().map(|(i, &col)| {
                let rotation = (col.wrapping_sub(i) % 64) as u32;
                (col / 64, rotation, 1u64 << i)
            }));
        }
        let mut update = |range: std::ops::Range<usize>| {
            if range.is_empty() {
                return;
            }
            let block = work.row_words_block_mut(range.start, range.len());
            if direct {
                (self.xor_rows)(
                    block,
                    stride,
                    lo,
                    first_word,
                    mask,
                    table,
                    table_stride,
                    bits,
                    1,
                );
                return;
            }
            self.indices.resize(range.len(), 0);
            let keyed = block.chunks_exact(stride).zip(&mut self.indices);
            for (row, index) in keyed {
                *index = if packed {
                    (packed_window(row, lo) & mask) as usize
                } else {
                    self.taps.iter().fold(0, |key, &(word, rotation, bit)| {
                        key | row[word].rotate_right(rotation) & bit
                    }) as usize
                };
            }
            (self.xor_rows_indexed)(block, stride, first_word, &self.indices, table);
        };
        update(0..start);
        update(end..rows);
    }
}

/// Errors reported by [`ordered_column_elimination`] and by the right-hand-side
/// operations of [`OrderedEliminationResult`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OrderedEliminationError {
    /// The column preference does not list one entry per matrix column.
    PreferenceLength {
        /// Number of columns in the matrix.
        expected: usize,
        /// Number of entries in the supplied preference.
        actual: usize,
    },

    /// A preference entry names a column outside `0..cols`.
    PreferenceColumnOutOfRange {
        /// Position of the offending entry within the preference.
        position: usize,
        /// Column index the entry names.
        column: usize,
        /// Number of columns in the matrix.
        cols: usize,
    },

    /// A preference entry repeats a column that an earlier entry already named.
    PreferenceColumnRepeated {
        /// Position of the repeating entry.
        position: usize,
        /// Column index named twice.
        column: usize,
        /// Position of the first entry naming this column.
        first_position: usize,
    },

    /// A right-hand side does not carry one entry per matrix row.
    RightHandSideLength {
        /// Number of rows in the eliminated matrix.
        expected: usize,
        /// Number of entries in the supplied right-hand side.
        actual: usize,
    },

    /// The public fields of an [`OrderedEliminationResult`] contradict each
    /// other: `transform` and `reduced` differ in row count, or `rank` exceeds
    /// the rows of `reduced`.
    InconsistentResult {
        /// Number of rows in `transform`.
        transform_rows: usize,
        /// Number of rows in `reduced`.
        reduced_rows: usize,
        /// The recorded rank.
        rank: usize,
    },
}

impl fmt::Display for OrderedEliminationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            OrderedEliminationError::PreferenceLength { expected, actual } => write!(
                f,
                "column preference has {actual} entries, expected one per column ({expected})"
            ),
            OrderedEliminationError::PreferenceColumnOutOfRange {
                position,
                column,
                cols,
            } => write!(
                f,
                "column preference entry {position} names column {column}, outside 0..{cols}"
            ),
            OrderedEliminationError::PreferenceColumnRepeated {
                position,
                column,
                first_position,
            } => write!(
                f,
                "column preference entry {position} repeats column {column}, \
                 first named by entry {first_position}"
            ),
            OrderedEliminationError::RightHandSideLength { expected, actual } => write!(
                f,
                "right-hand side has {actual} entries, expected one per row ({expected})"
            ),
            OrderedEliminationError::InconsistentResult {
                transform_rows,
                reduced_rows,
                rank,
            } => write!(
                f,
                "elimination result carries a {transform_rows}-row transform, \
                 a {reduced_rows}-row reduced matrix and rank {rank}"
            ),
        }
    }
}

impl std::error::Error for OrderedEliminationError {}

/// Result of an ordered-column elimination over GF(2).
///
/// The elimination applies invertible row operations `U` to the input matrix
/// `A`, so `reduced = U · A`. The selected columns carry the identity:
/// `reduced` has a set entry at row `i`, column `selected_cols[j]` exactly when
/// `i == j`. Rows `rank..` of `reduced` are zero, so a transformed right-hand
/// side is reachable precisely when its entries at those rows are zero.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderedEliminationResult {
    /// Reduced matrix `U · A`, with the shape of the input.
    pub reduced: BitMatrix,

    /// Independent columns in preference order; `selected_cols[i]` is the
    /// column that pivots on row `i`.
    pub selected_cols: Vec<usize>,

    /// Rank of the input matrix, equal to `selected_cols.len()`.
    pub rank: usize,

    /// Applied row transform `U`: an invertible `rows × rows` matrix over
    /// GF(2).
    pub transform: BitMatrix,
}

impl OrderedEliminationResult {
    /// Moves a right-hand side into the coordinates of the reduced matrix.
    ///
    /// Returns `U · b`, so `A x = b` and `(U · A) x = U · b` have the same
    /// solution set. Pass the result to [`is_consistent`](Self::is_consistent)
    /// to learn whether that solution set is non-empty.
    ///
    /// # Errors
    ///
    /// Returns [`OrderedEliminationError::RightHandSideLength`] when `rhs` does
    /// not carry one entry per row of the eliminated matrix, and
    /// [`OrderedEliminationError::InconsistentResult`] when `transform` and
    /// `reduced` differ in row count.
    ///
    /// # Complexity
    ///
    /// O(rows² / 64) word operations.
    pub fn apply_transform(&self, rhs: &BitVec) -> Result<BitVec, OrderedEliminationError> {
        let fields_agree = self.transform.rows() == self.reduced.rows();
        self.check_rhs(rhs, self.transform.cols(), fields_agree)?;
        Ok(self.transform.matvec(rhs))
    }

    /// Reports whether a transformed right-hand side lies in the image
    /// (column space) of the eliminated matrix, that is, whether the system
    /// has a solution.
    ///
    /// Takes the output of [`apply_transform`](Self::apply_transform). Rows
    /// `rank..` of `reduced` are zero, so a set entry at any of those rows
    /// demands `0 = 1` and marks the system inconsistent. An elimination of
    /// full row rank is consistent for every right-hand side.
    ///
    /// # Errors
    ///
    /// Returns [`OrderedEliminationError::RightHandSideLength`] when
    /// `transformed_rhs` does not carry one entry per row of the eliminated
    /// matrix, and [`OrderedEliminationError::InconsistentResult`] when `rank`
    /// exceeds the rows of `reduced`.
    pub fn is_consistent(&self, transformed_rhs: &BitVec) -> Result<bool, OrderedEliminationError> {
        let rows = self.reduced.rows();
        self.check_rhs(transformed_rhs, rows, self.rank <= rows)?;
        Ok((self.rank..rows).all(|row| !transformed_rhs.get(row)))
    }

    // The dimension checks validate against the consuming operation's own
    // requirements, not only the reduced matrix: the fields are public, so a
    // caller-assembled or mutated result must error here rather than panic
    // inside the multiplication or the zero-row scan.
    fn check_rhs(
        &self,
        rhs: &BitVec,
        expected: usize,
        fields_agree: bool,
    ) -> Result<(), OrderedEliminationError> {
        if !fields_agree {
            Err(OrderedEliminationError::InconsistentResult {
                transform_rows: self.transform.rows(),
                reduced_rows: self.reduced.rows(),
                rank: self.rank,
            })
        } else if rhs.len() != expected {
            Err(OrderedEliminationError::RightHandSideLength {
                expected,
                actual: rhs.len(),
            })
        } else {
            Ok(())
        }
    }
}

/// Reduce a matrix over GF(2), preferring pivot columns in a caller-supplied
/// order.
///
/// The preference is a complete permutation of the column indices. The
/// elimination walks it from front to back and pivots on every column that is
/// independent of the columns already selected, which makes the selected set
/// the greedy independent basis under that order. Reduction is full: each
/// selected column ends with a single set entry, in its own pivot row.
///
/// # Errors
///
/// Returns [`OrderedEliminationError::PreferenceLength`],
/// [`OrderedEliminationError::PreferenceColumnOutOfRange`], or
/// [`OrderedEliminationError::PreferenceColumnRepeated`] when `preference` is
/// not a permutation of the column indices.
///
/// # Algorithm
///
/// Blocked Gauss-Jordan elimination visits columns in preference order. An
/// identity matrix appended to the packed rows accumulates the same operations.
///
/// Each stripe builds one table of `T = r·2^b` bytes for augmented rows of
/// `r = 8·(⌈cols/64⌉ + ⌈rows/64⌉)` bytes. The default minimises
/// `(3·(r·rows + T) + 2·max(0, T − L1d)) / b` over widths `1..=10` with
/// `2T ≤ L2`, falling back to one if none fit. Each row XOR reads twice
/// and writes once. Bytes beyond L1d incur a writeback and a reload, and
/// half of L2 is reserved for rows streaming past the table.
///
/// The sweep on @/issue/bdb6ade1 found that wider tables can be faster
/// when the table fits in L1d. Use [`ordered_column_elimination_with_schedule`]
/// to override the width.
///
/// # Complexity
///
/// O(rank × rows × (cols + rows) / 64) word operations for the elimination
/// itself, plus O(cols) preference validation and O(rows × cols) single-word
/// pivot probes that are paid even when the rank is zero. Forming and splitting
/// the augmented matrix costs O(rows × (⌈cols/64⌉ + ⌈rows/64⌉)) word operations.
///
/// # Examples
///
/// ```
/// use gf2_core::alg::rref::ordered_column_elimination;
/// use gf2_core::matrix::BitMatrix;
/// use gf2_core::BitVec;
///
/// // Row 2 is the sum of rows 0 and 1, so A has rank 2.
/// //     [1 1 0]
/// //     [0 1 1]
/// //     [1 0 1]
/// let mut a = BitMatrix::zeros(3, 3);
/// for (row, col) in [(0, 0), (0, 1), (1, 1), (1, 2), (2, 0), (2, 2)] {
///     a.set(row, col, true);
/// }
///
/// // Prefer the rightmost columns.
/// let result = ordered_column_elimination(&a, &[2, 1, 0]).unwrap();
/// assert_eq!(result.rank, 2);
/// assert_eq!(result.selected_cols, vec![2, 1]);
/// assert_eq!(&result.transform * &a, result.reduced);
///
/// // x solves A x = b, so it also solves (U A) x = U b.
/// let mut x = BitVec::zeros(3);
/// x.set(0, true);
/// x.set(2, true);
/// let b = a.matvec(&x);
///
/// let transformed = result.apply_transform(&b).unwrap();
/// assert_eq!(result.reduced.matvec(&x), transformed);
/// assert!(result.is_consistent(&transformed).unwrap());
/// ```
pub fn ordered_column_elimination(
    matrix: &BitMatrix,
    preference: &[usize],
) -> Result<OrderedEliminationResult, OrderedEliminationError> {
    let schedule = TableSchedule::for_augmented_rows(
        matrix.rows(),
        matrix.cols(),
        crate::tuning::host_caches(),
    );
    ordered_column_elimination_with_schedule(matrix, preference, schedule)
}

/// [`ordered_column_elimination`] with an explicit table schedule.
///
/// Each stripe builds one table of up to `schedule.table_bits` pivot rows,
/// clamped to `1..=10`, and applies it to every row of the augmented
/// matrix; `table_bytes` is unused. The result does not depend on the
/// schedule.
///
/// # Errors
///
/// As [`ordered_column_elimination`].
///
/// # Complexity
///
/// As [`ordered_column_elimination`]; the schedule sets the number of table
/// passes per pivot, about `(2^b + rows) / b` row operations for width `b`.
pub fn ordered_column_elimination_with_schedule(
    matrix: &BitMatrix,
    preference: &[usize],
    schedule: TableSchedule,
) -> Result<OrderedEliminationResult, OrderedEliminationError> {
    ordered_column_elimination_dispatch(Ordinary, matrix, preference, schedule)
}

pub(crate) fn ordered_column_elimination_dispatch(
    choice: impl Choices,
    matrix: &BitMatrix,
    preference: &[usize],
    schedule: TableSchedule,
) -> Result<OrderedEliminationResult, OrderedEliminationError> {
    validate_preference(preference, matrix.cols())?;

    let rows = matrix.rows();
    let words = matrix.stride_words();
    // A word boundary makes joining and splitting the transform row-wise copies.
    let mut work = BitMatrix::zeros(rows, words * 64 + rows);
    for r in 0..rows {
        work.row_words_mut(r)[..words].copy_from_slice(matrix.row_words(r));
        work.set(r, words * 64 + r, true);
    }
    let selected_cols = blocked_elimination::<false>(
        choice,
        &mut work,
        matrix.cols(),
        |i| preference[i],
        schedule.bits(),
        |_, _| {},
    );
    let rank = selected_cols.len();
    let mut reduced = BitMatrix::zeros(rows, matrix.cols());
    let mut transform = BitMatrix::zeros(rows, rows);
    for r in 0..rows {
        let (left, right) = work.row_words(r).split_at(words);
        reduced.row_words_mut(r).copy_from_slice(left);
        transform.row_words_mut(r).copy_from_slice(right);
    }

    Ok(OrderedEliminationResult {
        reduced,
        selected_cols,
        rank,
        transform,
    })
}

// Inlined into each instance of its generic caller.
#[inline(always)]
fn validate_preference(preference: &[usize], cols: usize) -> Result<(), OrderedEliminationError> {
    if preference.len() != cols {
        return Err(OrderedEliminationError::PreferenceLength {
            expected: cols,
            actual: preference.len(),
        });
    }

    let mut seen_at: Vec<Option<usize>> = vec![None; cols];
    for (position, &column) in preference.iter().enumerate() {
        if column >= cols {
            return Err(OrderedEliminationError::PreferenceColumnOutOfRange {
                position,
                column,
                cols,
            });
        }
        if let Some(first_position) = seen_at[column] {
            return Err(OrderedEliminationError::PreferenceColumnRepeated {
                position,
                column,
                first_position,
            });
        }
        seen_at[column] = Some(position);
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    struct ObservedLayout {
        owner: std::thread::ThreadId,
        width: usize,
        workspace_strides: Vec<usize>,
        tables: usize,
    }

    static LAYOUT: std::sync::Mutex<Option<ObservedLayout>> = std::sync::Mutex::new(None);

    pub(super) fn observe_layout(words: &[u64], stride: usize, workspace: bool) {
        let mut slot = LAYOUT.lock().unwrap();
        if let Some(layout) = slot
            .as_mut()
            .filter(|l| l.owner == std::thread::current().id())
        {
            assert_eq!(
                words.as_ptr().align_offset(alignment_bytes(layout.width)),
                0
            );
            assert!(stride.is_multiple_of(layout.width));
            if workspace {
                layout.workspace_strides.push(stride);
            } else {
                layout.tables += 1;
            }
        }
    }

    #[test]
    fn elimination_allocations_follow_the_bundle_width() {
        use crate::alg::gauss::{invert_route, InvertRoute};
        let width = if cfg!(feature = "simd") {
            gf2_kernels_simd::detect().map_or(1, |bundle| bundle.vector_words)
        } else {
            1
        };
        let check = |cols: Option<usize>, run: &dyn Fn()| {
            *LAYOUT.lock().unwrap() = Some(ObservedLayout {
                owner: std::thread::current().id(),
                width,
                workspace_strides: Vec::new(),
                tables: 0,
            });
            run();
            let layout = LAYOUT.lock().unwrap().take().unwrap();
            let expected = cols.map(|n| n.div_ceil(64).next_multiple_of(width));
            assert!(layout.workspace_strides.into_iter().eq(expected));
            assert_eq!(layout.tables != 0, cols.is_some());
        };
        let limit = 2 * width;
        for n in [
            0,
            1,
            limit,
            limit + 1,
            63,
            64,
            65,
            192,
            256,
            1024,
            2048,
            4096,
        ] {
            let a = BitMatrix::identity(n);
            let blocked = (n > limit).then_some(n);
            if n <= limit + 1 {
                check(blocked, &|| assert_eq!(a.rank(), n));
                check(blocked, &|| assert_eq!(a.rref().1, n));
            }
            for order in [PivotOrder::LeftToRight, PivotOrder::RightToLeft] {
                check(blocked, &|| assert_eq!(a.rref_with_order(order).rank, n));
                if n > 0 && blocked.is_none() {
                    check(Some(n), &|| {
                        assert_eq!(
                            a.rref_with_schedule(order, TableSchedule::new(1, 0)).rank,
                            n
                        )
                    });
                }
            }
            check(
                (n > 0 && invert_route(n) == InvertRoute::M4ri).then_some(2 * n),
                &|| {
                    assert_eq!(a.inv().as_ref(), Some(&a));
                },
            );
            if invert_route(n) == InvertRoute::Scalar {
                check((n > 0).then_some(2 * n), &|| {
                    assert_eq!(
                        a.inv_with_schedule(TableSchedule::for_shape(n, 2 * n))
                            .as_ref(),
                        Some(&a)
                    );
                });
            }
            let rhs = crate::BitVec::random_seeded(n, 17);
            // Solve factors its compact clone in place through PLE.
            check(None, &|| assert_eq!(a.solve(&rhs).as_ref(), Some(&rhs)));
        }
    }

    #[test]
    fn compact_clones_match_scheduled_reduction_at_the_layout_boundary() {
        let limit = 2 * vector_words();
        for rows in [1, limit - 1, limit, limit + 1] {
            for cols in [0, 1, 63, 64, 65] {
                let input = BitMatrix::random_seeded(rows, cols, 91);
                for order in [PivotOrder::LeftToRight, PivotOrder::RightToLeft] {
                    let expected = input.rref_with_schedule(order, TableSchedule::new(1, 0));
                    let result = input.rref_with_order(order);
                    assert_eq!(result, expected, "{rows} × {cols}, {order:?}");
                    if !cols.is_multiple_of(64) {
                        for row in 0..rows {
                            assert_eq!(result.matrix.row_words(row)[cols / 64] >> (cols % 64), 0);
                        }
                    }
                    if order == PivotOrder::LeftToRight {
                        assert_eq!(input.rank(), expected.rank);
                        assert_eq!(input.rref(), (expected.matrix, expected.rank));
                    }
                }
            }
        }
    }

    #[test]
    fn elimination_rows_keep_aligned_zero_padding() {
        let width = if cfg!(feature = "simd") {
            gf2_kernels_simd::detect().map_or(1, |bundle| bundle.vector_words)
        } else {
            1
        };
        for cols in [0, 1, 63, 64, 65, width * 64, width * 64 + 1] {
            let input = BitMatrix::random_seeded(9, cols, 37);
            let stride = input.stride_words().next_multiple_of(width);
            let bytes = if width == 1 {
                align_of::<u64>()
            } else {
                width * size_of::<u64>()
            };
            let mut storage = Vec::new();
            for order in [PivotOrder::LeftToRight, PivotOrder::RightToLeft] {
                storage.fill(u64::MAX);
                let mut work = EliminationRows::from_matrix(&mut storage, &input);
                for r in 0..input.rows() {
                    let (copied, padding) = work.row_words(r).split_at(input.stride_words());
                    assert_eq!(copied, input.row_words(r));
                    assert!(padding.iter().all(|&word| word == 0));
                }
                if order == PivotOrder::RightToLeft {
                    blocked_rows::<false>(
                        Ordinary,
                        &mut work,
                        cols,
                        |i| cols - 1 - i,
                        3,
                        |_, _| {},
                    );
                } else {
                    ascending_elimination(
                        Ordinary,
                        &mut work,
                        cols,
                        TableSchedule::new(3, usize::MAX),
                        |_, _| {},
                    );
                }
                for r in 0..9 {
                    let row = work.row_words(r);
                    assert_eq!(row.len(), stride);
                    assert_eq!(row.as_ptr().align_offset(bytes), 0);
                    assert!(row[input.stride_words()..].iter().all(|&word| word == 0));
                    if !cols.is_multiple_of(64) {
                        assert_eq!(row[cols / 64] >> (cols % 64), 0);
                    }
                }
            }
        }
    }

    // Scalar row operations retain an independent oracle for the transform,
    // including its nonunique rows in the left null space.
    #[test]
    fn blocked_orders_match_scalar_row_operations() {
        use rand::{rngs::StdRng, seq::SliceRandom, Rng, SeedableRng};
        let mut rng = StdRng::seed_from_u64(0xc0bb2ab1);
        for rows in [0, 1, 7, 63, 64, 65] {
            for cols in [0, 1, 7, 63, 64, 65, 577, 700] {
                let mut input = BitMatrix::zeros(rows, cols);
                for r in 0..rows {
                    for c in 0..cols {
                        // Leave dependent rows, skipped columns and a partial pivot block.
                        let bit = if r % 4 == 3 {
                            input.get(r - 1, c)
                        } else {
                            c % 7 != 0 && rng.gen()
                        };
                        input.set(r, c, bit);
                    }
                }
                let natural: Vec<_> = (0..cols).collect();
                let reversed: Vec<_> = (0..cols).rev().collect();
                let mut shuffled = natural.clone();
                shuffled.shuffle(&mut rng);
                for preference in [&natural, &reversed, &shuffled] {
                    let mut a = input.clone();
                    let mut u = BitMatrix::identity(rows);
                    let mut perm: Vec<_> = (0..rows).collect();
                    let mut pivots = Vec::new();
                    for &col in preference {
                        let k = pivots.len();
                        let Some(src) = (k..rows).find(|&r| a.get(r, col)) else {
                            continue;
                        };
                        a.swap_rows(k, src);
                        u.swap_rows(k, src);
                        perm.swap(k, src);
                        for r in 0..rows {
                            if r != k && a.get(r, col) {
                                a.row_xor(r, k);
                                u.row_xor(r, k);
                            }
                        }
                        pivots.push(col);
                    }
                    let rank = pivots.len();
                    let ordered = ordered_column_elimination(&input, preference).unwrap();
                    assert_eq!(
                        ordered,
                        OrderedEliminationResult {
                            reduced: a.clone(),
                            transform: u,
                            selected_cols: pivots.clone(),
                            rank,
                        }
                    );
                    if preference == &natural || preference == &reversed {
                        let order = if preference == &natural {
                            PivotOrder::LeftToRight
                        } else {
                            PivotOrder::RightToLeft
                        };
                        if order == PivotOrder::RightToLeft {
                            for r in 0..rank / 2 {
                                a.swap_rows(r, rank - r - 1);
                            }
                            pivots.reverse();
                            perm[..rank].reverse();
                        }
                        assert_eq!(
                            input.rref_with_order(order),
                            Rref {
                                matrix: a,
                                row_perm: Permutation::from_indices(perm),
                                pivot_cols: pivots,
                                rank,
                            }
                        );
                    }
                }
            }
        }
    }

    const CACHES: crate::compute::HostCaches = crate::compute::HostCaches {
        l1d: 48 << 10,
        l2: 1 << 20,
        line: 64,
    };

    /// The `b` in `1..=10` minimising `(2^b + rows) / b`, the smallest on ties.
    fn count_bits(rows: usize) -> usize {
        let cost = |b: usize| ((1u64 << b) + rows as u64) as f64 / b as f64;
        (1..=10).fold(1, |best, b| if cost(b) < cost(best) { b } else { best })
    }

    /// The largest `b` in `1..=10` whose `tables` full-width tables fit
    /// `capacity`.
    fn cache_bits(tables: usize, row_bytes: usize, capacity: usize) -> usize {
        (1..=10)
            .filter(|&b| tables * (row_bytes << b) <= capacity)
            .max()
            .unwrap_or(1)
    }

    #[test]
    fn invert_route_amortizes_table_builds_over_nonpivot_rows() {
        use crate::alg::gauss::{invert_route, InvertRoute};

        for n in 0..=65 {
            let bits = TableSchedule::count_bits(n);
            let targets = n.saturating_sub(bits);
            let visits = bits * targets;
            let blocked = (1 << bits) + targets;
            assert_eq!(
                invert_route(n) == InvertRoute::M4ri,
                blocked < visits,
                "n={n}"
            );
        }
    }

    #[test]
    fn default_schedule_fits_two_tables_in_l1d_for_rows_within_l2() {
        for order in [0usize, 1, 63, 64, 65] {
            // Square rref, then inversion's augmented width.
            for cols in [order, 2 * order] {
                let row_bytes = cols.div_ceil(64) * 8;
                let bits = count_bits(order).min(cache_bits(2, row_bytes, CACHES.l1d));
                let schedule = TableSchedule::for_caches(order, cols, CACHES);
                assert_eq!(
                    schedule,
                    TableSchedule::new(bits, 2 * (row_bytes << bits)),
                    "{order} x {cols}"
                );
                if row_bytes > 0 {
                    assert_eq!(schedule.tables(row_bytes / 8), 2, "{order} x {cols}");
                }
            }
        }
    }

    /// At 4096 columns the operation count caps `b` in L2 and the cache
    /// beyond it; at 65536 columns the cache caps it in both regimes.
    #[test]
    fn default_schedule_switches_to_the_l2_budget_beyond_l2() {
        for (cols, within, beyond) in [(4096, 5, 8), (65536, 1, 4)] {
            let row_bytes = cols / 8;
            let rows = CACHES.l2 / row_bytes;
            assert_eq!(rows * row_bytes, CACHES.l2);
            let bits = count_bits(rows).min(cache_bits(2, row_bytes, CACHES.l1d));
            assert_eq!(bits, within);
            assert_eq!(
                TableSchedule::for_caches(rows, cols, CACHES),
                TableSchedule::new(bits, 2 * (row_bytes << bits)),
                "{rows} x {cols}"
            );
            let bits = count_bits(rows + 1).min(cache_bits(FUSED_SOURCES, row_bytes, CACHES.l2));
            assert_eq!(bits, beyond);
            let schedule = TableSchedule::for_caches(rows + 1, cols, CACHES);
            assert_eq!(
                schedule,
                TableSchedule::new(bits, CACHES.l2),
                "{rows} x {cols}"
            );
            assert!(
                (2..=FUSED_SOURCES).contains(&schedule.tables(row_bytes / 8)),
                "{schedule:?}"
            );
        }
    }

    #[test]
    fn right_pivot_default_schedule_fits_one_table_in_a_quarter_of_l2() {
        let check = |rows, cols: usize| {
            let row_bytes = cols.div_ceil(64) * 8;
            let bits = count_bits(rows).min(cache_bits(1, row_bytes, CACHES.l2 / 4));
            let schedule = TableSchedule::for_right_pivot_with_caches(rows, cols, CACHES);
            assert_eq!(
                schedule,
                TableSchedule::new(bits, row_bytes << bits),
                "{rows} x {cols}"
            );
            bits
        };
        let boundaries = [0, 1, 63, 64, 65];
        for rows in boundaries {
            for cols in boundaries {
                check(rows, cols);
            }
        }
        let rows = 4096;
        assert!(check(rows, 65536) < count_bits(rows));
        assert_eq!(check(rows, 8 * CACHES.l2), 1);
    }

    #[test]
    fn ordered_schedule_accounts_for_spill_and_the_word_aligned_transform() {
        let bits = |rows, cols, l1d, l2| {
            let caches = crate::compute::HostCaches { l1d, l2, line: 64 };
            TableSchedule::for_augmented_rows(rows, cols, caches).table_bits
        };
        let l1d = 32 << 10;
        let l2 = 512 << 10;
        // The build and update count ties at widths four and five.
        assert_eq!(bits(48, 64, l1d, l2), 4);
        assert_eq!(bits(49, 64, l1d, l2), 5);
        // Width eight spills half its table at the smaller L1d.
        assert_eq!(bits(1024, 1024, l1d, l2), 7);
        assert_eq!(bits(1024, 1024, 2 * l1d, l2), 8);
        // The 65-bit input and transform each occupy two whole words.
        assert_eq!(bits(65, 65, l1d, 2 * 32 * 32), 5);
        assert_eq!(bits(65, 65, l1d, 2 * 32 * 32 - 1), 4);
        assert_eq!(bits(65, 65, l1d, 1), 1);
        assert_eq!(bits(4096, 4096, l1d, l2), 8);
    }

    /// Picks as width and first-stripe table count. Orders 256 to 1024 meet
    /// the pair's source limit on their last suffix and take one table; from
    /// 2048 columns the pair no longer fits beside the rows and four tables
    /// share the outer level.
    #[test]
    fn trailing_row_schedule_picks_width_and_first_count_by_cache_tier() {
        let caches = crate::compute::HostCaches {
            l1d: 32 << 10,
            l2: 512 << 10,
            line: 64,
        };
        for (rows, cols, bits, first) in [
            (64, 64, 3, 2),
            (128, 128, 4, 2),
            (256, 256, 5, 1),
            (512, 512, 6, 1),
            (1024, 1024, 7, 1),
            (2048, 2048, 6, 4),
            (4096, 4096, 7, 4),
            (256, 1024, 5, 2),
            (256, 1792, 5, 2),
            (1024, 4096, 5, 4),
            (1024, 8192, 5, 4),
        ] {
            let row_bytes = cols / 8;
            let schedule = TableSchedule::for_trailing_rows_with_caches(rows, cols, caches);
            let budget = if first == 1 {
                0
            } else {
                first * (row_bytes << bits)
            };
            assert_eq!(
                schedule,
                TableSchedule::new(bits, budget),
                "{rows} x {cols}"
            );
            assert_eq!(schedule.tables(row_bytes / 8), first, "{rows} x {cols}");
        }
        for rows in [0, 1, 63, 64, 65] {
            for cols in [0, 1, 63, 64, 65] {
                let schedule = TableSchedule::for_trailing_rows_with_caches(rows, cols, caches);
                assert!((1..=10).contains(&schedule.table_bits), "{rows} x {cols}");
            }
        }
    }

    /// Missing pivots include both zero columns and copies of earlier columns
    /// with set bits above the stripe. Rows of 577 and 700 columns reach the
    /// SIMD table update.
    #[test]
    fn table_schedules_match_scalar_elimination() {
        use rand::{rngs::StdRng, Rng, SeedableRng};
        let mut rng = StdRng::seed_from_u64(0x79e5_4637);
        for rows in [0, 1, 63, 64, 65, 130] {
            for cols in [0, 1, 8, 32, 63, 64, 65, 200, 577, 700] {
                let mut input = BitMatrix::zeros(rows, cols);
                for r in 0..rows {
                    for c in 0..cols {
                        let bit = if r % 5 == 4 {
                            input.get(r - 1, c) ^ input.get(r - 3, c)
                        } else if c % 11 == 5 {
                            c % 22 == 5 && input.get(r, c - 1)
                        } else {
                            rng.gen()
                        };
                        input.set(r, c, bit);
                    }
                }
                let mut a = input.clone();
                let mut perm: Vec<_> = (0..rows).collect();
                let mut pivots = Vec::new();
                for col in 0..cols {
                    let k = pivots.len();
                    let Some(src) = (k..rows).find(|&r| a.get(r, col)) else {
                        continue;
                    };
                    a.swap_rows(k, src);
                    perm.swap(k, src);
                    for r in 0..rows {
                        if r != k && a.get(r, col) {
                            a.row_xor(r, k);
                        }
                    }
                    pivots.push(col);
                }
                let rank = pivots.len();
                let scalar = Rref {
                    matrix: a,
                    pivot_cols: pivots,
                    row_perm: Permutation::from_indices(perm),
                    rank,
                };
                let right_baseline =
                    input.rref_with_schedule(PivotOrder::RightToLeft, TableSchedule::new(1, 0));
                assert_eq!(
                    input.rref_with_order(PivotOrder::RightToLeft),
                    right_baseline,
                    "{rows} x {cols}"
                );
                let row_bytes = cols.div_ceil(64) * 8;
                for table_bits in 1..=10 {
                    let schedule = TableSchedule::new(table_bits, row_bytes << table_bits);
                    assert_eq!(
                        input.rref_with_schedule(PivotOrder::RightToLeft, schedule),
                        right_baseline,
                        "{rows} x {cols} bits={table_bits}"
                    );
                }
                for table_bits in 1..=10 {
                    let rule_budgets = [2 * (row_bytes << table_bits), CACHES.l2];
                    for table_bytes in [0, 1 << 10, 1 << 16, usize::MAX]
                        .into_iter()
                        .chain(rule_budgets)
                    {
                        let schedule = TableSchedule::new(table_bits, table_bytes);
                        let shape = (rows, cols, table_bits, table_bytes);
                        assert_eq!(
                            input.rref_with_schedule(PivotOrder::LeftToRight, schedule),
                            scalar,
                            "{shape:?}"
                        );
                        assert_eq!(
                            input.rref_with_schedule(PivotOrder::RightToLeft, schedule),
                            right_baseline,
                            "{shape:?}"
                        );
                    }
                }
            }
        }
    }

    /// Copies of the previous column end a stripe's run of consecutive pivots
    /// at its start, midway and across words 63–65; 3-, 7- and 10-bit tables
    /// give stripes of 24, 56 and 60 columns that straddle words.
    #[test]
    fn fused_stripes_match_single_table_on_dependent_columns() {
        use rand::{rngs::StdRng, Rng, SeedableRng};
        let mut rng = StdRng::seed_from_u64(0x79e5_4673);
        let dependent: [&[usize]; 5] = [
            &[],
            &[1, 24],
            &[55, 56, 60],
            &[62, 63, 64, 65],
            &[111, 112, 127, 128, 129],
        ];
        for (rows, cols) in [
            (40, 130),
            (63, 200),
            (64, 200),
            (65, 200),
            (130, 200),
            (200, 577),
        ] {
            for deficient in [false, true] {
                for copies in dependent {
                    let mut input = BitMatrix::zeros(rows, cols);
                    for r in 0..rows {
                        for c in 0..cols {
                            let bit = if deficient && r % 5 == 4 {
                                input.get(r - 1, c) ^ input.get(r - 3, c)
                            } else if copies.contains(&c) {
                                input.get(r, c - 1)
                            } else {
                                rng.gen()
                            };
                            input.set(r, c, bit);
                        }
                    }
                    for table_bits in [1, 3, 7, 8, 10] {
                        let single = TableSchedule::new(table_bits, 0);
                        let fused = TableSchedule::new(table_bits, usize::MAX);
                        assert_eq!(
                            input.rref_with_schedule(PivotOrder::LeftToRight, fused),
                            input.rref_with_schedule(PivotOrder::LeftToRight, single),
                            "{rows}×{cols} deficient={deficient} {copies:?} bits={table_bits}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn shuffled_block_gathers_pivot_bits_in_preference_order() {
        let preference = [3, 5, 4, 6, 0, 1, 2];
        let mut input = BitMatrix::zeros(5, 7);
        for (row, &col) in preference[..4].iter().enumerate() {
            input.set(row, col, true);
        }
        input.set(4, 5, true);
        let ordered = ordered_column_elimination(&input, &preference).unwrap();
        assert_eq!(ordered.selected_cols, preference[..4]);
        assert_eq!(ordered.reduced.row_words(4), &[0]);
        assert_eq!(ordered.transform.row_words(4), &[0b1_0010]);
    }

    #[test]
    fn test_rref_empty_matrix() {
        let m = BitMatrix::zeros(0, 0);
        let result = m.rref_with_metadata();

        assert_eq!(result.rank, 0);
        assert_eq!(result.pivot_cols.len(), 0);
        assert_eq!(result.matrix.rows(), 0);
        assert_eq!(result.matrix.cols(), 0);
    }

    #[test]
    fn test_rref_single_element_zero() {
        let m = BitMatrix::zeros(1, 1);
        let result = m.rref_with_metadata();

        assert_eq!(result.rank, 0);
        assert!(result.pivot_cols.is_empty());
    }

    #[test]
    fn test_rref_single_element_one() {
        let mut m = BitMatrix::zeros(1, 1);
        m.set(0, 0, true);
        let result = m.rref_with_metadata();

        assert_eq!(result.rank, 1);
        assert_eq!(result.pivot_cols, vec![0]);
        assert!(result.matrix.get(0, 0));
    }

    #[test]
    fn test_rref_identity_2x2() {
        let m = BitMatrix::identity(2);
        let result = m.rref_with_metadata();

        assert_eq!(result.rank, 2);
        assert_eq!(result.pivot_cols, vec![0, 1]);

        assert!(result.matrix.get(0, 0));
        assert!(!result.matrix.get(0, 1));
        assert!(!result.matrix.get(1, 0));
        assert!(result.matrix.get(1, 1));
    }

    #[test]
    fn test_rref_simple_2x3() {
        let mut m = BitMatrix::zeros(2, 3);
        m.set(0, 0, true);
        m.set(0, 2, true);
        m.set(1, 1, true);
        m.set(1, 2, true);

        let result = m.rref_with_metadata();

        assert_eq!(result.rank, 2);
        assert_eq!(result.pivot_cols, vec![0, 1]);
    }

    #[test]
    fn test_rref_needs_elimination() {
        let mut m = BitMatrix::zeros(2, 3);
        m.set(0, 0, true);
        m.set(0, 1, true);
        m.set(1, 0, true);
        m.set(1, 2, true);

        let result = m.rref_with_metadata();

        assert_eq!(result.rank, 2);
        assert_eq!(result.pivot_cols, vec![0, 1]);

        assert!(result.matrix.get(0, 0));
        assert!(!result.matrix.get(0, 1));
        assert!(result.matrix.get(0, 2));
        assert!(!result.matrix.get(1, 0));
        assert!(result.matrix.get(1, 1));
        assert!(result.matrix.get(1, 2));
    }

    #[test]
    fn test_rref_rank_deficient() {
        let mut m = BitMatrix::zeros(2, 3);
        m.set(0, 0, true);
        m.set(0, 2, true);
        m.set(1, 0, true);
        m.set(1, 2, true);

        let result = m.rref_with_metadata();

        assert_eq!(result.rank, 1);
        assert_eq!(result.pivot_cols, vec![0]);

        assert!(result.matrix.get(0, 0));
        assert!(!result.matrix.get(0, 1));
        assert!(result.matrix.get(0, 2));

        assert!(!result.matrix.get(1, 0));
        assert!(!result.matrix.get(1, 1));
        assert!(!result.matrix.get(1, 2));
    }

    #[test]
    fn test_rref_all_zeros() {
        let m = BitMatrix::zeros(3, 4);
        let result = m.rref_with_metadata();

        assert_eq!(result.rank, 0);
        assert!(result.pivot_cols.is_empty());

        for r in 0..3 {
            for c in 0..4 {
                assert!(!result.matrix.get(r, c));
            }
        }
    }

    #[test]
    fn test_blocked_rref_boundary_full_rank_and_deficient() {
        for n in [0usize, 1, 63, 64, 65, 128, 129] {
            let full = boundary_full_rank(n);
            let full_prod = full.rref_with_metadata();
            let full_baseline = rref_with_block_size_for_test(&full, PivotOrder::LeftToRight, 1);
            assert_eq!(full_prod, full_baseline, "full-rank boundary n={n}");
            assert_eq!(full_prod.rank, n, "full-rank boundary rank n={n}");

            let deficient = boundary_rank_deficient(n);
            let deficient_prod = deficient.rref_with_metadata();
            let deficient_baseline =
                rref_with_block_size_for_test(&deficient, PivotOrder::LeftToRight, 1);
            assert_eq!(
                deficient_prod, deficient_baseline,
                "rank-deficient boundary n={n}"
            );
            assert_eq!(
                deficient_prod.rank,
                n.div_ceil(2),
                "rank-deficient boundary rank n={n}"
            );
        }
    }

    #[test]
    fn test_blocked_rref_block_size_8_equivalence() {
        for n in [513usize, 1024] {
            let full = boundary_full_rank(n);
            let full_block_8 = rref_with_block_size_for_test(&full, PivotOrder::LeftToRight, 8);
            let full_baseline = rref_with_block_size_for_test(&full, PivotOrder::LeftToRight, 1);
            assert_eq!(
                full_block_8, full_baseline,
                "full-rank n={n} block=8 must match block=1 baseline"
            );

            let deficient = boundary_rank_deficient(n);
            let deficient_block_8 =
                rref_with_block_size_for_test(&deficient, PivotOrder::LeftToRight, 8);
            let deficient_baseline =
                rref_with_block_size_for_test(&deficient, PivotOrder::LeftToRight, 1);
            assert_eq!(
                deficient_block_8, deficient_baseline,
                "rank-deficient n={n} block=8 must match block=1 baseline"
            );
        }
    }

    fn boundary_full_rank(n: usize) -> BitMatrix {
        let mut matrix = BitMatrix::identity(n);
        for r in 0..n {
            let mut c = r + 1;
            while c < n {
                if ((r * 17 + c * 31 + n) & 3) == 0 {
                    matrix.set(r, c, true);
                }
                c += 1;
            }
        }
        matrix
    }

    fn boundary_rank_deficient(n: usize) -> BitMatrix {
        let rank = n.div_ceil(2);
        let mut matrix = BitMatrix::zeros(n, n);
        for r in 0..rank {
            matrix.set(r, r, true);
            for c in rank..n {
                if ((r * 13 + c * 7 + n) & 1) == 0 {
                    matrix.set(r, c, true);
                }
            }
        }
        for r in rank..n {
            for c in 0..n {
                if matrix.get(r - rank, c) {
                    matrix.set(r, c, true);
                }
            }
        }
        matrix
    }

    #[test]
    fn test_rref_pivot_from_right() {
        let mut m = BitMatrix::zeros(2, 3);
        m.set(0, 0, true);
        m.set(0, 1, true);
        m.set(1, 1, true);
        m.set(1, 2, true);

        let result = m.rref_with_order(PivotOrder::RightToLeft);

        // Pivots at columns 1 and 2, found right to left; each pivot column
        // holds a single one. Left-to-right pivoting yields columns [0, 1].
        assert_eq!(result.rank, 2);
        assert_eq!(result.pivot_cols, vec![1, 2]);
        let rows: Vec<Vec<bool>> = (0..2)
            .map(|r| (0..3).map(|c| result.matrix.get(r, c)).collect())
            .collect();
        assert_eq!(rows, vec![vec![true, true, false], vec![true, false, true]]);
    }

    #[test]
    fn test_rref_pivot_from_right_preserves_lower_columns_across_words() {
        let mut m = BitMatrix::zeros(2, 65);
        m.set(0, 0, true);
        m.set(0, 64, true);
        m.set(1, 1, true);
        m.set(1, 64, true);

        let result = m.rref_with_order(PivotOrder::RightToLeft);

        assert_eq!(result.rank, 2);
        assert_eq!(result.pivot_cols, vec![1, 64]);
        assert!(
            result.matrix.get(0, 0),
            "right-to-left row elimination must update lower columns in earlier words"
        );
        assert!(result.matrix.get(0, 1));
        assert!(result.matrix.get(1, 0));
        assert!(result.matrix.get(1, 64));
    }

    proptest! {
        #[test]
        fn prop_rref_rank_bounded(rows in 1..20usize, cols in 1..20usize, seed in any::<u64>()) {
            use rand::rngs::StdRng;
            use rand::{Rng, SeedableRng};

            let mut rng = StdRng::seed_from_u64(seed);
            let mut m = BitMatrix::zeros(rows, cols);

            for r in 0..rows {
                for c in 0..cols {
                    if rng.gen_bool(0.5) {
                        m.set(r, c, true);
                    }
                }
            }

            let result = m.rref_with_metadata();

            prop_assert!(result.rank <= rows.min(cols));

            prop_assert_eq!(result.pivot_cols.len(), result.rank);
        }

        #[test]
        fn prop_rref_idempotent(rows in 1..10usize, cols in 1..10usize, seed in any::<u64>()) {
            use rand::rngs::StdRng;
            use rand::{Rng, SeedableRng};

            let mut rng = StdRng::seed_from_u64(seed);
            let mut m = BitMatrix::zeros(rows, cols);

            for r in 0..rows {
                for c in 0..cols {
                    if rng.gen_bool(0.5) {
                        m.set(r, c, true);
                    }
                }
            }

            let reduced = m.rref();
            prop_assert_eq!(reduced.0.rref(), reduced);
        }
    }
}

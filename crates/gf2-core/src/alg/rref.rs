//! Reduced row echelon form over GF(2): [`rref`] pivots in a fixed direction,
//! and [`ordered_column_elimination`] follows an explicit column preference
//! and returns the row transform that produced the reduced matrix.

use std::fmt;

use crate::matrix::BitMatrix;
use crate::BitVec;

/// Result of reduced row echelon form computation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RrefResult {
    /// Matrix in reduced row echelon form
    pub reduced: BitMatrix,

    /// Pivot column indices in ascending order; `pivot_cols[i]` pivots row `i`
    pub pivot_cols: Vec<usize>,

    /// Input row indices tracked through row swaps and final row ordering.
    pub row_perm: Vec<usize>,

    /// Rank of the matrix
    pub rank: usize,
}

/// Compute the reduced row echelon form (RREF) of a matrix over GF(2).
///
/// With `pivot_from_right` the pivot search runs over columns right to left,
/// otherwise left to right.
///
/// # Algorithm
///
/// Both pivot directions use an M4RI-style (`@/citation/AlbrechtBard2026`)
/// blocked schedule: pivot rows are collected in stripes, tables of row
/// combinations are built, and each non-pivot row clears the stripe with at
/// most one table-row XOR per table. [`TableSchedule::for_shape`] sizes the
/// stripes; [`rref_with_schedule`] takes another schedule.
///
/// # Complexity
///
/// O(m² × n / 64) word operations for dense `m × n` matrices.
pub fn rref(matrix: &BitMatrix, pivot_from_right: bool) -> RrefResult {
    rref_with_schedule(
        matrix,
        pivot_from_right,
        TableSchedule::for_shape(matrix.rows(), matrix.cols()),
    )
}

/// Runs [`rref`] with one table of `block_size` pivots per stripe, clamped to
/// `1..=10`; `block_size = 1` eliminates one pivot per stripe.
#[doc(hidden)]
#[cfg(any(test, feature = "test-support"))]
pub fn rref_with_block_size_for_test(
    matrix: &BitMatrix,
    pivot_from_right: bool,
    block_size: usize,
) -> RrefResult {
    rref_with_schedule(matrix, pivot_from_right, TableSchedule::new(block_size, 0))
}

/// Default block width for packed elimination.
pub(crate) fn default_block_size(cols: usize) -> usize {
    match cols {
        0..=64 => 4,
        65..=512 => 4,
        _ => 8,
    }
}

/// Pivot-stripe schedule of the blocked GF(2) elimination behind [`rref`]
/// and [`crate::alg::gauss::invert`].
///
/// Pivots are collected in stripes and split into tables of `table_bits`
/// pivots, each table holding every combination of its pivot rows. Ascending
/// column orders give a stripe as many tables as fit in `table_bytes`, at most
/// eight, the sources of one multi-source XOR pass, and at most
/// `⌊64 / table_bits⌋` with every stripe pivot inside one 64-column window;
/// each row then receives all of a stripe's tables in one pass. A budget below two tables, and every
/// other column order, gives one table per stripe. The schedule changes only
/// the cost, never the result.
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

    /// The default for a `rows × cols` matrix.
    ///
    /// A matrix within the detected per-core L2 cache gets one table per
    /// stripe, of eight pivots above 512 rows and four otherwise, since a
    /// table of `2^table_bits` rows serves every other row once; each pass
    /// already reads its rows from L2, so further tables only add per-row work.
    ///
    /// A larger matrix gets that L2 capacity for one stripe's tables, which a
    /// destination row reads in data-dependent order. With `T` tables of `b`
    /// pivots, each row of the stripe costs `T` table-row reads and one pass
    /// from beyond L2; counting both alike, `table_bits` is the `b` that
    /// minimises `(T + 1) / (b · T)` per pivot among those fitting at least
    /// two full-width tables.
    pub fn for_shape(rows: usize, cols: usize) -> Self {
        let l2 = crate::tuning::host_caches().l2;
        let row_bytes = cols.div_ceil(64).max(1) * 8;
        let fitting = |bits: usize| {
            let tables = l2 / (row_bytes << bits);
            (tables >= 2).then(|| tables.min((64 / bits).min(FUSED_SOURCES)))
        };
        let cost = |bits: usize, tables: usize| (tables + 1) as f64 / (bits * tables) as f64;
        let multi = (1..=10)
            .filter_map(|bits| fitting(bits).map(|tables| (bits, cost(bits, tables))))
            .min_by(|a, b| a.1.total_cmp(&b.1));
        match multi {
            Some((bits, _)) if rows.saturating_mul(row_bytes) > l2 => Self::new(bits, l2),
            _ => Self::new(default_block_size(rows), 0),
        }
    }

    fn bits(self) -> usize {
        self.table_bits.clamp(1, 10)
    }

    /// Tables per ascending stripe whose table rows hold `suffix_words` words.
    fn tables(self, suffix_words: usize) -> usize {
        let table_bytes = (suffix_words.max(1) * 8) << self.bits();
        (self.table_bytes / table_bytes).clamp(1, (64 / self.bits()).min(FUSED_SOURCES))
    }
}

/// Runs [`rref`] with an explicit [`TableSchedule`].
///
/// # Complexity
///
/// O(m² × n / 64) word operations for dense `m × n` matrices, plus
/// `2^table_bits` table-row XORs per table.
pub fn rref_with_schedule(
    matrix: &BitMatrix,
    pivot_from_right: bool,
    schedule: TableSchedule,
) -> RrefResult {
    let m = matrix.rows();
    let n = matrix.cols();

    if m == 0 || n == 0 {
        return RrefResult {
            reduced: matrix.clone(),
            pivot_cols: Vec::new(),
            row_perm: Vec::new(),
            rank: 0,
        };
    }

    let mut work = matrix.clone();
    let mut row_perm: Vec<_> = (0..m).collect();
    let swap = |a, b| row_perm.swap(a, b);
    let mut pivot_cols = if pivot_from_right {
        blocked_elimination::<false>(&mut work, n, |i| n - 1 - i, schedule.bits(), swap)
    } else {
        ascending_elimination(&mut work, n, schedule, swap)
    };
    let rank = pivot_cols.len();
    if pivot_from_right {
        pivot_cols.reverse();
        row_perm[..rank].reverse();
        for row in 0..rank / 2 {
            work.swap_rows(row, rank - row - 1);
        }
    }
    RrefResult {
        reduced: work,
        pivot_cols,
        row_perm,
        rank,
    }
}

/// For ascending columns the pivot row is zero before its pivot, so updates
/// may skip whole leading words. An arbitrary order updates the entire row.
fn blocked_elimination<const ASCENDING: bool>(
    work: &mut BitMatrix,
    cols: usize,
    column_at: impl Fn(usize) -> usize,
    block_size: usize,
    mut record_swap: impl FnMut(usize, usize),
) -> Vec<usize> {
    let block_size = block_size.clamp(1, 10);
    let xor = crate::kernels::ops::resolve_xor_inplace(work.stride_words());
    let mut pivots = Vec::new();
    let mut next = 0;
    while pivots.len() < work.rows() && next < cols {
        let block_start = pivots.len();
        while pivots.len() < work.rows() && next < cols && pivots.len() - block_start < block_size {
            let col = column_at(next);
            next += 1;
            let row = pivots.len();
            let block = &pivots[block_start..];
            if let Some(src) = find_block_pivot::<ASCENDING>(work, block_start, row, col, block) {
                if src != row {
                    work.swap_rows(src, row);
                    record_swap(src, row);
                }
                for (offset, &pivot) in block.iter().enumerate() {
                    let earlier = block_start + offset;
                    if work.get_unchecked(earlier, col) {
                        work.row_xor_from(earlier, row, if ASCENDING { pivot / 64 } else { 0 });
                    }
                }
                pivots.push(col);
            } else if ASCENDING
                && row <= work.rows().saturating_mul(3) / 4
                && !tail_has_nonzero_from(work, row, next)
            {
                next = cols;
            }
        }
        let block = &pivots[block_start..];
        if let Some(&first) = block.first() {
            eliminate_block(
                work,
                block_start,
                block,
                if ASCENDING { first / 64 } else { 0 },
                xor,
            );
        }
    }
    pivots
}

/// Eliminates over the columns `0..cols` in ascending order with `schedule`.
///
/// A multi-table stripe takes its pivots from one 64-column window,
/// `[lo, lo + 64)`, and searches them on the rows' windows alone through a
/// [`StripeBasis`]. Its tables then hold the combinations of the unreduced
/// pivot rows, `table_bits` rows per table, and every row, the pivot rows
/// included, receives at most one entry of each table in one pass.
pub(super) fn ascending_elimination(
    work: &mut BitMatrix,
    cols: usize,
    schedule: TableSchedule,
    mut record_swap: impl FnMut(usize, usize),
) -> Vec<usize> {
    let bits = schedule.bits();
    if schedule.tables(work.stride_words()) == 1 {
        return blocked_elimination::<true>(work, cols, |i| i, bits, record_swap);
    }
    let rows = work.rows();
    let xor = crate::kernels::ops::resolve_xor_inplace(work.stride_words());
    let xor_sources = crate::kernels::ops::resolve_xor_sources(work.stride_words());
    let mut basis = StripeBasis::default();
    let mut tables = Vec::new();
    let mut pivots = Vec::new();
    let mut next = 0;
    while pivots.len() < rows && next < cols {
        let start = pivots.len();
        let lo = next;
        let first_word = lo / 64;
        let suffix = work.stride_words() - first_word;
        let capacity = bits * schedule.tables(suffix);
        basis.clear();
        let mut missed = false;
        while pivots.len() < rows
            && next < cols
            && pivots.len() - start < capacity
            && next - lo < 64
        {
            let col = next;
            next += 1;
            let bit = 1u64 << (col - lo);
            let row = pivots.len();
            let found =
                (row..rows).find(|&r| basis.reduce(window(work.row_words(r), lo)) & bit != 0);
            let Some(src) = found else {
                missed = true;
                continue;
            };
            if src != row {
                work.swap_rows(src, row);
                record_swap(src, row);
            }
            basis.push(window(work.row_words(row), lo), bit);
            pivots.push(col);
        }
        let stripe = start..pivots.len();
        if !stripe.is_empty() {
            let entries = 1usize << bits;
            let groups = stripe.len().div_ceil(bits);
            if tables.len() < (groups << bits) * suffix {
                tables.resize((groups << bits) * suffix, 0);
            }
            for group in 0..groups {
                let group_start = start + group * bits;
                let group_rows = bits.min(stripe.end - group_start);
                let table = &mut tables[group * entries * suffix..][..entries * suffix];
                table[..suffix].fill(0);
                for idx in 1..1usize << group_rows {
                    let bit = idx.trailing_zeros() as usize;
                    let (before, after) = table.split_at_mut(idx * suffix);
                    let dst = &mut after[..suffix];
                    dst.copy_from_slice(&before[(idx & (idx - 1)) * suffix..][..suffix]);
                    xor(dst, &work.row_words(group_start + bit)[first_word..]);
                }
            }
            basis.index_bytes();
            let mask = entries as u64 - 1;
            for row in 0..rows {
                if let Some(ahead) = work
                    .row_words(rows.min(row + PREFETCH_ROWS) - 1)
                    .get(first_word)
                {
                    gf2_kernels_simd::prefetch_read_l1(core::ptr::from_ref(ahead).cast());
                }
                let combination = if stripe.contains(&row) {
                    basis.combination[row - start] ^ 1 << (row - start)
                } else {
                    basis.combination_of(window(work.row_words(row), lo))
                };
                let dst = &mut work.row_words_mut(row)[first_word..];
                let mut sources: [&[u64]; FUSED_SOURCES] = [&[]; FUSED_SOURCES];
                let (mut count, mut rest, mut entry) = (0, combination, 0);
                while rest != 0 {
                    let idx = (rest & mask) as usize;
                    if idx != 0 {
                        sources[count] = &tables[(entry | idx) * suffix..][..suffix];
                        count += 1;
                        if count == FUSED_SOURCES {
                            xor_sources(dst, &sources);
                            count = 0;
                        }
                    }
                    rest >>= bits;
                    entry += entries;
                }
                if count > 0 {
                    xor_sources(dst, &sources[..count]);
                }
            }
        }
        if missed
            && pivots.len() <= rows.saturating_mul(3) / 4
            && !tail_has_nonzero_from(work, pivots.len(), next)
        {
            next = cols;
        }
    }
    pivots
}

/// The pivot rows of one stripe, as seen through their 64-bit windows.
///
/// Row `i` of the stripe has pivot bit `pivot_bits[i]`; `reduced[i]` is its
/// window after reduction by the whole stripe, one on its own pivot and zero
/// on the others, and `combination[i]` names, with bit `j`, the unreduced
/// stripe rows whose sum gives that reduced row.
#[derive(Default)]
struct StripeBasis {
    pivot_bits: Vec<u64>,
    reduced: Vec<u64>,
    combination: Vec<u64>,
    /// `bytes[b][x]`: the combination that clears the pivots of window byte
    /// `first_byte + b` from a row whose byte there is `x`.
    bytes: Vec<[u64; 256]>,
    first_byte: usize,
}

impl StripeBasis {
    fn clear(&mut self) {
        self.pivot_bits.clear();
        self.reduced.clear();
        self.combination.clear();
    }

    /// The window `w` after reduction by every stripe row.
    fn reduce(&self, w: u64) -> u64 {
        (self.pivot_bits.iter().zip(&self.reduced)).fold(w, |r, (&pivot, &reduced)| {
            if w & pivot != 0 {
                r ^ reduced
            } else {
                r
            }
        })
    }

    /// Adds the unreduced pivot row whose window is `w` and whose pivot is
    /// `bit`, which `w` keeps after reduction.
    fn push(&mut self, w: u64, bit: u64) {
        let mut reduced = w;
        let mut combination = 1 << self.pivot_bits.len();
        for i in 0..self.pivot_bits.len() {
            if w & self.pivot_bits[i] != 0 {
                reduced ^= self.reduced[i];
                combination ^= self.combination[i];
            }
        }
        for i in 0..self.pivot_bits.len() {
            if self.reduced[i] & bit != 0 {
                self.reduced[i] ^= reduced;
                self.combination[i] ^= combination;
            }
        }
        self.pivot_bits.push(bit);
        self.reduced.push(reduced);
        self.combination.push(combination);
    }

    /// Fills the byte lookups of [`Self::combination_of`].
    fn index_bytes(&mut self) {
        let mut by_position = [0u64; 64];
        let mut pivots = 0;
        for (&bit, &combination) in self.pivot_bits.iter().zip(&self.combination) {
            by_position[bit.trailing_zeros() as usize] = combination;
            pivots |= bit;
        }
        self.first_byte = pivots.trailing_zeros() as usize / 8;
        let bytes = (63 - pivots.leading_zeros() as usize) / 8 + 1 - self.first_byte;
        self.bytes.resize(bytes, [0; 256]);
        for (b, lookup) in self.bytes.iter_mut().enumerate() {
            let at = &by_position[(self.first_byte + b) * 8..][..8];
            for x in 1..256usize {
                lookup[x] = lookup[x & (x - 1)] ^ at[x.trailing_zeros() as usize];
            }
        }
    }

    /// The combination of unreduced stripe rows that clears every stripe
    /// pivot from a row whose window is `w`.
    fn combination_of(&self, w: u64) -> u64 {
        (self.bytes.iter().enumerate()).fold(0, |c, (b, lookup)| {
            c ^ lookup[(w >> (8 * (self.first_byte + b))) as usize & 0xff]
        })
    }
}

/// The 64 bits of a row starting at column `lo`, zero past the row's end.
fn window(words: &[u64], lo: usize) -> u64 {
    let (word, shift) = (lo / 64, lo % 64);
    let low = words[word] >> shift;
    match words.get(word + 1) {
        Some(&high) if shift != 0 => low | high << (64 - shift),
        _ => low,
    }
}

fn tail_has_nonzero_from(work: &BitMatrix, start_row: usize, start_col: usize) -> bool {
    if start_row >= work.rows() || start_col >= work.cols() {
        return false;
    }

    let start_word = start_col / 64;
    let start_mask = !0u64 << (start_col & 63);
    for row in start_row..work.rows() {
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
#[inline(always)]
pub(super) fn find_block_pivot<const ASCENDING: bool>(
    work: &mut BitMatrix,
    start: usize,
    start_row: usize,
    col: usize,
    pivots: &[usize],
) -> Option<usize> {
    find_block_pivot_with::<ASCENDING>(work, start, start_row, col, pivots, |_, _| {})
}

pub(super) fn find_block_pivot_with<const ASCENDING: bool>(
    work: &mut BitMatrix,
    block_row_start: usize,
    start_row: usize,
    col: usize,
    block_pivots: &[usize],
    mut record_multiplier: impl FnMut(usize, usize),
) -> Option<usize> {
    for row in start_row..work.rows() {
        for (offset, &pivot_col) in block_pivots.iter().enumerate() {
            if work.get_unchecked(row, pivot_col) {
                record_multiplier(row, block_row_start + offset);
                work.row_xor_from(
                    row,
                    block_row_start + offset,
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

/// Table rows one pass of the multi-source XOR reads.
const FUSED_SOURCES: usize = 8;

/// How far ahead of its update a row's first word is prefetched, so that a
/// matrix beyond L2 arrives while earlier rows are updated.
const PREFETCH_ROWS: usize = 4;

/// Clears the pivot columns from every row outside the pivot stripe.
#[inline(always)]
pub(super) fn eliminate_block(
    work: &mut BitMatrix,
    start: usize,
    pivots: &[usize],
    first_word: usize,
    xor: crate::kernels::ops::XorInplaceFn,
) {
    eliminate_block_with::<false>(work, start, pivots, first_word, xor, |_, _| {});
}

/// Forward elimination preserves the echelon stripe and reports each trailing
/// row's combination of its pivots. Full reduction uses an identity stripe.
pub(super) fn eliminate_block_with<const FORWARD_ONLY: bool>(
    work: &mut BitMatrix,
    block_row_start: usize,
    block_pivots: &[usize],
    first_word: usize,
    xor: crate::kernels::ops::XorInplaceFn,
    mut record_multipliers: impl FnMut(usize, usize),
) {
    let block_rows = block_pivots.len();
    let suffix_words = work.stride_words() - first_word;
    if suffix_words == 0 {
        return;
    }

    let table_rows = 1usize << block_rows;
    let mut table = vec![0u64; table_rows * suffix_words];
    for idx in 1..table_rows {
        let bit = idx.trailing_zeros() as usize;
        let prev = idx & !(1usize << bit);

        let (before, after) = table.split_at_mut(idx * suffix_words);
        let prev_slice = &before[prev * suffix_words..prev * suffix_words + suffix_words];
        let dst = &mut after[..suffix_words];
        dst.copy_from_slice(prev_slice);
        xor(
            dst,
            &work.row_words(block_row_start + bit)[first_word..first_word + suffix_words],
        );
    }

    let first = block_pivots[0];
    let packed = first / 64 == block_pivots[block_rows - 1] / 64
        && block_pivots.windows(2).all(|cols| cols[1] == cols[0] + 1);
    if !FORWARD_ONLY {
        for row in 0..work.rows() {
            if (block_row_start..block_row_start + block_rows).contains(&row) {
                continue;
            }
            let table_idx = if packed {
                (work.row_words(row)[first / 64] >> (first & 63)) as usize & (table_rows - 1)
            } else {
                block_pivots.iter().enumerate().fold(0, |bits, (i, &col)| {
                    bits | ((work.get_unchecked(row, col) as usize) << i)
                })
            };
            if table_idx != 0 {
                let src_start = table_idx * suffix_words;
                work.row_xor_slice_from(
                    row,
                    first_word,
                    &table[src_start..src_start + suffix_words],
                );
            }
        }
        return;
    }

    let pattern = |suffix: &[u64]| {
        if packed {
            (suffix[first / 64 - first_word] >> (first & 63)) as usize & (table_rows - 1)
        } else {
            block_pivots.iter().enumerate().fold(0, |bits, (i, &col)| {
                let bit = (suffix[col / 64 - first_word] >> (col & 63)) & 1;
                bits | ((bit as usize) << i)
            })
        }
    };
    // On an echelon stripe the pivot submatrix is unit upper triangular.
    // Every pivot-bit pattern therefore names exactly one row combination.
    let mut coefficients = vec![0; table_rows];
    for (index, combination) in table.chunks_exact(suffix_words).enumerate() {
        coefficients[pattern(combination)] = index;
    }
    for row in block_row_start + block_rows..work.rows() {
        let bits = pattern(&work.row_words(row)[first_word..]);
        if bits != 0 {
            let table_idx = coefficients[bits];
            record_multipliers(row, table_idx);
            let src_start = table_idx * suffix_words;
            work.row_xor_slice_from(row, first_word, &table[src_start..src_start + suffix_words]);
        }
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
    /// not carry one entry per row of the eliminated matrix.
    ///
    /// # Complexity
    ///
    /// O(rows² / 64) word operations.
    pub fn apply_transform(&self, rhs: &BitVec) -> Result<BitVec, OrderedEliminationError> {
        self.check_untransformed_rhs(rhs)?;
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
    /// matrix.
    pub fn is_consistent(&self, transformed_rhs: &BitVec) -> Result<bool, OrderedEliminationError> {
        self.check_transformed_rhs(transformed_rhs)?;
        Ok((self.rank..self.reduced.rows()).all(|row| !transformed_rhs.get(row)))
    }

    // The dimension checks validate against the consuming operation's own
    // requirements, not only the reduced matrix: the fields are public, so a
    // caller-assembled or mutated result must error here rather than panic
    // inside the multiplication or the zero-row scan.

    /// `apply_transform` multiplies `transform · rhs`.
    fn check_untransformed_rhs(&self, rhs: &BitVec) -> Result<(), OrderedEliminationError> {
        let expected = self.transform.cols();
        if rhs.len() == expected && self.transform.rows() == self.reduced.rows() {
            Ok(())
        } else {
            Err(OrderedEliminationError::RightHandSideLength {
                expected,
                actual: rhs.len(),
            })
        }
    }

    /// `is_consistent` scans rows `rank..reduced.rows()` of `transformed_rhs`.
    fn check_transformed_rhs(&self, rhs: &BitVec) -> Result<(), OrderedEliminationError> {
        let expected = self.reduced.rows();
        if rhs.len() == expected && self.rank <= expected {
            Ok(())
        } else {
            Err(OrderedEliminationError::RightHandSideLength {
                expected,
                actual: rhs.len(),
            })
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
        &mut work,
        matrix.cols(),
        |i| preference[i],
        default_block_size(matrix.cols()),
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

    // Scalar row operations retain an independent oracle for the transform,
    // including its nonunique rows in the left null space.
    #[test]
    fn blocked_orders_match_scalar_row_operations() {
        use rand::{rngs::StdRng, seq::SliceRandom, Rng, SeedableRng};
        let mut rng = StdRng::seed_from_u64(0xc0bb2ab1);
        for rows in [0, 1, 7, 63, 64, 65] {
            for cols in [0, 1, 7, 63, 64, 65] {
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
                        let right = preference != &natural;
                        if right {
                            for r in 0..rank / 2 {
                                a.swap_rows(r, rank - r - 1);
                            }
                            pivots.reverse();
                            perm[..rank].reverse();
                        }
                        if cols == 0 {
                            perm.clear();
                        }
                        assert_eq!(
                            rref(&input, right),
                            RrefResult {
                                reduced: a,
                                row_perm: perm,
                                pivot_cols: pivots,
                                rank,
                            }
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn default_schedule_takes_several_tables_only_beyond_l2() {
        let l2 = crate::tuning::host_caches().l2;
        let (cols, row_bytes) = (4096, 512);
        let rows = l2 / row_bytes;
        assert_eq!(
            TableSchedule::for_shape(rows, cols),
            TableSchedule::new(default_block_size(rows), 0)
        );
        let beyond = TableSchedule::for_shape(rows + 1, cols);
        assert_eq!(beyond.table_bytes, l2);
        assert!(
            (2..=FUSED_SOURCES).contains(&beyond.tables(row_bytes / 8)),
            "{beyond:?}"
        );
    }

    /// Dependent rows and zero columns leave misses inside a pivot stripe, and
    /// the widths put stripes across word boundaries.
    #[test]
    fn table_schedules_match_scalar_elimination() {
        use rand::{rngs::StdRng, Rng, SeedableRng};
        let mut rng = StdRng::seed_from_u64(0x79e5_4637);
        for rows in [0, 1, 63, 64, 65, 130] {
            for cols in [0, 1, 8, 32, 63, 64, 65, 200] {
                let mut input = BitMatrix::zeros(rows, cols);
                for r in 0..rows {
                    for c in 0..cols {
                        let bit = if r % 5 == 4 {
                            input.get(r - 1, c) ^ input.get(r - 3, c)
                        } else {
                            c % 11 != 5 && rng.gen()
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
                if cols == 0 {
                    perm.clear();
                }
                let rank = pivots.len();
                let scalar = RrefResult {
                    reduced: a,
                    pivot_cols: pivots,
                    row_perm: perm,
                    rank,
                };
                let right_baseline = rref_with_schedule(&input, true, TableSchedule::new(1, 0));
                for table_bits in [1, 4, 8, 10] {
                    for table_bytes in [0, 1 << 10, 1 << 16, usize::MAX] {
                        let schedule = TableSchedule::new(table_bits, table_bytes);
                        let shape = (rows, cols, table_bits, table_bytes);
                        assert_eq!(
                            rref_with_schedule(&input, false, schedule),
                            scalar,
                            "{shape:?}"
                        );
                        assert_eq!(
                            rref_with_schedule(&input, true, schedule),
                            right_baseline,
                            "{shape:?}"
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
        let result = rref(&m, false);

        assert_eq!(result.rank, 0);
        assert_eq!(result.pivot_cols.len(), 0);
        assert_eq!(result.reduced.rows(), 0);
        assert_eq!(result.reduced.cols(), 0);
    }

    #[test]
    fn test_rref_single_element_zero() {
        let m = BitMatrix::zeros(1, 1);
        let result = rref(&m, false);

        assert_eq!(result.rank, 0);
        assert!(result.pivot_cols.is_empty());
    }

    #[test]
    fn test_rref_single_element_one() {
        let mut m = BitMatrix::zeros(1, 1);
        m.set(0, 0, true);
        let result = rref(&m, false);

        assert_eq!(result.rank, 1);
        assert_eq!(result.pivot_cols, vec![0]);
        assert!(result.reduced.get(0, 0));
    }

    #[test]
    fn test_rref_identity_2x2() {
        let m = BitMatrix::identity(2);
        let result = rref(&m, false);

        assert_eq!(result.rank, 2);
        assert_eq!(result.pivot_cols, vec![0, 1]);

        assert!(result.reduced.get(0, 0));
        assert!(!result.reduced.get(0, 1));
        assert!(!result.reduced.get(1, 0));
        assert!(result.reduced.get(1, 1));
    }

    #[test]
    fn test_rref_simple_2x3() {
        let mut m = BitMatrix::zeros(2, 3);
        m.set(0, 0, true);
        m.set(0, 2, true);
        m.set(1, 1, true);
        m.set(1, 2, true);

        let result = rref(&m, false);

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

        let result = rref(&m, false);

        assert_eq!(result.rank, 2);
        assert_eq!(result.pivot_cols, vec![0, 1]);

        assert!(result.reduced.get(0, 0));
        assert!(!result.reduced.get(0, 1));
        assert!(result.reduced.get(0, 2));
        assert!(!result.reduced.get(1, 0));
        assert!(result.reduced.get(1, 1));
        assert!(result.reduced.get(1, 2));
    }

    #[test]
    fn test_rref_rank_deficient() {
        let mut m = BitMatrix::zeros(2, 3);
        m.set(0, 0, true);
        m.set(0, 2, true);
        m.set(1, 0, true);
        m.set(1, 2, true);

        let result = rref(&m, false);

        assert_eq!(result.rank, 1);
        assert_eq!(result.pivot_cols, vec![0]);

        assert!(result.reduced.get(0, 0));
        assert!(!result.reduced.get(0, 1));
        assert!(result.reduced.get(0, 2));

        assert!(!result.reduced.get(1, 0));
        assert!(!result.reduced.get(1, 1));
        assert!(!result.reduced.get(1, 2));
    }

    #[test]
    fn test_rref_all_zeros() {
        let m = BitMatrix::zeros(3, 4);
        let result = rref(&m, false);

        assert_eq!(result.rank, 0);
        assert!(result.pivot_cols.is_empty());

        for r in 0..3 {
            for c in 0..4 {
                assert!(!result.reduced.get(r, c));
            }
        }
    }

    #[test]
    fn test_blocked_rref_boundary_full_rank_and_deficient() {
        for n in [0usize, 1, 63, 64, 65, 128, 129] {
            let full = boundary_full_rank(n);
            let full_prod = rref(&full, false);
            let full_baseline = rref_with_block_size_for_test(&full, false, 1);
            assert_eq!(full_prod, full_baseline, "full-rank boundary n={n}");
            assert_eq!(full_prod.rank, n, "full-rank boundary rank n={n}");

            let deficient = boundary_rank_deficient(n);
            let deficient_prod = rref(&deficient, false);
            let deficient_baseline = rref_with_block_size_for_test(&deficient, false, 1);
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

    /// `default_block_size` returns 8 only for `cols > 512`, which the
    /// boundary test and the proptests do not reach.
    #[test]
    fn test_blocked_rref_block_size_8_equivalence() {
        for n in [513usize, 1024] {
            let full = boundary_full_rank(n);
            let full_block_8 = rref_with_block_size_for_test(&full, false, 8);
            let full_baseline = rref_with_block_size_for_test(&full, false, 1);
            assert_eq!(
                full_block_8, full_baseline,
                "full-rank n={n} block=8 must match block=1 baseline"
            );

            let deficient = boundary_rank_deficient(n);
            let deficient_block_8 = rref_with_block_size_for_test(&deficient, false, 8);
            let deficient_baseline = rref_with_block_size_for_test(&deficient, false, 1);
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

        let result = rref(&m, true);

        // Pivots at columns 1 and 2, found right to left; each pivot column
        // holds a single one. Left-to-right pivoting yields columns [0, 1].
        assert_eq!(result.rank, 2);
        assert_eq!(result.pivot_cols, vec![1, 2]);
        let rows: Vec<Vec<bool>> = (0..2)
            .map(|r| (0..3).map(|c| result.reduced.get(r, c)).collect())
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

        let result = rref(&m, true);

        assert_eq!(result.rank, 2);
        assert_eq!(result.pivot_cols, vec![1, 64]);
        assert!(
            result.reduced.get(0, 0),
            "right-to-left row elimination must update lower columns in earlier words"
        );
        assert!(result.reduced.get(0, 1));
        assert!(result.reduced.get(1, 0));
        assert!(result.reduced.get(1, 64));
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

            let result = rref(&m, false);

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

            let result1 = rref(&m, false);
            let result2 = rref(&result1.reduced, false);

            prop_assert_eq!(result1.reduced, result2.reduced);
            prop_assert_eq!(result1.rank, result2.rank);
        }
    }
}

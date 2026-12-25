//! Equal-width table-row XORs for elimination and packed matrix products.

/// Extracts a 64-bit window at bit `lo` of each row (zero beyond its end)
/// and masks it with `pivot_mask`. For a nonzero pattern, group `g` XORs
/// entry `(g << bits) | ((pattern >> (g * bits)) mod 2^bits)` into the row
/// from `first_word`. The suffix occupies the last `stride - first_word`
/// words of each `table_stride`-word entry.
///
/// # Panics
///
/// For nonempty rows and groups, panics unless the rows are complete,
/// `lo / 64 < stride`, `first_word <= lo / 64`,
/// `table_stride >= stride - first_word`, `groups <= 8`, `1 <= bits <= 63`,
/// `groups * bits <= 64`, and `tables` holds at least `groups << bits`
/// entries of `table_stride` words.
pub type XorTableRowsFn = fn(
    rows: &mut [u64],
    stride: usize,
    lo: usize,
    first_word: usize,
    pivot_mask: u64,
    tables: &[u64],
    table_stride: usize,
    bits: usize,
    groups: usize,
);

/// Doubles a table by one bit: for each row `r` in `0..2^bit`, the last
/// `pivot.len()` words of row `2^bit + r` become the last `pivot.len()` words
/// of row `r` XOR `pivot`. Rows are `table_stride` words wide. Earlier words
/// of the written rows and all other rows are untouched.
///
/// # Panics
///
/// Panics unless `pivot.len() <= table_stride` and `table` holds at least
/// `2^(bit + 1)` rows of `table_stride` words.
pub type ExtendTableRowsFn = fn(table: &mut [u64], table_stride: usize, bit: usize, pivot: &[u64]);

/// Applies the [`ExtendTableRowsFn`] checks and returns the row count `2^bit`.
#[inline]
pub(crate) fn checked_extend(table: usize, table_stride: usize, bit: usize, pivot: usize) -> usize {
    assert!(
        pivot <= table_stride,
        "extend_table_rows: pivot of {pivot} words exceeds the row stride {table_stride}"
    );
    // `table >= stride * 2^(bit + 1)` as a shift, which cannot overflow.
    assert!(
        bit < usize::BITS as usize - 1 && table >> (bit + 1) >= table_stride,
        "extend_table_rows: {table} words do not hold 2^({bit} + 1) rows of {table_stride}"
    );
    1 << bit
}

/// Portable [`ExtendTableRowsFn`].
///
/// # Panics
///
/// As [`ExtendTableRowsFn`].
#[inline(always)]
pub fn extend_table_rows_scalar(table: &mut [u64], table_stride: usize, bit: usize, pivot: &[u64]) {
    let rows = checked_extend(table.len(), table_stride, bit, pivot.len());
    if pivot.is_empty() {
        return;
    }
    let skip = table_stride - pivot.len();
    let (lower, upper) = table.split_at_mut(rows * table_stride);
    for (prev, dst) in lower
        .chunks_exact(table_stride)
        .zip(upper.chunks_exact_mut(table_stride))
    {
        let prev = &prev[skip..];
        let dst = &mut dst[skip..];
        for i in 0..pivot.len() {
            let word = if skip == 0 { i } else { pivot.len() - 1 - i };
            dst[word] = prev[word] ^ pivot[word];
        }
    }
}

/// Rows ahead of the current one whose window word is prefetched, so that a
/// matrix beyond L2 arrives while earlier rows are updated.
pub(crate) const PREFETCH_ROWS: usize = 4;

/// Applies the [`XorTableRowsFn`] checks and returns the suffix word count
/// `s`, or `None` when the update does nothing.
#[allow(clippy::too_many_arguments)]
pub(crate) fn checked_suffix(
    rows: usize,
    stride: usize,
    lo: usize,
    first_word: usize,
    tables: usize,
    table_stride: usize,
    bits: usize,
    groups: usize,
) -> Option<usize> {
    if rows == 0 || groups == 0 {
        return None;
    }
    assert!(
        stride != 0 && rows.is_multiple_of(stride) && lo / 64 < stride && first_word <= lo / 64,
        "xor_table_rows: {rows} words are not rows of {stride} holding column {lo} from word {first_word}"
    );
    let suffix = stride - first_word;
    assert!(
        table_stride >= suffix,
        "table entry shorter than the XOR suffix"
    );
    let capacity = u32::try_from(bits)
        .ok()
        .and_then(|bits| (tables / table_stride).checked_shr(bits));
    assert!(
        groups <= 8
            && (1..=(64 / groups).min(63)).contains(&bits)
            && capacity.is_some_and(|capacity| capacity >= groups),
        "xor_table_rows: {tables} words do not hold {groups} tables of {bits} bits"
    );
    Some(suffix)
}

/// The 64 bits of `row` from bit `shift` of its first word, zero past its end.
#[inline(always)]
pub(crate) fn window(row: &[u64], shift: usize) -> u64 {
    match row.get(1) {
        Some(&high) if shift != 0 => row[0] >> shift | high << (64 - shift),
        _ => row[0] >> shift,
    }
}

/// Portable [`XorTableRowsFn`].
///
/// # Panics
///
/// As [`XorTableRowsFn`].
#[allow(clippy::too_many_arguments)]
pub fn xor_table_rows_scalar(
    rows: &mut [u64],
    stride: usize,
    lo: usize,
    first_word: usize,
    pivot_mask: u64,
    tables: &[u64],
    table_stride: usize,
    bits: usize,
    groups: usize,
) {
    let Some(suffix) = checked_suffix(
        rows.len(),
        stride,
        lo,
        first_word,
        tables.len(),
        table_stride,
        bits,
        groups,
    ) else {
        return;
    };
    let (first, shift) = (lo / 64, lo % 64);
    let ahead = (PREFETCH_ROWS - 1) * stride + first;
    // Each entry's XOR suffix is its last `suffix` words.
    let tables = &tables[table_stride - suffix..];
    let mut sources: [&[u64]; 8] = [&[]; 8];
    let mut remaining = rows;
    while let Some((row, tail)) = remaining.split_at_mut_checked(stride) {
        remaining = tail;
        if let Some(word) = remaining.get(ahead) {
            crate::prefetch_read_l1(core::ptr::from_ref(word).cast());
        }
        let pattern = window(&row[first..], shift) & pivot_mask;
        if pattern == 0 {
            continue;
        }
        for (group, slot) in sources[..groups].iter_mut().enumerate() {
            let row = (group << bits) | table_index(pattern, group * bits, bits);
            *slot = &tables[row * table_stride..][..suffix];
        }
        xor_source_chunk(&mut row[first_word..], &sources[..groups]);
    }
}

#[inline(always)]
pub(crate) fn table_index(pattern: u64, from: usize, bits: usize) -> usize {
    (pattern >> from & (u64::MAX >> (64 - bits))) as usize
}

/// One group of packed GF(2) product tables and the rows indexing them.
#[derive(Clone, Copy)]
pub struct ProductRows<'a> {
    /// Packed left operand, one row per destination row.
    pub left: &'a [u64],
    /// Words per left row.
    pub left_stride: usize,
    /// First inner column of the group.
    pub start: usize,
    /// Consecutive tables, each with `2^width` entries of `stride` words.
    pub tables: &'a [u64],
    /// Words per destination row.
    pub stride: usize,
    /// Index bits per table.
    pub width: usize,
    /// Tables in the group.
    pub count: usize,
}

impl std::fmt::Debug for ProductRows<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProductRows")
            .field("start", &self.start)
            .field("stride", &self.stride)
            .field("width", &self.width)
            .field("count", &self.count)
            .finish_non_exhaustive()
    }
}

impl ProductRows<'_> {
    /// Sources consumed in one fused XOR.
    pub const MAX_TABLES: usize = 8;
    /// Index bits per source when a full group fits in one word.
    pub const MAX_WIDTH: usize = u64::BITS as usize / Self::MAX_TABLES;

    pub(crate) fn check(self, words: usize) {
        assert!(
            self.stride != 0
                && words.is_multiple_of(self.stride)
                && self.start / 64 < self.left_stride
                && (words / self.stride).checked_mul(self.left_stride) == Some(self.left.len()),
            "xor_product_rows: incompatible row shapes"
        );
        assert!(
            (1..=Self::MAX_WIDTH).contains(&self.width)
                && (1..=Self::MAX_TABLES).contains(&self.count)
                && (self.tables.len() / self.stride) >> self.width >= self.count,
            "xor_product_rows: incomplete table group"
        );
    }

    #[inline(always)]
    pub(crate) fn offset(self, pattern: u64, group: usize) -> usize {
        let index = table_index(pattern, group * self.width, self.width);
        ((group << self.width) | index) * self.stride
    }
}

/// XORs the selected entries into each output row in one pass. Each index is
/// the next `width` bits of the left row from `start`, zero beyond the row.
///
/// # Panics
///
/// Panics for zero strides, partial or unequal row counts, a start outside
/// the left stride, a width or count outside 1..=8, or incomplete tables.
pub type XorProductRowsFn = fn(&mut [u64], ProductRows<'_>);

/// Portable [`XorProductRowsFn`].
///
/// # Panics
///
/// As [`XorProductRowsFn`].
pub fn xor_product_rows_scalar(rows: &mut [u64], group: ProductRows<'_>) {
    group.check(rows.len());
    let mut sources = [&[][..]; ProductRows::MAX_TABLES];
    let sources = &mut sources[..group.count];
    for (row, left) in rows
        .chunks_exact_mut(group.stride)
        .zip(group.left.chunks_exact(group.left_stride))
    {
        let pattern = window(&left[group.start / 64..], group.start % 64);
        for (i, source) in sources.iter_mut().enumerate() {
            *source = &group.tables[group.offset(pattern, i)..][..group.stride];
        }
        xor_source_chunk(row, sources);
    }
}

/// Portable multi-source XOR, the scalar form of `LogicalFns::xor_sources_fn`:
/// `dst[i] ^= s₀[i] ^ s₁[i] ^ …` over the shortest of `dst` and the sources,
/// with one load and store of `dst` per eight sources.
pub fn xor_sources_scalar(dst: &mut [u64], sources: &[&[u64]]) {
    let len = sources.iter().fold(dst.len(), |len, s| len.min(s.len()));
    let dst = &mut dst[..len];
    for chunk in sources.chunks(8) {
        xor_source_chunk(dst, chunk);
    }
}

/// XORs one to eight sources, each at least `dst.len()` words, into `dst`.
#[inline(always)]
fn xor_source_chunk(dst: &mut [u64], chunk: &[&[u64]]) {
    #[inline(always)]
    fn fused<const N: usize>(dst: &mut [u64], sources: &[&[u64]]) {
        let sources: [&[u64]; N] = core::array::from_fn(|k| &sources[k][..dst.len()]);
        for (i, word) in dst.iter_mut().enumerate() {
            *word = sources.iter().fold(*word, |acc, source| acc ^ source[i]);
        }
    }
    match chunk.len() {
        1 => fused::<1>(dst, chunk),
        2 => fused::<2>(dst, chunk),
        3 => fused::<3>(dst, chunk),
        4 => fused::<4>(dst, chunk),
        5 => fused::<5>(dst, chunk),
        6 => fused::<6>(dst, chunk),
        7 => fused::<7>(dst, chunk),
        _ => fused::<8>(dst, chunk),
    }
}

/// `(rows, stride, first_word, indices, table)`: XORs table row `indices[r]`
/// into the suffix from `first_word` of each `stride`-word row `r`. Table
/// rows are packed with width `stride - first_word`. Index zero leaves the
/// destination row alone.
///
/// # Panics
///
/// Panics if there is not one index per row. For nonempty `rows`, also
/// panics if `stride` is zero or does not divide `rows.len()`, `first_word`
/// is outside a row, or any index is outside the complete rows of `table`.
/// All checks precede any update.
pub type XorTableRowsIndexedFn = fn(&mut [u64], usize, usize, &[usize], &[u64]);

/// Validates the range and indices before either backend applies any XOR.
pub(crate) fn checked_indexed_suffix(
    rows: usize,
    stride: usize,
    first_word: usize,
    indices: &[usize],
    table_words: usize,
) -> Option<usize> {
    if rows == 0 && indices.is_empty() {
        return None;
    }
    assert!(
        stride != 0 && rows.is_multiple_of(stride) && first_word < stride,
        "xor_table_rows_indexed: {rows} words are not rows of {stride} holding word {first_word}"
    );
    let suffix = stride - first_word;
    let entries = table_words / suffix;
    assert!(
        indices.len() == rows / stride && indices.iter().all(|&key| key < entries),
        "xor_table_rows_indexed: expected one index per row below {entries}"
    );
    Some(suffix)
}

/// Portable [`XorTableRowsIndexedFn`].
///
/// # Panics
///
/// As [`XorTableRowsIndexedFn`].
pub fn xor_table_rows_indexed_scalar(
    rows: &mut [u64],
    stride: usize,
    first_word: usize,
    indices: &[usize],
    table: &[u64],
) {
    let Some(suffix) = checked_indexed_suffix(rows.len(), stride, first_word, indices, table.len())
    else {
        return;
    };
    match suffix {
        1 => xor_indexed_narrow::<1>(rows, stride, indices, table),
        2 => xor_indexed_narrow::<2>(rows, stride, indices, table),
        3 => xor_indexed_narrow::<3>(rows, stride, indices, table),
        4 => xor_indexed_narrow::<4>(rows, stride, indices, table),
        _ => {
            for (row, &key) in rows.chunks_exact_mut(stride).zip(indices) {
                if key != 0 {
                    let entry = &table[key * suffix..][..suffix];
                    xor_source_chunk(&mut row[first_word..], &[entry]);
                }
            }
        }
    }
}

/// Suffixes of at most four words, at a width the compiler unrolls.
#[inline]
fn xor_indexed_narrow<const N: usize>(
    rows: &mut [u64],
    stride: usize,
    indices: &[usize],
    table: &[u64],
) {
    let table = table.as_chunks::<N>().0;
    for (row, &key) in rows.chunks_exact_mut(stride).zip(indices) {
        if key != 0 {
            let dst = row.last_chunk_mut::<N>().unwrap();
            let src = &table[key];
            for i in 0..N {
                dst[i] ^= src[i];
            }
        }
    }
}

/// `(rows, words, indices, depth, tables, order)` XORs one entry from each
/// of `depth` tables into each `words`-wide row. For row `r`, table `p`
/// contributes entry `indices[r · depth + p] & (order − 1)`. Each table
/// holds `order` consecutive entries of `words` words.
///
/// # Panics
///
/// Panics if `words` or `depth` is zero, `order` is not a power of two,
/// `rows` contains a partial row, `indices` does not hold exactly `depth`
/// bytes per row, or `tables` has fewer than `depth · order · words` words.
/// All checks precede any update.
pub type XorTableRowsAccumulateFn = fn(&mut [u64], usize, &[u8], usize, &[u64], usize);

pub(crate) fn check_accumulate_shape(
    row_words: usize,
    words: usize,
    index_count: usize,
    depth: usize,
    table_words: usize,
    order: usize,
) {
    assert!(
        words != 0 && row_words.is_multiple_of(words),
        "xor_table_rows_accumulate: {row_words} words are not complete rows of {words}"
    );
    assert!(
        depth != 0 && (row_words / words).checked_mul(depth) == Some(index_count),
        "xor_table_rows_accumulate: expected {depth} indices per row"
    );
    assert!(
        order.is_power_of_two()
            && depth.checked_mul(order).and_then(|n| n.checked_mul(words))
                .is_some_and(|required| table_words >= required),
        "xor_table_rows_accumulate: expected {depth} tables of power-of-two order {order} and width {words}"
    );
}

/// Portable [`XorTableRowsAccumulateFn`].
///
/// # Panics
///
/// As [`XorTableRowsAccumulateFn`].
pub fn xor_table_rows_accumulate_scalar(
    rows: &mut [u64],
    words: usize,
    indices: &[u8],
    depth: usize,
    tables: &[u64],
    order: usize,
) {
    check_accumulate_shape(rows.len(), words, indices.len(), depth, tables.len(), order);
    accumulate(rows, words, indices, depth, tables, order);
}

#[inline(always)]
fn accumulate_row<const W: usize>(
    left: &[u8],
    row: &mut [u64; W],
    entries: &[[u64; W]],
    order: usize,
) {
    let mut sums = *row;
    for (p, &index) in left.iter().enumerate() {
        let product = &entries[p * order + (usize::from(index) & (order - 1))];
        for (sum, &value) in sums.iter_mut().zip(product) {
            *sum ^= value;
        }
    }
    *row = sums;
}

#[inline(always)]
fn accumulate_words<const W: usize>(
    coefficients: &[u8],
    tables: &[u64],
    order: usize,
    depth: usize,
    out: &mut [u64],
) {
    let (entries, _) = tables.as_chunks::<W>();
    let (rows, _) = out.as_chunks_mut::<W>();
    // A complete word of byte coefficients gives the compiler a fixed trip count.
    const D: usize = size_of::<u64>();
    if depth == D {
        let entries = &entries[..D * order];
        for (left, row) in coefficients.as_chunks::<D>().0.iter().zip(rows) {
            accumulate_row(left, row, entries, order);
        }
    } else {
        let entries = &entries[..depth * order];
        for (left, row) in coefficients.chunks_exact(depth).zip(rows) {
            accumulate_row(left, row, entries, order);
        }
    }
}

#[inline(always)]
pub(crate) fn accumulate(
    rows: &mut [u64],
    words: usize,
    indices: &[u8],
    depth: usize,
    tables: &[u64],
    order: usize,
) {
    // Keep a complete power-of-two tile in registers across coefficient lookups.
    match words {
        1 => accumulate_words::<1>(indices, tables, order, depth, rows),
        2 => accumulate_words::<2>(indices, tables, order, depth, rows),
        4 => accumulate_words::<4>(indices, tables, order, depth, rows),
        8 => accumulate_words::<8>(indices, tables, order, depth, rows),
        16 => accumulate_words::<16>(indices, tables, order, depth, rows),
        _ => {
            for (left, row) in indices
                .chunks_exact(depth)
                .zip(rows.chunks_exact_mut(words))
            {
                for (&index, table) in left.iter().zip(tables.chunks_exact(order * words)) {
                    let start = (usize::from(index) & (order - 1)) * words;
                    for (sum, &value) in row.iter_mut().zip(&table[start..start + words]) {
                        *sum ^= value;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod product_tests {
    use super::*;

    #[test]
    fn product_rows_reject_incomplete_groups_before_writing() {
        let group = ProductRows {
            left: &[1],
            left_stride: 1,
            start: 0,
            tables: &[0, 1],
            stride: 1,
            width: 1,
            count: 1,
        };
        let simd = crate::contract::require_detected("avx2", crate::detect());
        for update in [
            xor_product_rows_scalar as XorProductRowsFn,
            simd.xor_product_rows_fn,
        ] {
            for invalid in [
                ProductRows {
                    tables: &[0],
                    ..group
                },
                ProductRows { count: 9, ..group },
                ProductRows { width: 0, ..group },
                ProductRows { left: &[], ..group },
                ProductRows { start: 64, ..group },
            ] {
                let mut row = [42];
                assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    update(&mut row, invalid);
                }))
                .is_err());
                assert_eq!(row, [42]);
            }
        }
    }

    #[test]
    fn product_rows_match_independent_bit_indices() {
        for stride in [1, 3, 4, 5, 8, 17] {
            for count in 1..=8 {
                for width in [1, 5, 8] {
                    let tables: Vec<_> = (0..((count * stride) << width))
                        .map(|i| (i as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15))
                        .collect();
                    let left = [u64::MAX, 0, 0xabc0, 0xdead_beef, 1 << 63, 1 << 62];
                    for start in [0, 1, 63, 64, 65] {
                        let group = ProductRows {
                            left: &left,
                            left_stride: 2,
                            start,
                            tables: &tables,
                            stride,
                            width,
                            count,
                        };
                        let mut expected = vec![42; 3 * stride];
                        for (row, input) in expected
                            .chunks_exact_mut(stride)
                            .zip(left.as_chunks::<2>().0)
                        {
                            for i in 0..count {
                                let mut index = 0;
                                for bit in 0..width {
                                    let col = start + i * width + bit;
                                    if col < 128 && (input[col / 64] >> (col % 64)) & 1 != 0 {
                                        index |= 1 << bit;
                                    }
                                }
                                let offset = ((i << width) + index) * stride;
                                for (j, word) in row.iter_mut().enumerate() {
                                    *word ^= tables[offset + j];
                                }
                            }
                        }
                        let simd = crate::contract::require_detected("avx2", crate::detect());
                        for update in [
                            xor_product_rows_scalar as XorProductRowsFn,
                            simd.xor_product_rows_fn,
                        ] {
                            let mut rows = vec![42; expected.len()];
                            update(&mut rows, group);
                            assert_eq!(rows, expected);
                        }
                    }
                }
            }
        }
    }
}

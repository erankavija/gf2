//! Equal-width table update of the fused GF(2) elimination stripe.

/// `(rows, stride, lo, pivot_mask, tables, bits, groups)`: clears a window of
/// pivot columns from each `stride`-word row of `rows` with `groups` tables of
/// `2^bits` combination rows.
///
/// With `w = lo / 64` and `s = stride - w`, a row's 64 bits from column `lo`,
/// zero past the row's end and masked by `pivot_mask`, form its pattern. A
/// nonzero pattern XORs into the row's words from `w` the `s`-word table row
/// `(g << bits) | ((pattern >> (g · bits)) mod 2^bits)` of `tables` for each
/// `g < groups`.
///
/// # Panics
///
/// Unless `rows` is empty or `groups` is zero, panics if `stride` is zero or
/// does not divide `rows.len()`, if `lo ≥ 64 · stride`, if `bits` is zero or
/// above 63, if `groups > 8` or `groups · bits > 64`, or if `tables` holds
/// fewer than `(groups << bits) · s` words.
pub type XorTableRowsFn = fn(&mut [u64], usize, usize, u64, &[u64], usize, usize);

/// Rows ahead of the current one whose window word is prefetched, so that a
/// matrix beyond L2 arrives while earlier rows are updated.
pub(crate) const PREFETCH_ROWS: usize = 4;

/// Applies the [`XorTableRowsFn`] checks and returns the suffix word count
/// `s`, or `None` when the update does nothing.
pub(crate) fn checked_suffix(
    rows: usize,
    stride: usize,
    lo: usize,
    tables: usize,
    bits: usize,
    groups: usize,
) -> Option<usize> {
    if rows == 0 || groups == 0 {
        return None;
    }
    assert!(
        stride != 0 && rows.is_multiple_of(stride) && lo / 64 < stride,
        "xor_table_rows: {rows} words are not rows of {stride} holding column {lo}"
    );
    let suffix = stride - lo / 64;
    // `tables / suffix >> bits ≥ groups` is `tables ≥ (groups << bits) · suffix`.
    let capacity = u32::try_from(bits)
        .ok()
        .and_then(|bits| (tables / suffix).checked_shr(bits));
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
pub fn xor_table_rows_scalar(
    rows: &mut [u64],
    stride: usize,
    lo: usize,
    pivot_mask: u64,
    tables: &[u64],
    bits: usize,
    groups: usize,
) {
    let Some(suffix) = checked_suffix(rows.len(), stride, lo, tables.len(), bits, groups) else {
        return;
    };
    let (first, shift) = (lo / 64, lo % 64);
    let count = rows.len() / stride;
    let mut sources: [&[u64]; 8] = [&[]; 8];
    for row in 0..count {
        let ahead = row.saturating_add(PREFETCH_ROWS).min(count - 1);
        crate::prefetch_read_l1(core::ptr::from_ref(&rows[ahead * stride + first]).cast());
        let dst = &mut rows[row * stride + first..][..suffix];
        let pattern = window(dst, shift) & pivot_mask;
        if pattern == 0 {
            continue;
        }
        for (group, slot) in sources[..groups].iter_mut().enumerate() {
            let row = (group << bits) | table_index(pattern, group * bits, bits);
            *slot = &tables[row * suffix..][..suffix];
        }
        xor_source_chunk(dst, &sources[..groups]);
    }
}

#[inline(always)]
pub(crate) fn table_index(pattern: u64, from: usize, bits: usize) -> usize {
    (pattern >> from & (u64::MAX >> (64 - bits))) as usize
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

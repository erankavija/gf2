//! Equal-width table update of the fused GF(2) elimination stripe.

/// Source of the combination-table indices for a row range.
#[derive(Clone, Copy)]
pub enum TableRowIndex<'a> {
    /// Masked 64-bit window starting at `lo`, zero-extended past the last word.
    /// The update starts at word `lo / 64`.
    Window { lo: usize, mask: u64 },
    /// One precomputed index per row, indexing a single table. The update
    /// starts at `first_word`.
    Indices {
        first_word: usize,
        rows: &'a [usize],
    },
}

/// `(rows, stride, index, tables, bits, groups)`: for each `stride`-word
/// row, XORs the selected suffix from each of `groups` tables of `2^bits`
/// combination rows. Group `g` consumes the `bits` pattern bits at `g * bits`.
/// A zero pattern leaves the row alone.
///
/// # Panics
///
/// Unless `rows` is empty or `groups` is zero, panics if `stride` is zero or
/// does not divide `rows.len()`, if the update starts outside a row, if
/// `bits` is zero or above 63, if `groups > 8` or `groups · bits > 64`, or if
/// the tables are too short. With precomputed indices, requires one table and
/// one in-bounds index per row.
pub type XorTableRowsFn = fn(&mut [u64], usize, TableRowIndex<'_>, &[u64], usize, usize);

/// Rows ahead of the current one whose window word is prefetched, so that a
/// matrix beyond L2 arrives while earlier rows are updated.
pub(crate) const PREFETCH_ROWS: usize = 4;

/// Validates the range and tables, returning the suffix width.
pub(crate) fn checked_suffix(
    rows: usize,
    stride: usize,
    index: TableRowIndex<'_>,
    tables: usize,
    bits: usize,
    groups: usize,
) -> Option<usize> {
    if rows == 0 || groups == 0 {
        return None;
    }
    let first = match index {
        TableRowIndex::Window { lo, .. } => lo / 64,
        TableRowIndex::Indices { first_word, .. } => first_word,
    };
    assert!(
        stride != 0 && rows.is_multiple_of(stride) && first < stride,
        "xor_table_rows: {rows} words are not rows of {stride} holding word {first}"
    );
    let suffix = stride - first;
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
    if let TableRowIndex::Indices { rows: indices, .. } = index {
        // The OR of the indices is below `2^bits` exactly when their maximum is.
        let keys = indices.iter().fold(0, |keys, &key| keys | key);
        assert!(
            groups == 1 && indices.len() == rows / stride && keys >> bits == 0,
            "xor_table_rows: expected one index per row below 2^{bits} into one table"
        );
    }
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
    index: TableRowIndex<'_>,
    tables: &[u64],
    bits: usize,
    groups: usize,
) {
    let Some(suffix) = checked_suffix(rows.len(), stride, index, tables.len(), bits, groups) else {
        return;
    };
    match index {
        TableRowIndex::Window { lo, mask } => {
            let (first, shift) = (lo / 64, lo % 64);
            if groups == 1 {
                for words in rows.chunks_exact_mut(stride) {
                    let dst = &mut words[first..];
                    let pattern = window(dst, shift) & mask;
                    if pattern != 0 {
                        xor_entry(dst, tables, table_index(pattern, 0, bits));
                    }
                }
                return;
            }
            let count = rows.len() / stride;
            let mut sources: [&[u64]; 8] = [&[]; 8];
            for row in 0..count {
                let ahead = row.saturating_add(PREFETCH_ROWS).min(count - 1);
                crate::prefetch_read_l1(core::ptr::from_ref(&rows[ahead * stride + first]).cast());
                let dst = &mut rows[row * stride + first..][..suffix];
                let pattern = window(dst, shift) & mask;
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
        TableRowIndex::Indices { rows: indices, .. } => {
            xor_indexed_scalar(rows, stride, suffix, tables, bits, indices);
        }
    }
}

/// Applies checked indices with a fixed-width loop for short suffixes.
fn xor_indexed_scalar(
    rows: &mut [u64],
    stride: usize,
    suffix: usize,
    tables: &[u64],
    bits: usize,
    indices: &[usize],
) {
    let tables = &tables[..(1 << bits) * suffix];
    match suffix {
        1 => xor_indexed_narrow::<1>(rows, stride, tables, indices),
        2 => xor_indexed_narrow::<2>(rows, stride, tables, indices),
        3 => xor_indexed_narrow::<3>(rows, stride, tables, indices),
        4 => xor_indexed_narrow::<4>(rows, stride, tables, indices),
        _ => {
            for (row, &key) in rows.chunks_exact_mut(stride).zip(indices) {
                if key != 0 {
                    xor_entry(&mut row[stride - suffix..], tables, key);
                }
            }
        }
    }
}

#[inline]
fn xor_indexed_narrow<const N: usize>(
    rows: &mut [u64],
    stride: usize,
    table: &[u64],
    indices: &[usize],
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

/// XORs table row `key` of `dst.len()` words into `dst`.
#[inline(always)]
fn xor_entry(dst: &mut [u64], tables: &[u64], key: usize) {
    let entry = &tables[key * dst.len()..][..dst.len()];
    for (dst, &src) in dst.iter_mut().zip(entry) {
        *dst ^= src;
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

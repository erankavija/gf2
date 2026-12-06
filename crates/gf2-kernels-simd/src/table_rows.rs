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
/// does not divide `rows.len()`, if `lo ≥ 64 · stride`, if `bits` is zero, if
/// `groups > 8` or `groups · bits > 64`, or if `tables` holds fewer than
/// `(groups << bits) · s` words.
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
        stride != 0 && rows.is_multiple_of(stride),
        "xor_table_rows: {rows} words are not whole rows of {stride}"
    );
    assert!(
        lo / 64 < stride,
        "xor_table_rows: column {lo} beyond the row"
    );
    assert!(
        bits != 0 && groups <= 8 && groups * bits <= 64,
        "xor_table_rows: {groups} tables of {bits} bits"
    );
    let suffix = stride - lo / 64;
    let needed = 1usize
        .checked_shl(bits as u32)
        .and_then(|entries| entries.checked_mul(groups))
        .and_then(|rows| rows.checked_mul(suffix));
    assert!(
        needed.is_some_and(|needed| needed <= tables),
        "xor_table_rows: {tables} table words are too few"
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
        match groups {
            1 => fused::<1>(dst, &sources),
            2 => fused::<2>(dst, &sources),
            3 => fused::<3>(dst, &sources),
            4 => fused::<4>(dst, &sources),
            5 => fused::<5>(dst, &sources),
            6 => fused::<6>(dst, &sources),
            7 => fused::<7>(dst, &sources),
            _ => fused::<8>(dst, &sources),
        }
    }
}

/// The `bits`-bit field of `pattern` from bit `from`.
#[inline(always)]
pub(crate) fn table_index(pattern: u64, from: usize, bits: usize) -> usize {
    (pattern >> from & (u64::MAX >> (64 - bits))) as usize
}

#[inline(always)]
fn fused<const N: usize>(dst: &mut [u64], sources: &[&[u64]; 8]) {
    let sources: [&[u64]; N] = core::array::from_fn(|k| &sources[k][..dst.len()]);
    for (i, word) in dst.iter_mut().enumerate() {
        *word = sources.iter().fold(*word, |acc, source| acc ^ source[i]);
    }
}

#![allow(clippy::many_single_char_names)]
use crate::LogicalFns;
use core::arch::x86_64::*;

const M4RM_TILE_ROWS: usize = 8;
const M4RM_TILE_WORDS: usize = 4;

/// # Safety
///
/// `ptr` is valid for a 32-byte read at any alignment, nothing writes those
/// bytes during the call, and the host supports AVX.
#[inline(always)]
unsafe fn loadu(ptr: *const u8) -> __m256i {
    _mm256_loadu_si256(ptr as *const __m256i)
}

/// # Safety
///
/// `ptr` is valid for a 32-byte write at any alignment into a buffer the
/// caller holds exclusively, and the host supports AVX.
#[inline(always)]
unsafe fn storeu(ptr: *mut u8, v: __m256i) {
    _mm256_storeu_si256(ptr as *mut __m256i, v)
}

/// XORs the common prefix of two word slices using the AVX2 body.
///
/// # Safety
///
/// The caller must have passed runtime AVX2 detection; the safe logical
/// function bundle keeps the scalar fallback reachable on other hosts. Rust
/// slice validity and exclusive `dst` borrowing cover pointer validity and
/// mutable aliasing. Every vector spans four words inside the common prefix,
/// and the scalar suffix stays inside both slices.
#[target_feature(enable = "avx2")]
unsafe fn avx2_xor_into(dst: &mut [u64], src: &[u64]) {
    let len = dst.len().min(src.len());
    let nvec = len / 4; // 4 u64 per 256-bit vector
    let dst_ptr = dst.as_mut_ptr() as *mut u8;
    let src_ptr = src.as_ptr() as *const u8;
    let mut i = 0usize;
    while i < nvec {
        let off = (i * 32) as isize;
        let a = loadu(dst_ptr.offset(off));
        let b = loadu(src_ptr.offset(off));
        let r = _mm256_xor_si256(a, b);
        storeu(dst_ptr.offset(off), r);
        i += 1;
    }
    for j in (nvec * 4)..len {
        *dst.get_unchecked_mut(j) ^= *src.get_unchecked(j);
    }
}

/// XORs `N` sources into `dst` with one load and one store of each `dst`
/// vector.
///
/// # Safety
///
/// The host supports AVX2 and `sources` holds at least `N` slices. Loads and
/// stores stay inside the common prefix and `dst` is exclusively borrowed.
#[target_feature(enable = "avx2")]
unsafe fn avx2_xor_sources_into<const N: usize>(dst: &mut [u64], sources: &[&[u64]]) {
    let slices: [&[u64]; N] = core::array::from_fn(|k| *sources.get_unchecked(k));
    let len = slices.iter().fold(dst.len(), |len, s| len.min(s.len()));
    xor_sources_raw(dst.as_mut_ptr(), slices.map(<[u64]>::as_ptr), len);
}

/// # Safety
///
/// The host supports AVX2. `dst` and every source are aligned to `u64`, and
/// all their `len` words are initialized; `dst` is valid for reads and writes
/// of `len` words that nothing else accesses during the call, and each source
/// is valid for reads of `len` words.
#[target_feature(enable = "avx2")]
#[inline]
unsafe fn xor_sources_raw<const N: usize>(dst_ptr: *mut u64, src: [*const u64; N], len: usize) {
    let vectors = len / VECTOR_WORDS;
    xor_full_vectors(dst_ptr, src, vectors / 2, !vectors.is_multiple_of(2));
    let mut i = vectors * VECTOR_WORDS;
    while i < len {
        let mut acc = *dst_ptr.add(i);
        for s in src {
            acc ^= *s.add(i);
        }
        *dst_ptr.add(i) = acc;
        i += 1;
    }
}

/// # Safety
///
/// As for `xor_sources_raw`, over `2 * pairs + usize::from(odd)` full vectors.
#[target_feature(enable = "avx2")]
#[inline]
unsafe fn xor_full_vectors<const N: usize>(
    dst: *mut u64,
    src: [*const u64; N],
    pairs: usize,
    odd: bool,
) {
    let mut i = 0;
    while i < pairs {
        let at = i * (2 * VECTOR_WORDS);
        let mut a = loadu(dst.add(at).cast());
        let mut b = loadu(dst.add(at + VECTOR_WORDS).cast());
        for source in src {
            a = _mm256_xor_si256(a, loadu(source.add(at).cast()));
            b = _mm256_xor_si256(b, loadu(source.add(at + VECTOR_WORDS).cast()));
        }
        storeu(dst.add(at).cast(), a);
        storeu(dst.add(at + VECTOR_WORDS).cast(), b);
        i += 1;
    }
    if odd {
        let at = pairs * (2 * VECTOR_WORDS);
        let mut a = loadu(dst.add(at).cast());
        for source in src {
            a = _mm256_xor_si256(a, loadu(source.add(at).cast()));
        }
        storeu(dst.add(at).cast(), a);
    }
}

/// # Safety
///
/// The host supports AVX2, `pivot.len() <= table_stride`, and `table` holds
/// at least `2 * rows` rows of `table_stride` words.
#[target_feature(enable = "avx2")]
unsafe fn avx2_extend_table_rows(
    table: &mut [u64],
    table_stride: usize,
    rows: usize,
    pivot: &[u64],
) {
    let len = pivot.len();
    let skip = table_stride - len;
    let vectors = len / VECTOR_WORDS * VECTOR_WORDS;
    let (lower, upper) = table.split_at_mut(rows * table_stride);
    let (lower, upper) = (lower.as_ptr(), upper.as_mut_ptr());
    for row in 0..rows {
        // SAFETY: `row < rows`, so both rows lie within their halves, and
        // `skip + len == table_stride` keeps every access inside the row.
        // The halves are disjoint.
        let (prev, dst) = unsafe {
            (
                lower.add(row * table_stride + skip),
                upper.add(row * table_stride + skip),
            )
        };
        let mut i = 0;
        while i < vectors {
            // SAFETY: `i + VECTOR_WORDS <= vectors <= len`, so each 32-byte
            // access lies within the pivot suffix of the row.
            unsafe {
                let sum = _mm256_xor_si256(
                    loadu(prev.add(i).cast()),
                    loadu(pivot.as_ptr().add(i).cast()),
                );
                storeu(dst.add(i).cast(), sum);
            }
            i += VECTOR_WORDS;
        }
        for (i, word) in pivot.iter().enumerate().skip(vectors) {
            // SAFETY: `i < len` as above.
            unsafe { *dst.add(i) = *prev.add(i) ^ word };
        }
    }
}

/// # Safety
///
/// The host supports AVX2, `N` is in `1..=8`, and `checked_suffix` returned
/// `suffix` for these arguments with `groups = N`, so `tables` holds `N` full
/// tables of `2^bits` entries of `table_stride >= suffix` words. The key
/// and destination suffix both lie within each row.
#[allow(clippy::too_many_arguments)]
#[target_feature(enable = "avx2")]
unsafe fn avx2_xor_table_rows<const N: usize>(
    rows: &mut [u64],
    stride: usize,
    lo: usize,
    first_word: usize,
    pivot_mask: u64,
    tables: &[u64],
    table_stride: usize,
    bits: usize,
    suffix: usize,
) {
    macro_rules! update {
        ($remainder:literal) => {
            table_rows_with_remainder::<N, $remainder>(
                rows,
                stride,
                lo,
                first_word,
                pivot_mask,
                tables,
                table_stride,
                bits,
                suffix,
            )
        };
    }
    // Every row has the same partial vector. Select its width once per batch.
    match suffix % VECTOR_WORDS {
        0 => update!(0),
        1 => update!(1),
        2 => update!(2),
        _ => update!(3),
    }
}

/// # Safety
///
/// As for `avx2_xor_table_rows`, and `PREFIX == suffix % VECTOR_WORDS`.
#[allow(clippy::too_many_arguments)]
#[target_feature(enable = "avx2")]
unsafe fn table_rows_with_remainder<const N: usize, const PREFIX: usize>(
    rows: &mut [u64],
    stride: usize,
    lo: usize,
    first_word: usize,
    pivot_mask: u64,
    tables: &[u64],
    table_stride: usize,
    bits: usize,
    suffix: usize,
) {
    use crate::table_rows::{table_index, PREFETCH_ROWS};
    let (first, shift) = (lo / 64, lo % 64);
    let vectors = suffix / VECTOR_WORDS;
    let tables = tables.as_ptr().add(table_stride - suffix + PREFIX);
    let high = usize::from(first + 1 < stride);
    // When the key ends in the final word its missing high bits are zero.
    let mask = if high == 0 {
        pivot_mask & (u64::MAX >> shift)
    } else {
        pivot_mask
    };
    for row in rows.chunks_exact_mut(stride) {
        let key = row.as_ptr().add(first);
        crate::prefetch_read_l1(key.wrapping_add(PREFETCH_ROWS.wrapping_mul(stride)).cast());
        let pair = (*key as u128) | ((*key.add(high) as u128) << 64);
        let pattern = (pair >> shift) as u64 & mask;
        if pattern == 0 {
            continue;
        }
        let src: [*const u64; N] = core::array::from_fn(|group| {
            let entry = (group << bits) | table_index(pattern, group * bits, bits);
            tables.add(entry * table_stride)
        });
        let dst = row.as_mut_ptr().add(first_word + PREFIX);
        // Full vectors follow the common partial vector at the start of the
        // suffix. Compact entries permit the same unaligned loads.
        xor_full_vectors(dst, src, vectors / 2, !vectors.is_multiple_of(2));
        if PREFIX >= 2 {
            let mut value = _mm_loadu_si128(dst.sub(2).cast());
            for source in src {
                value = _mm_xor_si128(value, _mm_loadu_si128(source.sub(2).cast()));
            }
            _mm_storeu_si128(dst.sub(2).cast(), value);
        }
        if PREFIX & 1 != 0 {
            *dst.sub(PREFIX) ^= src
                .into_iter()
                .fold(0, |sum, source| sum ^ *source.sub(PREFIX));
        }
    }
}

/// # Safety
///
/// The host supports AVX2, `rows` holds `indices.len()` rows of `stride`
/// words, `suffix = stride - first`, and `tables` holds a `suffix`-word row
/// for every index, as `checked_indexed_suffix` establishes.
#[target_feature(enable = "avx2")]
unsafe fn avx2_xor_table_rows_indexed(
    rows: &mut [u64],
    stride: usize,
    first: usize,
    tables: &[u64],
    suffix: usize,
    indices: &[usize],
) {
    let base = rows.as_mut_ptr().add(first);
    for (row, &key) in indices.iter().enumerate() {
        if key != 0 {
            xor_sources_raw::<1>(
                base.add(row * stride),
                [tables.as_ptr().add(key * suffix)],
                suffix,
            );
        }
    }
}

/// # Safety
///
/// The host supports AVX2 and `src` holds at least 16 words. The references
/// carry pointer validity and exclusive access to `acc`; the four 32-byte
/// loads and stores stay inside those 16 words.
#[target_feature(enable = "avx2")]
unsafe fn avx2_m4rm_gray_xor16(acc: &mut [[u64; 8]; 2], src: &[u64]) {
    debug_assert!(src.len() >= 16);
    let acc_ptr = acc.as_mut_ptr() as *mut u8;
    let src_ptr = src.as_ptr() as *const u8;
    let mut i = 0usize;
    while i < 4 {
        let off = (i * 32) as isize;
        let a = loadu(acc_ptr.offset(off));
        let b = loadu(src_ptr.offset(off));
        storeu(acc_ptr.offset(off), _mm256_xor_si256(a, b));
        i += 1;
    }
}

/// AVX2 full Gray-code table build for stride_words == 4 (256-bit rows).
///
/// One YMM register holds the running accumulator; each Gray step is a single
/// load + XOR + store. The Gray-walk control (curr_gray, flipped bit) is scalar
/// and matrix-data-independent, so it stays out of the SIMD critical path.
///
/// # Safety
///
/// The host supports AVX2. `stride_words` is 4, `table_size` is a power of
/// two, `buffer` holds at least `table_size * stride_words` words and `panel`
/// at least `valid_rows * stride_words`, neither product overflowing. Every
/// store then targets a Gray index below `table_size` and every load a panel
/// row below `valid_rows`. The references carry pointer validity and exclusive
/// access to `buffer`.
#[target_feature(enable = "avx2")]
unsafe fn avx2_m4rm_gray_build4(
    buffer: &mut [u64],
    panel: &[u64],
    stride_words: usize,
    table_size: usize,
    valid_rows: usize,
) {
    debug_assert_eq!(stride_words, 4);
    debug_assert!(buffer.len() >= table_size * stride_words);
    debug_assert!(panel.len() >= valid_rows * stride_words);
    let buf = buffer.as_mut_ptr() as *mut u8;
    let pan = panel.as_ptr() as *const u8;

    // Entry 0 is the zero vector.
    let zero = _mm256_setzero_si256();
    storeu(buf, zero);

    let mut acc = zero;
    let mut prev_gray = 0usize;
    let mut i = 1usize;
    while i < table_size {
        let curr_gray = i ^ (i >> 1);
        let bit_pos = (prev_gray ^ curr_gray).trailing_zeros() as usize;
        if bit_pos < valid_rows {
            let row = loadu(pan.add(bit_pos * 32));
            acc = _mm256_xor_si256(acc, row);
        }
        storeu(buf.add(curr_gray * 32), acc);
        prev_gray = curr_gray;
        i += 1;
    }
}

/// AVX2 full Gray-code table build for stride_words == 8 (512-bit rows).
///
/// Two YMM accumulators cover the 8-word row; identical Gray-walk control flow
/// to the stride-4 builder.
///
/// # Safety
///
/// As [`avx2_m4rm_gray_build4`], with `stride_words` equal to 8.
#[target_feature(enable = "avx2")]
unsafe fn avx2_m4rm_gray_build8(
    buffer: &mut [u64],
    panel: &[u64],
    stride_words: usize,
    table_size: usize,
    valid_rows: usize,
) {
    debug_assert_eq!(stride_words, 8);
    debug_assert!(buffer.len() >= table_size * stride_words);
    debug_assert!(panel.len() >= valid_rows * stride_words);
    let buf = buffer.as_mut_ptr() as *mut u8;
    let pan = panel.as_ptr() as *const u8;

    let zero = _mm256_setzero_si256();
    storeu(buf, zero);
    storeu(buf.add(32), zero);

    let mut acc0 = zero;
    let mut acc1 = zero;
    let mut prev_gray = 0usize;
    let mut i = 1usize;
    while i < table_size {
        let curr_gray = i ^ (i >> 1);
        let bit_pos = (prev_gray ^ curr_gray).trailing_zeros() as usize;
        if bit_pos < valid_rows {
            let base = bit_pos * 64;
            acc0 = _mm256_xor_si256(acc0, loadu(pan.add(base)));
            acc1 = _mm256_xor_si256(acc1, loadu(pan.add(base + 32)));
        }
        let dst = buf.add(curr_gray * 64);
        storeu(dst, acc0);
        storeu(dst.add(32), acc1);
        prev_gray = curr_gray;
        i += 1;
    }
}

/// # Safety
///
/// The host supports AVX2. `c_block` holds at least `8 * stride_words` words,
/// `word_start + 4 <= stride_words`, and `table_buffer` holds the four words
/// from `idx[r] * stride_words + word_start` for every row `r`. The references
/// carry pointer validity and exclusive access to `c_block`.
#[target_feature(enable = "avx2")]
unsafe fn avx2_m4rm_tile8x4(
    c_block: &mut [u64],
    stride_words: usize,
    word_start: usize,
    table_buffer: &[u64],
    idx: &[usize; M4RM_TILE_ROWS],
) {
    debug_assert!(c_block.len() >= 8 * stride_words);
    debug_assert!(word_start + 4 <= stride_words);

    let c = c_block.as_mut_ptr();
    let table = table_buffer.as_ptr();
    let load_c = |row: usize| loadu(c.add(row * stride_words + word_start).cast::<u8>());
    let load_t = |row: usize| loadu(table.add(idx[row] * stride_words + word_start).cast::<u8>());

    let acc0 = _mm256_xor_si256(load_c(0), load_t(0));
    let acc1 = _mm256_xor_si256(load_c(1), load_t(1));
    let acc2 = _mm256_xor_si256(load_c(2), load_t(2));
    let acc3 = _mm256_xor_si256(load_c(3), load_t(3));
    let acc4 = _mm256_xor_si256(load_c(4), load_t(4));
    let acc5 = _mm256_xor_si256(load_c(5), load_t(5));
    let acc6 = _mm256_xor_si256(load_c(6), load_t(6));
    let acc7 = _mm256_xor_si256(load_c(7), load_t(7));

    storeu(c.add(word_start).cast::<u8>(), acc0);
    storeu(c.add(stride_words + word_start).cast::<u8>(), acc1);
    storeu(c.add(2 * stride_words + word_start).cast::<u8>(), acc2);
    storeu(c.add(3 * stride_words + word_start).cast::<u8>(), acc3);
    storeu(c.add(4 * stride_words + word_start).cast::<u8>(), acc4);
    storeu(c.add(5 * stride_words + word_start).cast::<u8>(), acc5);
    storeu(c.add(6 * stride_words + word_start).cast::<u8>(), acc6);
    storeu(c.add(7 * stride_words + word_start).cast::<u8>(), acc7);
}

/// # Safety
///
/// As [`avx2_m4rm_tile8x4`] for every `word_start` that is a multiple of four
/// with `word_start + 4 <= stride_words`.
#[target_feature(enable = "avx2")]
unsafe fn avx2_m4rm_tile8xn(
    c_block: &mut [u64],
    stride_words: usize,
    table_buffer: &[u64],
    idx: &[usize; M4RM_TILE_ROWS],
) {
    let mut word_start = 0usize;
    while word_start + M4RM_TILE_WORDS <= stride_words {
        avx2_m4rm_tile8x4(c_block, stride_words, word_start, table_buffer, idx);
        word_start += M4RM_TILE_WORDS;
    }
}

/// # Safety
///
/// The host supports AVX2. The slice references carry pointer validity and
/// exclusive access to `dst`, and every access lies inside the common prefix.
#[target_feature(enable = "avx2")]
unsafe fn avx2_and_into(dst: &mut [u64], src: &[u64]) {
    let len = dst.len().min(src.len());
    let nvec = len / 4;
    let dst_ptr = dst.as_mut_ptr() as *mut u8;
    let src_ptr = src.as_ptr() as *const u8;
    let mut i = 0usize;
    while i < nvec {
        let off = (i * 32) as isize;
        let a = loadu(dst_ptr.offset(off));
        let b = loadu(src_ptr.offset(off));
        let r = _mm256_and_si256(a, b);
        storeu(dst_ptr.offset(off), r);
        i += 1;
    }
    for j in (nvec * 4)..len {
        *dst.get_unchecked_mut(j) &= *src.get_unchecked(j);
    }
}

/// # Safety
///
/// The host supports AVX2. The slice references carry pointer validity and
/// exclusive access to `dst`, and every access lies inside the common prefix.
#[target_feature(enable = "avx2")]
unsafe fn avx2_or_into(dst: &mut [u64], src: &[u64]) {
    let len = dst.len().min(src.len());
    let nvec = len / 4;
    let dst_ptr = dst.as_mut_ptr() as *mut u8;
    let src_ptr = src.as_ptr() as *const u8;
    let mut i = 0usize;
    while i < nvec {
        let off = (i * 32) as isize;
        let a = loadu(dst_ptr.offset(off));
        let b = loadu(src_ptr.offset(off));
        let r = _mm256_or_si256(a, b);
        storeu(dst_ptr.offset(off), r);
        i += 1;
    }
    for j in (nvec * 4)..len {
        *dst.get_unchecked_mut(j) |= *src.get_unchecked(j);
    }
}

/// # Safety
///
/// The host supports AVX2. The exclusive reference to `buf` carries pointer
/// validity, and every access lies inside it.
#[target_feature(enable = "avx2")]
unsafe fn avx2_not_into(buf: &mut [u64]) {
    let len = buf.len();
    let nvec = len / 4;
    let ptr = buf.as_mut_ptr() as *mut u8;
    let ones = _mm256_set1_epi64x(-1);
    let mut i = 0usize;
    while i < nvec {
        let off = (i * 32) as isize;
        let a = loadu(ptr.offset(off));
        let r = _mm256_xor_si256(a, ones);
        storeu(ptr.offset(off), r);
        i += 1;
    }
    // Tail: avoid aliasing &/&mut; use raw pointer arithmetic
    let p = buf.as_mut_ptr();
    for j in (nvec * 4)..len {
        let v = *p.add(j);
        *p.add(j) = !v;
    }
}

/// # Safety
///
/// The host supports AVX2. `buf` is only read, through a reference that
/// carries pointer validity, and every load lies inside it.
#[target_feature(enable = "avx2")]
unsafe fn avx2_popcnt(buf: &[u64]) -> u64 {
    if buf.is_empty() {
        return 0;
    }
    // Byte-wise popcount via nibble LUT + vpshufb, then widen-sum with vpsadbw.
    let ptr = buf.as_ptr() as *const u8;
    let nbytes = buf.len() * 8;

    let lut = _mm256_setr_epi8(
        0, 1, 1, 2, 1, 2, 2, 3, 1, 2, 2, 3, 2, 3, 3, 4, 0, 1, 1, 2, 1, 2, 2, 3, 1, 2, 2, 3, 2, 3,
        3, 4,
    );
    let mask0f = _mm256_set1_epi8(0x0f);
    let mut acc = _mm256_setzero_si256();

    let nvec = nbytes / 32;
    let mut i = 0usize;
    while i < nvec {
        let off = (i * 32) as isize;
        let v = loadu(ptr.offset(off));
        let lo = _mm256_and_si256(v, mask0f);
        let hi = _mm256_and_si256(_mm256_srli_epi16(v, 4), mask0f);
        let pc_lo = _mm256_shuffle_epi8(lut, lo);
        let pc_hi = _mm256_shuffle_epi8(lut, hi);
        let pc = _mm256_add_epi8(pc_lo, pc_hi);
        acc = _mm256_add_epi64(acc, _mm256_sad_epu8(pc, _mm256_setzero_si256()));
        i += 1;
    }

    let acc_lo = _mm256_castsi256_si128(acc);
    let acc_hi = _mm256_extracti128_si256(acc, 1);
    let acc128 = _mm_add_epi64(acc_lo, acc_hi);
    let mut total = _mm_cvtsi128_si64(acc128) as u64;
    // Avoid _mm_extract_epi64 (SSE4.1); instead shift right by 8 bytes and read low 64
    let acc128_hi = _mm_srli_si128(acc128, 8);
    total += _mm_cvtsi128_si64(acc128_hi) as u64;

    let rem = nbytes & 31;
    if rem != 0 {
        let tail_ptr = ptr.add(nvec * 32);
        for k in 0..rem {
            total += (*tail_ptr.add(k)).count_ones() as u64;
        }
    }

    total
}

/// Counts the set bits of the word-wise AND over the common prefix of two
/// slices.
///
/// # Safety
///
/// The host supports AVX2; `super::detect_x86` establishes that before
/// building the bundle that calls this function, and other hosts keep the
/// scalar route. Both slices are only read, so they may alias. Every
/// unaligned 32-byte load and every tail byte lies inside the common prefix.
#[target_feature(enable = "avx2")]
unsafe fn avx2_and_popcnt(lhs: &[u64], rhs: &[u64]) -> u64 {
    let len = lhs.len().min(rhs.len());
    if len == 0 {
        return 0;
    }

    let lhs_ptr = lhs.as_ptr() as *const u8;
    let rhs_ptr = rhs.as_ptr() as *const u8;
    let nbytes = len * 8;

    let lut = _mm256_setr_epi8(
        0, 1, 1, 2, 1, 2, 2, 3, 1, 2, 2, 3, 2, 3, 3, 4, 0, 1, 1, 2, 1, 2, 2, 3, 1, 2, 2, 3, 2, 3,
        3, 4,
    );
    let mask0f = _mm256_set1_epi8(0x0f);
    let zero = _mm256_setzero_si256();
    let mut acc = zero;

    let nvec = nbytes / 32;
    let mut i = 0usize;
    while i < nvec {
        let off = (i * 32) as isize;
        let lhs_v = loadu(lhs_ptr.offset(off));
        let rhs_v = loadu(rhs_ptr.offset(off));
        let v = _mm256_and_si256(lhs_v, rhs_v);
        let lo = _mm256_and_si256(v, mask0f);
        let hi = _mm256_and_si256(_mm256_srli_epi16(v, 4), mask0f);
        let pc_lo = _mm256_shuffle_epi8(lut, lo);
        let pc_hi = _mm256_shuffle_epi8(lut, hi);
        let pc = _mm256_add_epi8(pc_lo, pc_hi);
        acc = _mm256_add_epi64(acc, _mm256_sad_epu8(pc, zero));
        i += 1;
    }

    let acc_lo = _mm256_castsi256_si128(acc);
    let acc_hi = _mm256_extracti128_si256(acc, 1);
    let acc128 = _mm_add_epi64(acc_lo, acc_hi);
    let mut total = _mm_cvtsi128_si64(acc128) as u64;
    let acc128_hi = _mm_srli_si128(acc128, 8);
    total += _mm_cvtsi128_si64(acc128_hi) as u64;

    for j in (nvec * 4)..len {
        total += (*lhs.get_unchecked(j) & *rhs.get_unchecked(j)).count_ones() as u64;
    }

    total
}

/// Lane masks of a 256-bit masked load that select the first zero to three
/// words.
const TAIL_WORD_MASKS: [[i64; 4]; 4] =
    [[0, 0, 0, 0], [-1, 0, 0, 0], [-1, -1, 0, 0], [-1, -1, -1, 0]];

/// Parity of the set bits of the word-wise AND over the common prefix of two
/// slices. The intersection is XOR-folded into one word, whose count is taken
/// once; the one to three words past the last whole vector enter the fold
/// through one masked load of each operand.
///
/// # Safety
///
/// The host supports AVX2; `super::detect_x86` establishes that before
/// building the bundle that calls this function, and other hosts keep the
/// scalar route. Both slices are only read, so they may alias. Every
/// unaligned 32-byte load lies inside the common prefix, and the masked load
/// starts at its last whole vector's end and reads only the words the mask
/// selects, which are the prefix's remaining words.
#[target_feature(enable = "avx2")]
unsafe fn avx2_and_parity(lhs: &[u64], rhs: &[u64]) -> bool {
    let len = lhs.len().min(rhs.len());
    let lhs_ptr = lhs.as_ptr() as *const u8;
    let rhs_ptr = rhs.as_ptr() as *const u8;
    let nvec = len / 4;
    let paired_bytes = (nvec / 2) * 64;

    let mut acc0 = _mm256_setzero_si256();
    let mut acc1 = _mm256_setzero_si256();
    let mut off = 0usize;
    while off < paired_bytes {
        let v0 = _mm256_and_si256(loadu(lhs_ptr.add(off)), loadu(rhs_ptr.add(off)));
        let v1 = _mm256_and_si256(loadu(lhs_ptr.add(off + 32)), loadu(rhs_ptr.add(off + 32)));
        acc0 = _mm256_xor_si256(acc0, v0);
        acc1 = _mm256_xor_si256(acc1, v1);
        off += 64;
    }
    if nvec % 2 == 1 {
        let v = _mm256_and_si256(loadu(lhs_ptr.add(off)), loadu(rhs_ptr.add(off)));
        acc0 = _mm256_xor_si256(acc0, v);
    }
    let tail_words = len % 4;
    if tail_words != 0 {
        let mask = loadu(TAIL_WORD_MASKS[tail_words].as_ptr() as *const u8);
        let tail = nvec * 32;
        let v = _mm256_and_si256(
            _mm256_maskload_epi64(lhs_ptr.add(tail) as *const i64, mask),
            _mm256_maskload_epi64(rhs_ptr.add(tail) as *const i64, mask),
        );
        acc1 = _mm256_xor_si256(acc1, v);
    }

    let acc = _mm256_xor_si256(acc0, acc1);
    let acc128 = _mm_xor_si128(
        _mm256_castsi256_si128(acc),
        _mm256_extracti128_si256(acc, 1),
    );
    let folded = (_mm_cvtsi128_si64(acc128) ^ _mm_cvtsi128_si64(_mm_srli_si128(acc128, 8))) as u64;

    folded.count_ones() & 1 == 1
}

/// Finds the index of the first set bit using AVX2.
///
/// # Safety
///
/// The host supports AVX2. `buf` is only read, through a reference that
/// carries pointer validity, and every load lies inside it.
#[target_feature(enable = "avx2")]
unsafe fn avx2_find_first_one(buf: &[u64]) -> Option<usize> {
    if buf.is_empty() {
        return None;
    }

    let ptr = buf.as_ptr() as *const u8;
    let nvec = buf.len() / 4; // 4 u64 per 256-bit vector
    let zero = _mm256_setzero_si256();

    for i in 0..nvec {
        let off = (i * 32) as isize;
        let v = loadu(ptr.offset(off));
        let cmp = _mm256_cmpeq_epi64(v, zero);
        let mask = _mm256_movemask_epi8(cmp) as u32;

        if mask != 0xFFFFFFFF {
            let words = &buf[i * 4..(i * 4 + 4)];
            for (j, &word) in words.iter().enumerate() {
                if word != 0 {
                    let bit_in_word = word.trailing_zeros() as usize;
                    return Some((i * 4 + j) * 64 + bit_in_word);
                }
            }
        }
    }

    #[allow(clippy::needless_range_loop)]
    for i in (nvec * 4)..buf.len() {
        if buf[i] != 0 {
            let bit_in_word = buf[i].trailing_zeros() as usize;
            return Some(i * 64 + bit_in_word);
        }
    }

    None
}

/// Finds the index of the first clear bit using AVX2.
///
/// # Safety
///
/// The host supports AVX2. `buf` is only read, through a reference that
/// carries pointer validity, and every load lies inside it.
#[target_feature(enable = "avx2")]
unsafe fn avx2_find_first_zero(buf: &[u64]) -> Option<usize> {
    if buf.is_empty() {
        return None;
    }

    let ptr = buf.as_ptr() as *const u8;
    let nvec = buf.len() / 4;
    let ones = _mm256_set1_epi64x(-1);

    for i in 0..nvec {
        let off = (i * 32) as isize;
        let v = loadu(ptr.offset(off));
        let cmp = _mm256_cmpeq_epi64(v, ones);
        let mask = _mm256_movemask_epi8(cmp) as u32;

        if mask != 0xFFFFFFFF {
            let words = &buf[i * 4..(i * 4 + 4)];
            for (j, &word) in words.iter().enumerate() {
                if word != !0u64 {
                    let bit_in_word = (!word).trailing_zeros() as usize;
                    return Some((i * 4 + j) * 64 + bit_in_word);
                }
            }
        }
    }

    #[allow(clippy::needless_range_loop)]
    for i in (nvec * 4)..buf.len() {
        if buf[i] != !0u64 {
            let bit_in_word = (!buf[i]).trailing_zeros() as usize;
            return Some(i * 64 + bit_in_word);
        }
    }

    None
}

/// Word-aligned left shift: shifts entire u64 words left by `word_shift` positions.
/// Words shifted out on the left are lost; zeros fill from the right.
///
/// # Safety
///
/// The host supports AVX2. The exclusive reference to `buf` carries pointer
/// validity; every load and store lies inside it for any `word_shift`.
#[target_feature(enable = "avx2")]
unsafe fn avx2_shift_left_words(buf: &mut [u64], word_shift: usize) {
    if word_shift == 0 || buf.is_empty() {
        return;
    }

    if word_shift >= buf.len() {
        buf.fill(0);
        return;
    }

    let len = buf.len();
    let ptr = buf.as_mut_ptr() as *mut u8;
    let zero = _mm256_setzero_si256();

    let num_to_move = len - word_shift;
    let nvec = num_to_move / 4;
    let vec_words = nvec * 4;

    // Handle remaining words with scalar FIRST (in reverse to avoid overwrites)
    for i in (vec_words..num_to_move).rev() {
        buf[i + word_shift] = buf[i];
    }

    for i in (0..nvec).rev() {
        let src_idx = i * 4;
        let dst_idx = src_idx + word_shift;
        let src_off = (src_idx * 8) as isize;
        let dst_off = (dst_idx * 8) as isize;
        let v = loadu(ptr.offset(src_off));
        storeu(ptr.offset(dst_off), v);
    }

    let zero_nvec = word_shift / 4;
    for i in 0..zero_nvec {
        storeu(ptr.add(i * 4 * 8), zero);
    }

    let scalar_start = zero_nvec * 4;
    let scalar_count = word_shift.saturating_sub(scalar_start);
    buf.iter_mut()
        .skip(scalar_start)
        .take(scalar_count)
        .for_each(|x| *x = 0);
}

/// Word-aligned right shift: shifts entire u64 words right by `word_shift` positions.
/// Words shifted out on the right are lost; zeros fill from the left.
///
/// # Safety
///
/// The host supports AVX2. The exclusive reference to `buf` carries pointer
/// validity; every load and store lies inside it for any `word_shift`.
#[target_feature(enable = "avx2")]
unsafe fn avx2_shift_right_words(buf: &mut [u64], word_shift: usize) {
    if word_shift == 0 || buf.is_empty() {
        return;
    }

    if word_shift >= buf.len() {
        buf.fill(0);
        return;
    }

    let len = buf.len();
    let ptr = buf.as_mut_ptr() as *mut u8;
    let zero = _mm256_setzero_si256();

    // Process forward with vectors (no overwrite concern)
    let num_to_move = len - word_shift;
    let nvec = num_to_move / 4;

    for i in 0..nvec {
        let src_idx = i * 4 + word_shift;
        let dst_idx = i * 4;
        let src_off = (src_idx * 8) as isize;
        let dst_off = (dst_idx * 8) as isize;
        let v = loadu(ptr.offset(src_off));
        storeu(ptr.offset(dst_off), v);
    }

    let vec_words = nvec * 4;
    for i in vec_words..num_to_move {
        buf[i] = buf[i + word_shift];
    }

    let zero_start = len - word_shift;
    let zero_nvec = word_shift / 4;
    for i in 0..zero_nvec {
        let idx = zero_start + i * 4;
        if idx + 4 <= len {
            storeu(ptr.add(idx * 8), zero);
        }
    }

    let vec_zero_end = zero_start + zero_nvec * 4;
    buf.iter_mut()
        .take(len)
        .skip(vec_zero_end)
        .for_each(|x| *x = 0);
}

/// Folds `x` into the low and `y` into the high 32 bits of each lane,
/// preserving the parity of every 64-bit lane.
///
/// # Safety
///
/// The host must support AVX2.
#[target_feature(enable = "avx2")]
#[inline]
unsafe fn parity_merge32(x: __m256i, y: __m256i) -> __m256i {
    _mm256_blend_epi32::<0b1010_1010>(
        _mm256_xor_si256(x, _mm256_srli_epi64::<32>(x)),
        _mm256_xor_si256(y, _mm256_slli_epi64::<32>(y)),
    )
}

/// As [`parity_merge32`] for 32-bit fields into 16-bit halves.
///
/// # Safety
///
/// The host must support AVX2.
#[target_feature(enable = "avx2")]
#[inline]
unsafe fn parity_merge16(x: __m256i, y: __m256i) -> __m256i {
    _mm256_blend_epi16::<0b1010_1010>(
        _mm256_xor_si256(x, _mm256_srli_epi32::<16>(x)),
        _mm256_xor_si256(y, _mm256_slli_epi32::<16>(y)),
    )
}

/// As [`parity_merge32`] for 16-bit fields into bytes.
///
/// # Safety
///
/// The host must support AVX2.
#[target_feature(enable = "avx2")]
#[inline]
unsafe fn parity_merge8(x: __m256i, y: __m256i) -> __m256i {
    _mm256_blendv_epi8(
        _mm256_xor_si256(x, _mm256_srli_epi16::<8>(x)),
        _mm256_xor_si256(y, _mm256_slli_epi16::<8>(y)),
        _mm256_set1_epi16(0xff00_u16 as i16),
    )
}

/// Parities of `row` against one block of `G` four-column groups, bit
/// `G * l + g` for lane `l` of group `g`. The left word is broadcast once
/// for all groups, and one reduction tree folds the group sums.
///
/// # Safety
///
/// The host must support AVX2. `G` is 1, 2, 4 or 8.
#[target_feature(enable = "avx2")]
#[inline]
unsafe fn avx2_parity_block<const G: usize>(row: &[u64], block: &[[u64; 4]]) -> u64 {
    let mut acc = [_mm256_setzero_si256(); G];
    for (&word, run) in row.iter().zip(block.as_chunks::<G>().0) {
        let lhs = _mm256_set1_epi64x(word as i64);
        for (sum, columns) in acc.iter_mut().zip(run) {
            // Each array is exactly one unaligned YMM load.
            let columns = loadu(columns.as_ptr().cast());
            *sum = _mm256_xor_si256(*sum, _mm256_and_si256(lhs, columns));
        }
    }
    let acc = &acc[..];
    // Each step folds every field into its top bit, and one move-mask
    // collects the fields in column order.
    match G {
        8 => {
            let words = [
                parity_merge16(
                    parity_merge32(acc[0], acc[4]),
                    parity_merge32(acc[2], acc[6]),
                ),
                parity_merge16(
                    parity_merge32(acc[1], acc[5]),
                    parity_merge32(acc[3], acc[7]),
                ),
            ];
            let mut v = parity_merge8(words[0], words[1]);
            v = _mm256_xor_si256(v, _mm256_slli_epi16::<4>(v));
            v = _mm256_xor_si256(v, _mm256_slli_epi16::<2>(v));
            v = _mm256_xor_si256(v, _mm256_slli_epi16::<1>(v));
            u64::from(_mm256_movemask_epi8(v) as u32)
        }
        4 => {
            let mut v = parity_merge16(
                parity_merge32(acc[0], acc[2]),
                parity_merge32(acc[1], acc[3]),
            );
            v = _mm256_xor_si256(v, _mm256_slli_epi16::<8>(v));
            v = _mm256_xor_si256(v, _mm256_slli_epi16::<4>(v));
            v = _mm256_xor_si256(v, _mm256_slli_epi16::<2>(v));
            v = _mm256_xor_si256(v, _mm256_slli_epi16::<1>(v));
            // Signed saturation keeps each word's sign in its byte.
            let mask = _mm256_movemask_epi8(_mm256_packs_epi16(v, v)) as u32;
            u64::from((mask & 0xff) | ((mask >> 8) & 0xff00))
        }
        2 => {
            let mut v = parity_merge32(acc[0], acc[1]);
            v = _mm256_xor_si256(v, _mm256_slli_epi32::<16>(v));
            v = _mm256_xor_si256(v, _mm256_slli_epi32::<8>(v));
            v = _mm256_xor_si256(v, _mm256_slli_epi32::<4>(v));
            v = _mm256_xor_si256(v, _mm256_slli_epi32::<2>(v));
            v = _mm256_xor_si256(v, _mm256_slli_epi32::<1>(v));
            u64::from(_mm256_movemask_ps(_mm256_castsi256_ps(v)) as u32)
        }
        _ => {
            let mut v = acc[0];
            v = _mm256_xor_si256(v, _mm256_slli_epi64::<32>(v));
            v = _mm256_xor_si256(v, _mm256_slli_epi64::<16>(v));
            v = _mm256_xor_si256(v, _mm256_slli_epi64::<8>(v));
            v = _mm256_xor_si256(v, _mm256_slli_epi64::<4>(v));
            v = _mm256_xor_si256(v, _mm256_slli_epi64::<2>(v));
            v = _mm256_xor_si256(v, _mm256_slli_epi64::<1>(v));
            u64::from(_mm256_movemask_pd(_mm256_castsi256_pd(v)) as u32)
        }
    }
}

/// ORs each row's block parities, shifted to the block's first column, into
/// its output word.
///
/// # Safety
///
/// The host must support AVX2. `G` is 1, 2, 4 or 8, and `block` holds
/// `depth` runs of `G` groups.
#[target_feature(enable = "avx2")]
#[inline]
unsafe fn avx2_parity_rows<const G: usize>(
    left: &[u64],
    depth: usize,
    block: &[[u64; 4]],
    shift: usize,
    out: &mut [u64],
) {
    for (row, word) in left.chunks_exact(depth).zip(out) {
        *word |= avx2_parity_block::<G>(row, block) << shift;
    }
}

/// # Safety
///
/// The host must support AVX2. Every vector load spans one four-word array
/// supplied by `groups`.
#[target_feature(enable = "avx2")]
unsafe fn avx2_batched_parity(left: &[u64], depth: usize, groups: &[[u64; 4]], out: &mut [u64]) {
    assert!(
        depth > 0 && left.len().is_multiple_of(depth) && groups.len().is_multiple_of(depth),
        "batched_parity: invalid group depth"
    );
    let mut remaining = groups.len() / depth;
    assert!(remaining <= 16, "batched_parity: more than 64 columns");
    let rows = left.len() / depth;
    assert!(out.len() >= rows, "batched_parity: short output");
    let out = &mut out[..rows];
    out.fill(0);
    let mut rest = groups;
    let mut shift = 0;
    while remaining > 0 {
        let block = crate::batched_parity_block(remaining);
        let (head, tail) = rest.split_at(block * depth);
        match block {
            8 => avx2_parity_rows::<8>(left, depth, head, shift, out),
            4 => avx2_parity_rows::<4>(left, depth, head, shift, out),
            2 => avx2_parity_rows::<2>(left, depth, head, shift, out),
            _ => avx2_parity_rows::<1>(left, depth, head, shift, out),
        }
        remaining -= block;
        shift += 4 * block;
        rest = tail;
    }
}

/// Words per `__m256i` register.
pub(crate) const VECTOR_WORDS: usize = size_of::<__m256i>() / size_of::<u64>();

pub(crate) fn fns() -> LogicalFns {
    fn and_fn(dst: &mut [u64], src: &[u64]) {
        if dst.is_empty() {
            return;
        }
        // SAFETY: `detect_x86` returns this bundle only after detecting AVX2.
        unsafe { avx2_and_into(dst, src) }
    }
    fn or_fn(dst: &mut [u64], src: &[u64]) {
        if dst.is_empty() {
            return;
        }
        // SAFETY: `detect_x86` returns this bundle only after detecting AVX2.
        unsafe { avx2_or_into(dst, src) }
    }
    fn xor_fn(dst: &mut [u64], src: &[u64]) {
        if dst.is_empty() {
            return;
        }
        // SAFETY: `detect_x86` returns this bundle only after detecting AVX2.
        unsafe { avx2_xor_into(dst, src) }
    }
    fn xor_sources_fn(dst: &mut [u64], sources: &[&[u64]]) {
        // SAFETY: the bundle requires AVX2 and each fixed-count arm has N slices.
        unsafe {
            match sources.len() {
                0 => {}
                1 => avx2_xor_sources_into::<1>(dst, sources),
                2 => avx2_xor_sources_into::<2>(dst, sources),
                3 => avx2_xor_sources_into::<3>(dst, sources),
                4 => avx2_xor_sources_into::<4>(dst, sources),
                5 => avx2_xor_sources_into::<5>(dst, sources),
                6 => avx2_xor_sources_into::<6>(dst, sources),
                7 => avx2_xor_sources_into::<7>(dst, sources),
                8 => avx2_xor_sources_into::<8>(dst, sources),
                _ => {
                    let len = sources.iter().fold(dst.len(), |len, s| len.min(s.len()));
                    for chunk in sources.chunks(8) {
                        xor_sources_fn(&mut dst[..len], chunk);
                    }
                }
            }
        }
    }
    fn extend_table_rows_fn(table: &mut [u64], table_stride: usize, bit: usize, pivot: &[u64]) {
        let rows = crate::table_rows::checked_extend(table.len(), table_stride, bit, pivot.len());
        // SAFETY: the bundle requires AVX2, and `checked_extend` established
        // `pivot.len() <= table_stride` and `2 * rows` complete rows.
        unsafe { avx2_extend_table_rows(table, table_stride, rows, pivot) }
    }
    #[allow(clippy::too_many_arguments)]
    fn xor_table_rows_fn(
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
        let Some(suffix) = crate::table_rows::checked_suffix(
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
        macro_rules! with_tables {
            ($n:literal) => {
                avx2_xor_table_rows::<$n>(
                    rows,
                    stride,
                    lo,
                    first_word,
                    pivot_mask,
                    tables,
                    table_stride,
                    bits,
                    suffix,
                )
            };
        }
        // SAFETY: the bundle requires AVX2, and `checked_suffix` validated the
        // arguments and bounded `groups` to the arms below.
        unsafe {
            match groups {
                1 => with_tables!(1),
                2 => with_tables!(2),
                3 => with_tables!(3),
                4 => with_tables!(4),
                5 => with_tables!(5),
                6 => with_tables!(6),
                7 => with_tables!(7),
                _ => with_tables!(8),
            }
        }
    }
    fn m4rm_gray_xor16_fn(acc: &mut [[u64; 8]; 2], src: &[u64]) {
        assert!(
            src.len() >= 16,
            "m4rm_gray_xor16: src must contain at least 16 words"
        );
        // SAFETY: `detect_x86` returns this bundle only after detecting AVX2.
        // The assertion above gives the 16 source words.
        unsafe { avx2_m4rm_gray_xor16(acc, src) }
    }
    fn m4rm_gray_build4_fn(
        buffer: &mut [u64],
        panel: &[u64],
        stride_words: usize,
        table_size: usize,
        valid_rows: usize,
    ) {
        assert_eq!(stride_words, 4, "m4rm_gray_build4: stride_words must be 4");
        crate::m4rm::assert_gray_build_lengths(
            "m4rm_gray_build4",
            buffer.len(),
            panel.len(),
            stride_words,
            table_size,
            valid_rows,
        );
        // SAFETY: `detect_x86` returns this bundle only after detecting AVX2.
        // The assertions above fix the stride, require a power-of-two
        // `table_size` and bound both buffers with checked products.
        unsafe { avx2_m4rm_gray_build4(buffer, panel, stride_words, table_size, valid_rows) }
    }
    fn m4rm_gray_build8_fn(
        buffer: &mut [u64],
        panel: &[u64],
        stride_words: usize,
        table_size: usize,
        valid_rows: usize,
    ) {
        assert_eq!(stride_words, 8, "m4rm_gray_build8: stride_words must be 8");
        crate::m4rm::assert_gray_build_lengths(
            "m4rm_gray_build8",
            buffer.len(),
            panel.len(),
            stride_words,
            table_size,
            valid_rows,
        );
        // SAFETY: `detect_x86` returns this bundle only after detecting AVX2.
        // The assertions above fix the stride, require a power-of-two
        // `table_size` and bound both buffers with checked products.
        unsafe { avx2_m4rm_gray_build8(buffer, panel, stride_words, table_size, valid_rows) }
    }
    fn m4rm_tile8x4_fn(
        c_block: &mut [u64],
        stride_words: usize,
        word_start: usize,
        table_buffer: &[u64],
        idx: &[usize; M4RM_TILE_ROWS],
    ) {
        assert!(
            m4rm_c_block_covers_rows(c_block.len(), stride_words),
            "m4rm_tile8x4: c_block must contain 8 rows of stride_words words"
        );
        assert!(
            word_start
                .checked_add(M4RM_TILE_WORDS)
                .is_some_and(|end| end <= stride_words),
            "m4rm_tile8x4: word_start + 4 must be within stride_words"
        );
        assert!(
            m4rm_table_rows_cover(
                table_buffer.len(),
                stride_words,
                word_start,
                M4RM_TILE_WORDS,
                idx,
            ),
            "m4rm_tile8x4: table_buffer must cover all indexed 8x4 table rows"
        );
        // SAFETY: `detect_x86` returns this bundle only after detecting AVX2.
        // The three assertions above are the kernel's length conditions.
        unsafe { avx2_m4rm_tile8x4(c_block, stride_words, word_start, table_buffer, idx) }
    }
    fn m4rm_tile8xn_fn(
        c_block: &mut [u64],
        stride_words: usize,
        table_buffer: &[u64],
        idx: &[usize; M4RM_TILE_ROWS],
    ) {
        assert!(
            m4rm_c_block_covers_rows(c_block.len(), stride_words),
            "m4rm_tile8xn: c_block must contain 8 rows of stride_words words"
        );

        let full_words = stride_words / M4RM_TILE_WORDS * M4RM_TILE_WORDS;
        if full_words == 0 {
            return;
        }
        assert!(
            m4rm_table_rows_cover(table_buffer.len(), stride_words, 0, full_words, idx),
            "m4rm_tile8xn: table_buffer must cover all indexed 8xN table rows"
        );
        // SAFETY: `detect_x86` returns this bundle only after detecting AVX2.
        // The assertions above cover `c_block` and every table row up to
        // `full_words`, which bounds each tile the kernel visits.
        unsafe { avx2_m4rm_tile8xn(c_block, stride_words, table_buffer, idx) }
    }
    fn not_fn(dst: &mut [u64]) {
        if dst.is_empty() {
            return;
        }
        // SAFETY: `detect_x86` returns this bundle only after detecting AVX2.
        unsafe { avx2_not_into(dst) }
    }
    fn popcnt_fn(src: &[u64]) -> u64 {
        // SAFETY: `detect_x86` returns this bundle only after detecting AVX2.
        unsafe { avx2_popcnt(src) }
    }
    fn and_popcnt_fn(lhs: &[u64], rhs: &[u64]) -> u64 {
        // SAFETY: `detect_x86` returns this bundle only after detecting AVX2.
        unsafe { avx2_and_popcnt(lhs, rhs) }
    }
    fn batched_parity_fn(left: &[u64], depth: usize, groups: &[[u64; 4]], out: &mut [u64]) {
        // SAFETY: detection gates this bundle on AVX2.
        unsafe { avx2_batched_parity(left, depth, groups, out) }
    }

    fn and_parity_fn(lhs: &[u64], rhs: &[u64]) -> bool {
        // SAFETY: `detect_x86` returns this bundle only after detecting AVX2.
        unsafe { avx2_and_parity(lhs, rhs) }
    }
    fn popcnt_csa_fn(src: &[u64]) -> u64 {
        // SAFETY: `detect_x86` returns this bundle only after detecting AVX2.
        unsafe { super::popcount::avx2_popcnt_csa(src) }
    }
    fn and_popcnt_csa_fn(lhs: &[u64], rhs: &[u64]) -> u64 {
        // SAFETY: `detect_x86` returns this bundle only after detecting AVX2.
        unsafe { super::popcount::avx2_and_popcnt_csa(lhs, rhs) }
    }
    fn popcnt_instruction_fn(src: &[u64]) -> u64 {
        // SAFETY: taken only on the branch below that detected POPCNT.
        unsafe { super::popcount::popcnt_words(src) }
    }
    fn find_first_one_fn(src: &[u64]) -> Option<usize> {
        // SAFETY: `detect_x86` returns this bundle only after detecting AVX2.
        unsafe { avx2_find_first_one(src) }
    }
    fn find_first_zero_fn(src: &[u64]) -> Option<usize> {
        // SAFETY: `detect_x86` returns this bundle only after detecting AVX2.
        unsafe { avx2_find_first_zero(src) }
    }
    fn shift_left_words_fn(buf: &mut [u64], word_shift: usize) {
        if buf.is_empty() {
            return;
        }
        // SAFETY: `detect_x86` returns this bundle only after detecting AVX2.
        unsafe { avx2_shift_left_words(buf, word_shift) }
    }
    fn shift_right_words_fn(buf: &mut [u64], word_shift: usize) {
        if buf.is_empty() {
            return;
        }
        // SAFETY: `detect_x86` returns this bundle only after detecting AVX2.
        unsafe { avx2_shift_right_words(buf, word_shift) }
    }
    fn xor_table_rows_indexed_fn(
        rows: &mut [u64],
        stride: usize,
        first_word: usize,
        indices: &[usize],
        table: &[u64],
    ) {
        let Some(suffix) = crate::table_rows::checked_indexed_suffix(
            rows.len(),
            stride,
            first_word,
            indices,
            table.len(),
        ) else {
            return;
        };
        // SAFETY: the bundle requires AVX2, and the checks above establish a
        // complete destination and table suffix for each index.
        unsafe {
            avx2_xor_table_rows_indexed(rows, stride, first_word, table, suffix, indices);
        }
    }

    /// # Safety
    ///
    /// The host must support AVX2.
    #[target_feature(enable = "avx2")]
    fn avx2_xor_table_rows_accumulate(
        rows: &mut [u64],
        words: usize,
        indices: &[u8],
        depth: usize,
        tables: &[u64],
        order: usize,
    ) {
        crate::table_rows::accumulate(rows, words, indices, depth, tables, order);
    }

    fn xor_table_rows_accumulate_fn(
        rows: &mut [u64],
        words: usize,
        indices: &[u8],
        depth: usize,
        tables: &[u64],
        order: usize,
    ) {
        crate::table_rows::check_accumulate_shape(
            rows.len(),
            words,
            indices.len(),
            depth,
            tables.len(),
            order,
        );
        // SAFETY: `detect_x86` returns this bundle only after detecting AVX2.
        unsafe { avx2_xor_table_rows_accumulate(rows, words, indices, depth, tables, order) }
    }

    LogicalFns {
        vector_words: VECTOR_WORDS,
        and_fn,
        or_fn,
        xor_fn,
        xor_sources_fn,
        extend_table_rows_fn,
        xor_table_rows_fn,
        xor_table_rows_indexed_fn,
        xor_table_rows_accumulate_fn,
        m4rm_gray_xor16_fn,
        m4rm_gray_build4_fn,
        m4rm_gray_build8_fn,
        m4rm_tile8x4_fn,
        m4rm_tile8xn_fn,
        not_fn,
        popcnt_fn,
        and_popcnt_fn,
        and_parity_fn,
        batched_parity_fn,
        // POPCNT is a capability of its own: AVX2 hosts carry it in practice,
        // but the bundle is built from what this host reports, not from what
        // AVX2 implies.
        popcnt_scalar_fn: if std::arch::is_x86_feature_detected!("popcnt") {
            popcnt_instruction_fn
        } else {
            super::popcount::count_ones_words
        },
        popcnt_csa_fn,
        and_popcnt_csa_fn,
        find_first_one_fn,
        find_first_zero_fn,
        shift_left_words_fn,
        shift_right_words_fn,
    }
}

#[inline]
fn m4rm_c_block_covers_rows(c_block_len: usize, stride_words: usize) -> bool {
    stride_words
        .checked_mul(M4RM_TILE_ROWS)
        .is_some_and(|required| c_block_len >= required)
}

#[inline]
fn m4rm_table_rows_cover(
    table_len: usize,
    stride_words: usize,
    word_start: usize,
    word_count: usize,
    idx: &[usize; M4RM_TILE_ROWS],
) -> bool {
    if word_count == 0 {
        return true;
    }
    match word_start.checked_add(word_count) {
        Some(end) if end <= stride_words => {}
        _ => return false,
    }

    idx.iter().all(|&entry| {
        entry
            .checked_mul(stride_words)
            .and_then(|base| base.checked_add(word_start))
            .and_then(|start| start.checked_add(word_count))
            .is_some_and(|end| end <= table_len)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every vector body and tail width, against a word loop, for one and two
    /// passes of sources.
    #[test]
    fn xor_sources_matches_the_word_loop() {
        let fns = crate::contract::require_detected("detect()", crate::detect());
        for words in 0..=20 {
            for count in 0..=17u64 {
                let sources: Vec<Vec<u64>> = (0..count)
                    .map(|k| {
                        (0..words as u64)
                            .map(|i| (k + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ i)
                            .collect()
                    })
                    .collect();
                let views: Vec<&[u64]> = sources.iter().map(Vec::as_slice).collect();
                let mut expected: Vec<u64> = (0..words as u64).map(|i| i.rotate_left(17)).collect();
                let mut fused = expected.clone();
                for source in &views {
                    for (word, s) in expected.iter_mut().zip(*source) {
                        *word ^= s;
                    }
                }
                (fns.xor_sources_fn)(&mut fused, &views);
                assert_eq!(expected, fused, "{words} words, {count} sources");
            }
        }
    }
    /// Windows inside one word and across two, at the last word, with
    /// masked dependent columns, every table count and vector tail.
    #[test]
    fn xor_table_rows_matches_the_scalar_update() {
        let fns = crate::contract::require_detected("detect()", crate::detect());
        let mut state = 0x79e5_4637_u64;
        let mut next = || {
            state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let z = (state ^ state >> 30).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z ^ z >> 27
        };
        for stride in [1usize, 2, 3, 7, 8, 9, 12, 17] {
            for lo in [0, 1, 32, 63, 64, 65, 120, 64 * stride - 1] {
                if lo >= 64 * stride {
                    continue;
                }
                // The key word itself, or an earlier start as an aligned layout uses.
                let first_word = if lo % 2 == 0 { lo / 64 } else { lo / 128 };
                let suffix = stride - first_word;
                let table_stride = suffix.next_multiple_of(VECTOR_WORDS);
                let counts = (1..=8).map(|groups| (8.min(64 / groups), groups));
                for (bits, groups) in counts.chain([(1, 2), (10, 6), (64, 0)]) {
                    let tables: Vec<u64> = (0..(groups << bits.min(10)) * table_stride)
                        .map(|_| next())
                        .collect();
                    for mask in [u64::MAX, next(), 0b1011 << 2, 0] {
                        for count in [0, 1, 5, 6] {
                            let mut expected: Vec<u64> =
                                (0..count * stride).map(|_| next()).collect();
                            let mut simd = expected.clone();
                            crate::xor_table_rows_scalar(
                                &mut expected,
                                stride,
                                lo,
                                first_word,
                                mask,
                                &tables,
                                table_stride,
                                bits,
                                groups,
                            );
                            (fns.xor_table_rows_fn)(
                                &mut simd,
                                stride,
                                lo,
                                first_word,
                                mask,
                                &tables,
                                table_stride,
                                bits,
                                groups,
                            );
                            assert_eq!(expected, simd, "{stride} {lo} {bits} {groups} {mask:x}");
                        }
                    }
                }
            }
        }
    }

    /// Two one-bit tables on a one-word row select table rows 1 and 3.
    #[test]
    fn xor_table_rows_combines_one_bit_tables() {
        let fns = crate::contract::require_detected("detect()", crate::detect());
        for update in [crate::xor_table_rows_scalar, fns.xor_table_rows_fn] {
            let mut rows = [3];
            update(&mut rows, 1, 0, 0, u64::MAX, &[0, 4, 0, 8], 1, 1, 2);
            assert_eq!(rows, [15]);
        }
    }

    #[test]
    fn xor_table_rows_separates_key_and_padded_suffix() {
        let fns = crate::contract::require_detected("detect()", crate::detect());
        // The key straddles words 2 and 3. Each four-word entry ends in a
        // three-word suffix, and its leading padding must never reach the row.
        let tables = [91, 0, 0, 0, 92, 1, 2, 3, 93, 4, 5, 6, 94, 7, 8, 9];
        for update in [crate::xor_table_rows_scalar, fns.xor_table_rows_fn] {
            let mut rows = [10, 20, 1 << 63, 1];
            update(&mut rows, 4, 191, 1, 3, &tables, 4, 2, 1);
            assert_eq!(rows, [10, 20 ^ 7, (1 << 63) ^ 8, 1 ^ 9]);
        }
    }

    /// Table sizes whose products wrap, a table one row short, an incomplete
    /// destination row and out-of-range positions panic in both entry points.
    #[test]
    fn xor_table_rows_rejects_unrepresentable_and_short_tables() {
        let fns = crate::contract::require_detected("detect()", crate::detect());
        // (rows, stride, pivot_mask, bits, groups, table words)
        let cases = [
            (&[2][..], 1, 2, 1usize << 63, 2, 2),
            (&[2], 1, 2, 64, 1, 2),
            (&[1, 0], 2, 2, 1, 1, 3),
            (&[1], 2, 1, 1, 1, 4),
        ];
        for update in [crate::xor_table_rows_scalar, fns.xor_table_rows_fn] {
            for &(rows, stride, mask, bits, groups, table_words) in &cases {
                let tables = vec![0; table_words];
                let result = std::panic::catch_unwind(|| {
                    let mut rows = rows.to_vec();
                    update(&mut rows, stride, 0, 0, mask, &tables, stride, bits, groups);
                });
                assert!(result.is_err(), "{stride} {bits} {groups} {table_words}");
            }
            // A key past the rows, an XOR start past the key word, an entry
            // shorter than the suffix.
            for (lo, first, entry_words) in [(128, 0, 2), (0, 2, 1), (0, 1, 1), (64, 0, 1)] {
                let result = std::panic::catch_unwind(|| {
                    update(&mut [0; 2], 2, lo, first, 1, &[0; 4], entry_words, 1, 1);
                });
                assert!(result.is_err(), "{lo} {first} {entry_words}");
            }
        }
    }

    /// The portable update against a word loop that reads each bit alone.
    #[test]
    fn xor_table_rows_scalar_matches_the_bit_definition() {
        let (stride, bits, groups): (usize, usize, usize) = (3, 4, 5);
        for lo in [0, 5, 44, 63, 64, 100, 191] {
            let suffix = stride - lo / 64;
            let tables: Vec<u64> = (0..((groups << bits) * suffix) as u64)
                .map(|i| i.wrapping_mul(0x9e37_79b9_7f4a_7c15))
                .collect();
            let rows: Vec<u64> = (0..4 * stride as u64)
                .map(|i| (i + 1).wrapping_mul(0xbf58_476d_1ce4_e5b9))
                .collect();
            let mask = 0xffff_0fff_u64 ^ 1 << 9;
            let mut expected = rows.clone();
            for row in expected.chunks_exact_mut(stride) {
                let bit = |c: usize| c < 64 * stride && row[c / 64] >> (c % 64) & 1 == 1;
                let pattern = (0..64).fold(0u64, |p, k| p | u64::from(bit(lo + k)) << k) & mask;
                if pattern == 0 {
                    continue;
                }
                for g in 0..groups {
                    let idx = (pattern >> (g * bits)) as usize & ((1 << bits) - 1);
                    let entry = &tables[((g << bits) | idx) * suffix..][..suffix];
                    for (word, t) in row[lo / 64..].iter_mut().zip(entry) {
                        *word ^= t;
                    }
                }
            }
            let mut actual = rows.clone();
            crate::xor_table_rows_scalar(
                &mut actual,
                stride,
                lo,
                lo / 64,
                mask,
                &tables,
                suffix,
                bits,
                groups,
            );
            assert_eq!(expected, actual, "lo {lo}");
        }
    }

    #[test]
    fn test_m4rm_table_rows_cover_accepts_valid_tile() {
        let idx = [0, 1, 2, 3, 4, 5, 6, 7];
        assert!(m4rm_table_rows_cover(8 * 16, 16, 12, 4, &idx));
        assert!(m4rm_table_rows_cover(8 * 16, 16, 0, 16, &idx));
    }

    #[test]
    fn test_m4rm_table_rows_cover_rejects_short_buffer() {
        let idx = [0, 1, 2, 3, 4, 5, 6, 7];
        assert!(!m4rm_table_rows_cover(8 * 16 - 1, 16, 12, 4, &idx));
    }

    #[test]
    fn test_m4rm_table_rows_cover_rejects_overflowing_index() {
        let idx = [usize::MAX, 1, 2, 3, 4, 5, 6, 7];
        assert!(!m4rm_table_rows_cover(8 * 16, 16, 0, 4, &idx));
    }
}

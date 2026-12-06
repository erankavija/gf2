//! AVX2 batch multiply-reduce kernels for the Mersenne prime `M31 = 2^31 - 1`,
//! on packed `u32` lanes (8 per 256-bit vector). The reduction uses
//! `2^31 ≡ 1 (mod M31)`: `a·b = hi · 2^31 + lo ≡ lo + hi`.
//!
//! # Safety
//!
//! All public functions are `unsafe`: callers must ensure AVX2 is available at
//! runtime; `crate::mersenne::detect` returns the safe dispatched table.

use crate::mersenne::{M31_GEMM_FOLD_GROUP, M31_GEMM_MAX_DEPTH, M31_GEMM_ROWS, M31_GEMM_STRIP};
#[cfg(target_arch = "x86")]
use core::arch::x86::*;
#[cfg(target_arch = "x86_64")]
use core::arch::x86_64::*;

const M31: u64 = (1 << 31) - 1;

/// Reduces four packed 64-bit products modulo `M31 = 2^31 - 1`, returning
/// four canonical `u32` values in the low 32 bits of each 64-bit lane.
///
/// Each input lane `p` must satisfy `p < 2^62` (which holds for any product
/// of two canonical M31 values).
///
/// # Safety
///
/// The host supports AVX2. Every argument is a value, so no pointer, length or
/// aliasing condition applies.
#[inline]
#[target_feature(enable = "avx2")]
unsafe fn reduce_m31_64(p: __m256i) -> __m256i {
    let p31 = _mm256_set1_epi64x((1i64 << 31) - 1);
    // First fold: p = hi·2^31 + lo ⇒ r = lo + hi (mod M31), r < 2^32.
    let lo = _mm256_and_si256(p, p31);
    let hi = _mm256_srli_epi64(p, 31);
    let sum = _mm256_add_epi64(lo, hi);

    // sum may be up to (2^31 - 1) + (2^31 - 1) = 2^32 - 2 — still a single
    // u32's worth. One more fold handles the overflow bit.
    let lo2 = _mm256_and_si256(sum, p31);
    let hi2 = _mm256_srli_epi64(sum, 31);
    let r = _mm256_add_epi64(lo2, hi2);

    // r ∈ [0, 2·(2^31 - 1)). Conditional subtract to canonicalise.
    // Use branchless masked subtract: if r >= M31, subtract M31.
    let p31_vec = _mm256_set1_epi64x((1i64 << 31) - 1);
    // ge = (r >= M31); we compute this as !(r < M31). AVX2 lacks unsigned
    // compare, but all values fit in 33 bits ≪ 2^63 so signed 64-bit cmp
    // is correct.
    let lt = _mm256_cmpgt_epi64(p31_vec, r);
    let ones = _mm256_set1_epi64x(-1);
    let ge_mask = _mm256_xor_si256(lt, ones);
    let to_sub = _mm256_and_si256(ge_mask, p31_vec);
    _mm256_sub_epi64(r, to_sub)
}

/// Adds a slab of one packed right strip to the matching output strip.
///
/// # Safety
///
/// The host supports AVX2. Shape checks bound every slice used below.
#[target_feature(enable = "avx2")]
pub(crate) unsafe fn m31_gemm_slab(a: &[u32], stride: usize, b: &[u32], acc: &mut [u32]) {
    let (b, b_tail) = b.as_chunks::<M31_GEMM_STRIP>();
    assert!(b_tail.is_empty(), "m31_gemm_slab: incomplete right strip");
    let (acc, acc_tail) = acc.as_chunks_mut::<M31_GEMM_STRIP>();
    assert!(
        acc_tail.is_empty(),
        "m31_gemm_slab: incomplete output strip"
    );
    let rows = acc.len();
    let depth = b.len();
    assert!(
        depth <= M31_GEMM_MAX_DEPTH,
        "m31_gemm_slab: excessive depth"
    );
    if rows == 0 || depth == 0 {
        return;
    }
    assert!(stride >= depth, "m31_gemm_slab: left stride is too small");
    let extent = (rows - 1)
        .checked_mul(stride)
        .and_then(|last_row| last_row.checked_add(depth))
        .expect("m31_gemm_slab: left extent overflows");
    assert!(a.len() >= extent, "m31_gemm_slab: left extent is too small");

    // Two u64 vectors per output row. Reserve half the registers for inputs,
    // products and folding (16 YMM registers in 64-bit mode, eight in 32-bit).
    const REGISTERS: usize = if cfg!(target_arch = "x86_64") { 16 } else { 8 };
    const ROWS: usize = REGISTERS / 2 / 2;
    let (blocks, tail) = acc.as_chunks_mut::<ROWS>();
    for (i, output) in blocks.iter_mut().enumerate() {
        // SAFETY: the checked extent covers all ROWS rows at this offset.
        unsafe { m31_gemm_block(a.as_ptr().add(i * ROWS * stride), stride, b, output) };
    }
    let mut row = blocks.len() * ROWS;
    let (pairs, last) = tail.as_chunks_mut::<M31_GEMM_ROWS>();
    for output in pairs {
        // SAFETY: both rows belong to the checked remainder.
        unsafe { m31_gemm_block(a.as_ptr().add(row * stride), stride, b, output) };
        row += M31_GEMM_ROWS;
    }
    if let Some(output) = last.first_chunk_mut::<1>() {
        // SAFETY: one complete output strip remains, with one matching left row.
        unsafe { m31_gemm_block(a.as_ptr().add(row * stride), stride, b, output) };
    }
}

/// Adds `ROWS` left rows times one packed right strip to the output.
/// Inputs and previous sums use canonical M31 residues.
///
/// # Safety
///
/// AVX2 is available. Each of the `ROWS` left rows beginning at `left`,
/// spaced `stride` words apart, contains at least `right.len()` initialized
/// entries within the same allocation.
#[inline]
#[target_feature(enable = "avx2")]
unsafe fn m31_gemm_block<const ROWS: usize>(
    left: *const u32,
    stride: usize,
    right: &[[u32; M31_GEMM_STRIP]],
    output: &mut [[u32; M31_GEMM_STRIP]; ROWS],
) {
    // SAFETY: each row start lies in the checked left allocation.
    let rows = core::array::from_fn(|r| unsafe { left.add(r * stride) });
    let mut sums = [[_mm256_setzero_si256(); 2]; ROWS];
    let mask = _mm256_set1_epi64x(M31 as i64);
    let (groups, tail) = right.as_chunks::<M31_GEMM_FOLD_GROUP>();
    let mut depth = 0;
    for [b0, b1, b2, b3] in groups {
        // SAFETY: these four terms index the strip and every left row.
        unsafe {
            m31_gemm_term(&rows, depth, b0, &mut sums);
            #[cfg(target_arch = "x86_64")]
            hold_m31_sums_in_registers(&mut sums);
            m31_gemm_term(&rows, depth + 1, b1, &mut sums);
            #[cfg(target_arch = "x86_64")]
            hold_m31_sums_in_registers(&mut sums);
            m31_gemm_term(&rows, depth + 2, b2, &mut sums);
            #[cfg(target_arch = "x86_64")]
            hold_m31_sums_in_registers(&mut sums);
            m31_gemm_term(&rows, depth + 3, b3, &mut sums);
        }
        depth += M31_GEMM_FOLD_GROUP;
        // A folded carry is below 2^34. Four more maximal products leave
        // 2^35 - 17 spare units in u64, so the carry fits in the same lane.
        for row in &mut sums {
            for sum in row {
                *sum = fold_m31(*sum, mask);
            }
        }
    }
    if !tail.is_empty() {
        for b in tail {
            // SAFETY: depth indexes this strip and every left row.
            unsafe { m31_gemm_term(&rows, depth, b, &mut sums) };
            depth += 1;
        }
        for row in &mut sums {
            for sum in row {
                *sum = fold_m31(*sum, mask);
            }
        }
    }

    let modulus = _mm256_set1_epi32(M31 as i32);
    for (row, [even, odd]) in output.iter_mut().zip(sums) {
        // Two more folds of the carry bring it into [0, M31].
        let finish = |x| fold_m31(fold_m31(x, mask), mask);
        let packed = _mm256_or_si256(finish(even), _mm256_slli_epi64(finish(odd), 32));
        let dst = row.as_mut_ptr().cast::<__m256i>();
        // SAFETY: each output chunk is one full vector.
        unsafe {
            let updated = _mm256_add_epi32(_mm256_loadu_si256(dst), packed);
            let reduced = _mm256_min_epu32(updated, _mm256_sub_epi32(updated, modulus));
            _mm256_storeu_si256(dst, reduced);
        }
    }
}

/// Keeps each term's sums opaque to LLVM. Reassociating the four terms
/// into an addition tree spills the four-row tile's accumulators.
///
/// # Safety
///
/// The host supports AVX2.
#[cfg(target_arch = "x86_64")]
#[inline]
#[target_feature(enable = "avx2")]
fn hold_m31_sums_in_registers<const ROWS: usize>(sums: &mut [[__m256i; 2]; ROWS]) {
    if let Some([[s0, s1], [s2, s3], [s4, s5], [s6, s7]]) = sums.first_chunk_mut::<4>() {
        // SAFETY: the comment template preserves the named registers and touches no memory.
        unsafe {
            core::arch::asm!(
                "/* {0} {1} {2} {3} {4} {5} {6} {7} */",
                inout(ymm_reg) * s0,
                inout(ymm_reg) * s1,
                inout(ymm_reg) * s2,
                inout(ymm_reg) * s3,
                inout(ymm_reg) * s4,
                inout(ymm_reg) * s5,
                inout(ymm_reg) * s6,
                inout(ymm_reg) * s7,
                options(pure, nomem, nostack, preserves_flags),
            );
        }
    }
}

/// # Safety
///
/// The host supports AVX2.
#[inline]
#[target_feature(enable = "avx2")]
fn fold_m31(value: __m256i, mask: __m256i) -> __m256i {
    _mm256_add_epi64(_mm256_and_si256(value, mask), _mm256_srli_epi64(value, 31))
}

/// # Safety
///
/// AVX2 is available and `rows[r].add(depth)` addresses an initialized word
/// for each row. The array type provides a complete vector of right inputs.
#[inline]
#[target_feature(enable = "avx2")]
unsafe fn m31_gemm_term<const ROWS: usize>(
    rows: &[*const u32; ROWS],
    depth: usize,
    b: &[u32; M31_GEMM_STRIP],
    sums: &mut [[__m256i; 2]; ROWS],
) {
    // SAFETY: the right strip contains one full vector.
    let even = unsafe { _mm256_loadu_si256(b.as_ptr().cast()) };
    let odd = _mm256_srli_epi64(even, 32);
    for (&row, sum) in rows.iter().zip(sums) {
        // SAFETY: depth lies within each row.
        let a = _mm256_set1_epi32(unsafe { *row.add(depth) } as i32);
        sum[0] = _mm256_add_epi64(sum[0], _mm256_mul_epu32(a, even));
        sum[1] = _mm256_add_epi64(sum[1], _mm256_mul_epu32(a, odd));
    }
}

/// Multiplies two 256-bit vectors of eight packed `u32` M31 canonical
/// values lane-wise and returns eight canonical results packed as `u32`.
///
/// # Safety
///
/// Caller must ensure AVX2 is available and inputs are canonical (`< 2^31 - 1`).
///
/// Every argument is a value, so no pointer, length or aliasing condition
/// applies.
#[inline]
#[target_feature(enable = "avx2")]
pub unsafe fn mersenne31_batch_mul8(a: __m256i, b: __m256i) -> __m256i {
    // Even-lane products: mul_epu32 takes the low 32 bits of each 64-bit
    // lane — lanes {0, 2, 4, 6} of the 8×u32 view — and produces four
    // 64-bit products.
    let prod_even = _mm256_mul_epu32(a, b);
    let red_even = reduce_m31_64(prod_even);

    // Odd-lane products: shift each 64-bit lane right by 32 bits so the
    // odd lanes move into the low half, then multiply.
    let a_odd = _mm256_srli_epi64(a, 32);
    let b_odd = _mm256_srli_epi64(b, 32);
    let prod_odd = _mm256_mul_epu32(a_odd, b_odd);
    let red_odd = reduce_m31_64(prod_odd);

    // Odd results move to the high 32 bits of each 64-bit lane.
    let odd_shifted = _mm256_slli_epi64(red_odd, 32);
    _mm256_or_si256(red_even, odd_shifted)
}

/// Batch lane-wise multiplication for `Fp<2^31 - 1>`.
///
/// Computes `out[i] = a[i] * b[i] mod (2^31 - 1)` for all `i`.
///
/// # Safety
///
/// Caller must ensure AVX2 is available at runtime. All input values
/// must be canonical (strictly less than `2^31 - 1`); behaviour is
/// undefined otherwise.
///
/// The length assertions bound every load and store, and the slice references
/// carry pointer validity and exclusive access to `out`.
///
/// # Panics
///
/// Panics if the slice lengths differ.
#[target_feature(enable = "avx2")]
pub unsafe fn mersenne31_batch_mul(a: &[u32], b: &[u32], out: &mut [u32]) {
    assert_eq!(a.len(), b.len(), "mersenne31_batch_mul: length mismatch");
    assert_eq!(a.len(), out.len(), "mersenne31_batch_mul: output length");

    let n = a.len();
    let nvec = n / 8;

    let a_ptr = a.as_ptr() as *const __m256i;
    let b_ptr = b.as_ptr() as *const __m256i;
    let o_ptr = out.as_mut_ptr() as *mut __m256i;

    for i in 0..nvec {
        let av = _mm256_loadu_si256(a_ptr.add(i));
        let bv = _mm256_loadu_si256(b_ptr.add(i));
        let rv = mersenne31_batch_mul8(av, bv);
        _mm256_storeu_si256(o_ptr.add(i), rv);
    }

    let tail_start = nvec * 8;
    for i in tail_start..n {
        let prod = (*a.get_unchecked(i) as u64) * (*b.get_unchecked(i) as u64);
        let lo = (prod as u32) & ((1u32 << 31) - 1);
        let hi = (prod >> 31) as u32;
        let s = lo.wrapping_add(hi);
        let r = (s & ((1u32 << 31) - 1)).wrapping_add(s >> 31);
        let p31 = (1u32 << 31) - 1;
        *out.get_unchecked_mut(i) = if r >= p31 { r - p31 } else { r };
    }
}

/// Batch lane-wise multiply-and-accumulate for `Fp<2^31 - 1>`.
///
/// Computes `acc[i] += a[i] * b[i] mod (2^31 - 1)`; each accumulator lane is
/// reduced after every update.
///
/// # Safety
///
/// Caller must ensure AVX2 is available and all inputs are canonical
/// (`< 2^31 - 1`).
///
/// The length assertions bound every load and store, and the slice references
/// carry pointer validity and exclusive access to `acc`.
///
/// # Panics
///
/// Panics if slice lengths differ.
#[target_feature(enable = "avx2")]
pub unsafe fn mersenne31_batch_mul_add(a: &[u32], b: &[u32], acc: &mut [u32]) {
    assert_eq!(
        a.len(),
        b.len(),
        "mersenne31_batch_mul_add: length mismatch"
    );
    assert_eq!(a.len(), acc.len(), "mersenne31_batch_mul_add: acc length");

    let n = a.len();
    let nvec = n / 8;

    let a_ptr = a.as_ptr() as *const __m256i;
    let b_ptr = b.as_ptr() as *const __m256i;
    let c_ptr = acc.as_mut_ptr() as *mut __m256i;

    let p31_vec = _mm256_set1_epi32(((1u32 << 31) - 1) as i32);

    for i in 0..nvec {
        let av = _mm256_loadu_si256(a_ptr.add(i));
        let bv = _mm256_loadu_si256(b_ptr.add(i));
        let cv = _mm256_loadu_si256(c_ptr.add(i));
        let rv = mersenne31_batch_mul8(av, bv);
        // The 32-bit lane sum is at most 2·(2^31 - 2) < 2^32, so one
        // conditional subtract canonicalises it, as `min_u32(sum, sum - M31)`:
        // `sum - M31` wraps above `sum` exactly when `sum < M31`.
        let sum = _mm256_add_epi32(rv, cv);
        let minned = _mm256_min_epu32(sum, _mm256_sub_epi32(sum, p31_vec));
        _mm256_storeu_si256(c_ptr.add(i), minned);
    }

    let tail_start = nvec * 8;
    let p31 = (1u32 << 31) - 1;
    for i in tail_start..n {
        let prod = (*a.get_unchecked(i) as u64) * (*b.get_unchecked(i) as u64);
        let lo = (prod as u32) & p31;
        let hi = (prod >> 31) as u32;
        let s = lo.wrapping_add(hi);
        let r = (s & p31).wrapping_add(s >> 31);
        let mul = if r >= p31 { r - p31 } else { r };
        let sum = mul.wrapping_add(*acc.get_unchecked(i));
        *acc.get_unchecked_mut(i) = if sum >= p31 { sum - p31 } else { sum };
    }
}

/// Batch dot product for `Fp<2^31 - 1>`.
///
/// Computes `sum(a[i] * b[i]) mod (2^31 - 1)`, returning the canonical
/// sum as a single `u32`. The u64 horizontal sum is reduced after at most
/// `floor(u64::MAX / (M31 - 1))` reduced products, rounded down to whole
/// AVX2 vectors. The scalar tail reduces per product.
///
/// # Safety
///
/// Caller must ensure AVX2 is available and inputs are canonical
/// (`< 2^31 - 1`).
///
/// The length assertion bounds every load. Both slices are only read, through
/// references that carry pointer validity.
///
/// # Panics
///
/// Panics if `a.len() != b.len()`.
#[target_feature(enable = "avx2")]
pub unsafe fn mersenne31_batch_dot(a: &[u32], b: &[u32]) -> u32 {
    mersenne31_batch_dot_chunked(a, b, m31_batch_dot_chunk_len())
}

const M31_DOT_STEP: usize = (256 / u32::BITS) as usize;

fn m31_batch_dot_chunk_len() -> usize {
    let cap = u64::MAX / (M31 - 1);
    let cap = usize::try_from(cap).unwrap_or(usize::MAX);
    cap / M31_DOT_STEP * M31_DOT_STEP
}

/// # Safety
///
/// As for [`mersenne31_batch_dot`], with `cap` a positive multiple of
/// `M31_DOT_STEP` no greater than `m31_batch_dot_chunk_len()`.
#[target_feature(enable = "avx2")]
unsafe fn mersenne31_batch_dot_chunked(a: &[u32], b: &[u32], cap: usize) -> u32 {
    if a.len() <= cap {
        mersenne31_batch_dot_bounded(a, b)
    } else {
        mersenne31_batch_dot_chunks(a, b, cap)
    }
}

/// # Safety
///
/// As for [`mersenne31_batch_dot_chunked`].
#[cold]
#[inline(never)]
#[target_feature(enable = "avx2")]
unsafe fn mersenne31_batch_dot_chunks(a: &[u32], b: &[u32], cap: usize) -> u32 {
    assert_eq!(a.len(), b.len(), "mersenne31_batch_dot: length mismatch");
    let mut total = 0u32;
    for (a, b) in a.chunks(cap).zip(b.chunks(cap)) {
        total += mersenne31_batch_dot_bounded(a, b);
        if total >= M31 as u32 {
            total -= M31 as u32;
        }
    }
    total
}

/// # Safety
///
/// As for [`mersenne31_batch_dot`], with `a.len() <= m31_batch_dot_chunk_len()`.
#[inline(never)]
#[target_feature(enable = "avx2")]
unsafe fn mersenne31_batch_dot_bounded(a: &[u32], b: &[u32]) -> u32 {
    assert_eq!(a.len(), b.len(), "mersenne31_batch_dot: length mismatch");
    let n = a.len();
    let nvec = n / M31_DOT_STEP;

    let a_ptr = a.as_ptr() as *const __m256i;
    let b_ptr = b.as_ptr() as *const __m256i;

    let mut acc_lo = _mm256_setzero_si256();
    let mut acc_hi = _mm256_setzero_si256();

    let mask32 = _mm256_set1_epi64x(0xFFFF_FFFFi64);
    for i in 0..nvec {
        let av = _mm256_loadu_si256(a_ptr.add(i));
        let bv = _mm256_loadu_si256(b_ptr.add(i));
        let rv = mersenne31_batch_mul8(av, bv);
        let even64 = _mm256_and_si256(rv, mask32);
        let odd64 = _mm256_srli_epi64(rv, 32);
        acc_lo = _mm256_add_epi64(acc_lo, even64);
        acc_hi = _mm256_add_epi64(acc_hi, odd64);
    }

    let combined = _mm256_add_epi64(acc_lo, acc_hi);
    // The chunk bound covers the full horizontal sum.
    let lo128 = _mm256_castsi256_si128(combined);
    let hi128 = _mm256_extracti128_si256(combined, 1);
    let sum128 = _mm_add_epi64(lo128, hi128);

    let s0 = _mm_cvtsi128_si64(sum128) as u64;
    let sum128_hi = _mm_srli_si128(sum128, 8);
    let s1 = _mm_cvtsi128_si64(sum128_hi) as u64;

    let mut total: u64 = s0.wrapping_add(s1);

    let p31: u64 = (1u64 << 31) - 1;
    while total >= (1u64 << 31) {
        total = (total & p31) + (total >> 31);
    }
    if total >= p31 {
        total -= p31;
    }

    let tail_start = nvec * M31_DOT_STEP;
    for i in tail_start..n {
        let prod = (*a.get_unchecked(i) as u64) * (*b.get_unchecked(i) as u64);
        let lo = prod & p31;
        let hi = prod >> 31;
        let s = lo + hi;
        let r = (s & p31) + (s >> 31);
        let mul = if r >= p31 { r - p31 } else { r };
        total += mul;
        if total >= p31 {
            total -= p31;
        }
    }

    total as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    const P31: u32 = (1u32 << 31) - 1;

    #[test]
    fn batch_dot_chunk_cap_is_structural() {
        let bound = (u128::from(u64::MAX) / u128::from(P31 - 1)).min(usize::MAX as u128);
        assert_eq!(m31_batch_dot_chunk_len() as u128, bound / 8 * 8);
    }

    #[test]
    fn batch_dot_matches_schoolbook_across_u64_chunks() {
        crate::contract::require(&[("avx2", std::arch::is_x86_feature_detected!("avx2"))]);
        let cap = 32;
        for len in [0, 1, cap, cap + 1, 63, 64, 65, 3 * cap] {
            let a = vec![P31 - 1; len];
            // Multiplying by one gives the largest reduced SIMD addend.
            for value in [P31 - 1, 1] {
                let b = vec![value; len];
                let total: u128 = a
                    .iter()
                    .zip(&b)
                    .map(|(&x, &y)| u128::from(x) * u128::from(y))
                    .sum();
                // SAFETY: AVX2 is available, residues are canonical and cap is
                // a multiple of eight below the structural limit.
                let got = unsafe { mersenne31_batch_dot_chunked(&a, &b, cap) };
                assert_eq!(
                    got,
                    (total % u128::from(P31)) as u32,
                    "len={len}, value={value}"
                );
            }
        }
    }

    fn scalar_m31_mul(a: u32, b: u32) -> u32 {
        ((a as u64 * b as u64) % P31 as u64) as u32
    }

    #[test]
    fn batch_mul_exact_multiple_of_8() {
        crate::contract::require(&[("avx2", std::arch::is_x86_feature_detected!("avx2"))]);
        let a: Vec<u32> = (0..16u32).map(|i| i * 12345 % P31).collect();
        let b: Vec<u32> = (0..16u32).map(|i| i * 67890 % P31).collect();
        let mut out = vec![0u32; 16];
        // SAFETY: AVX2 was detected above.
        unsafe { mersenne31_batch_mul(&a, &b, &mut out) };
        for i in 0..16 {
            assert_eq!(out[i], scalar_m31_mul(a[i], b[i]), "i={i}");
        }
    }

    #[test]
    fn batch_mul_with_tail() {
        crate::contract::require(&[("avx2", std::arch::is_x86_feature_detected!("avx2"))]);
        let a: Vec<u32> = (0..13u32).map(|i| i * 12345 % P31).collect();
        let b: Vec<u32> = (0..13u32).map(|i| i * 67890 % P31).collect();
        let mut out = vec![0u32; 13];
        // SAFETY: AVX2 was detected above.
        unsafe { mersenne31_batch_mul(&a, &b, &mut out) };
        for i in 0..13 {
            assert_eq!(out[i], scalar_m31_mul(a[i], b[i]), "i={i}");
        }
    }

    #[test]
    fn batch_mul_boundary_values() {
        crate::contract::require(&[("avx2", std::arch::is_x86_feature_detected!("avx2"))]);
        let a = vec![0u32, 1, P31 - 1, P31 / 2, 1, P31 - 1, 0, P31 / 3];
        let b = vec![P31 - 1, 0, P31 - 1, 2, P31 / 2, 1, 0, 3];
        let mut out = vec![0u32; 8];
        // SAFETY: AVX2 was detected above.
        unsafe { mersenne31_batch_mul(&a, &b, &mut out) };
        for i in 0..8 {
            assert_eq!(out[i], scalar_m31_mul(a[i], b[i]), "i={i}");
        }
    }

    #[test]
    fn batch_dot_matches_scalar() {
        crate::contract::require(&[("avx2", std::arch::is_x86_feature_detected!("avx2"))]);
        for &len in &[0, 1, 7, 8, 9, 16, 17, 100, 1024] {
            let a: Vec<u32> = (0..len as u32)
                .map(|i| (i.wrapping_mul(17)) % P31)
                .collect();
            let b: Vec<u32> = (0..len as u32)
                .map(|i| (i.wrapping_mul(23) + 5) % P31)
                .collect();
            // SAFETY: AVX2 was detected above.
            let got = unsafe { mersenne31_batch_dot(&a, &b) };
            let mut expected: u64 = 0;
            for i in 0..len {
                expected = (expected + (a[i] as u64 * b[i] as u64) % P31 as u64) % P31 as u64;
            }
            assert_eq!(got as u64, expected, "len={len}");
        }
    }

    #[test]
    fn batch_mul_add_matches_scalar() {
        crate::contract::require(&[("avx2", std::arch::is_x86_feature_detected!("avx2"))]);
        let a: Vec<u32> = (0..16u32).map(|i| (i * 17) % P31).collect();
        let b: Vec<u32> = (0..16u32).map(|i| (i * 29 + 3) % P31).collect();
        let initial_acc: Vec<u32> = (0..16u32).map(|i| (i * 31) % P31).collect();
        let mut acc = initial_acc.clone();
        // SAFETY: AVX2 was detected above.
        unsafe { mersenne31_batch_mul_add(&a, &b, &mut acc) };
        for i in 0..16 {
            let m = scalar_m31_mul(a[i], b[i]);
            let expected = (m + initial_acc[i]) % P31;
            assert_eq!(acc[i], expected, "i={i}");
        }
    }
}

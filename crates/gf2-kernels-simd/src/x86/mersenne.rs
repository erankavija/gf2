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
    assert!(
        acc.len().is_multiple_of(M31_GEMM_STRIP),
        "m31_gemm_slab: incomplete output strip"
    );
    let rows = acc.len() / M31_GEMM_STRIP;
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

    let (pairs, tail) = acc.as_chunks_mut::<{ M31_GEMM_ROWS * M31_GEMM_STRIP }>();
    for (pair, output) in pairs.iter_mut().enumerate() {
        let start = pair * M31_GEMM_ROWS * stride;
        let left0 = &a[start..start + depth];
        let left1 = &a[start + stride..start + stride + depth];
        m31_gemm_pair(left0, left1, b, output);
    }
    if !tail.is_empty() {
        m31_gemm_last_row(&a[extent - depth..extent], b, tail);
    }
}

fn m31_gemm_last_row(left: &[u32], right: &[[u32; M31_GEMM_STRIP]], output: &mut [u32]) {
    for (col, dst) in output.iter_mut().enumerate() {
        let mut sum = 0u64;
        for (a, b) in left
            .chunks(M31_GEMM_FOLD_GROUP)
            .zip(right.chunks(M31_GEMM_FOLD_GROUP))
        {
            let group: u64 = a
                .iter()
                .zip(b)
                .map(|(&a, b)| u64::from(a) * u64::from(b[col]))
                .sum();
            sum += (group & M31) + (group >> 31);
        }
        for _ in 0..3 {
            sum = (sum & M31) + (sum >> 31);
        }
        sum += u64::from(*dst);
        *dst = if sum >= M31 { sum - M31 } else { sum } as u32;
    }
}

/// # Safety
///
/// The host supports AVX2. The array types provide one complete vector per
/// right row and two complete vectors in the output.
#[inline]
#[target_feature(enable = "avx2")]
unsafe fn m31_gemm_pair(
    left0: &[u32],
    left1: &[u32],
    right: &[[u32; M31_GEMM_STRIP]],
    output: &mut [u32; M31_GEMM_ROWS * M31_GEMM_STRIP],
) {
    let (left0, tail0) = left0.as_chunks::<M31_GEMM_FOLD_GROUP>();
    let (left1, tail1) = left1.as_chunks::<M31_GEMM_FOLD_GROUP>();
    let (right, tail_right) = right.as_chunks::<M31_GEMM_FOLD_GROUP>();
    let mask = _mm256_set1_epi64x(M31 as i64);
    let zero = _mm256_setzero_si256();
    let mut sums = [zero; 4];

    // Four raw products fit in a u64. Each folded group is below 2^34,
    // so at most 2^30 - 1 groups and one partial group fit in a slab sum.
    let full_groups = right.len().min(left0.len()).min(left1.len());
    for group_index in 0..full_groups {
        let a0 = &left0[group_index];
        let a1 = &left1[group_index];
        let b = &right[group_index];
        let mut group = [zero; 4];
        for i in 0..M31_GEMM_FOLD_GROUP {
            m31_gemm_term(a0[i], a1[i], &b[i], &mut group);
            hold_in_registers(&mut group);
        }
        for (sum, group) in sums.iter_mut().zip(group) {
            *sum = _mm256_add_epi64(*sum, fold_m31(group, mask));
        }
    }
    if !tail_right.is_empty() {
        let mut group = [zero; 4];
        for ((&a0, &a1), b) in tail0.iter().zip(tail1).zip(tail_right) {
            m31_gemm_term(a0, a1, b, &mut group);
        }
        for (sum, group) in sums.iter_mut().zip(group) {
            *sum = _mm256_add_epi64(*sum, fold_m31(group, mask));
        }
    }

    for sum in &mut sums {
        *sum = fold_m31(fold_m31(fold_m31(*sum, mask), mask), mask);
    }
    let modulus = _mm256_set1_epi32(M31 as i32);
    let (rows, _) = output.as_chunks_mut::<M31_GEMM_STRIP>();
    for (row, lanes) in rows.iter_mut().zip(sums.as_chunks::<2>().0) {
        let packed = _mm256_or_si256(lanes[0], _mm256_slli_epi64(lanes[1], 32));
        let dst = row.as_mut_ptr().cast::<__m256i>();
        // SAFETY: each output chunk is one full vector.
        unsafe {
            let updated = _mm256_add_epi32(_mm256_loadu_si256(dst), packed);
            let reduced = _mm256_min_epu32(updated, _mm256_sub_epi32(updated, modulus));
            _mm256_storeu_si256(dst, reduced);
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

/// Emits no instruction, but makes each term's sums opaque to the optimizer.
/// Without it LLVM reassociates a group's sixteen products into an addition
/// tree whose live values, beside the four hoisted right rows, exceed the
/// sixteen ymm registers and spill an accumulator inside the group loop.
///
/// # Safety
///
/// The host supports AVX2.
#[inline]
#[target_feature(enable = "avx2")]
fn hold_in_registers(sums: &mut [__m256i; 4]) {
    let [mut s0, mut s1, mut s2, mut s3] = *sums;
    // SAFETY: the template is a comment; it reads and writes only the four
    // named registers and touches no memory, stack or flags.
    unsafe {
        core::arch::asm!(
            "/* {0} {1} {2} {3} */",
            inout(ymm_reg) s0,
            inout(ymm_reg) s1,
            inout(ymm_reg) s2,
            inout(ymm_reg) s3,
            options(pure, nomem, nostack, preserves_flags),
        );
    }
    *sums = [s0, s1, s2, s3];
}

/// # Safety
///
/// The host supports AVX2. The right row holds exactly one vector.
#[inline]
#[target_feature(enable = "avx2")]
fn m31_gemm_term(a0: u32, a1: u32, b: &[u32; M31_GEMM_STRIP], sums: &mut [__m256i; 4]) {
    // SAFETY: the right row holds exactly one vector.
    let even = unsafe { _mm256_loadu_si256(b.as_ptr().cast::<__m256i>()) };
    let odd = _mm256_srli_epi64(even, 32);
    let a0 = _mm256_set1_epi32(a0 as i32);
    let a1 = _mm256_set1_epi32(a1 as i32);
    sums[0] = _mm256_add_epi64(sums[0], _mm256_mul_epu32(a0, even));
    sums[1] = _mm256_add_epi64(sums[1], _mm256_mul_epu32(a0, odd));
    sums[2] = _mm256_add_epi64(sums[2], _mm256_mul_epu32(a1, even));
    sums[3] = _mm256_add_epi64(sums[3], _mm256_mul_epu32(a1, odd));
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

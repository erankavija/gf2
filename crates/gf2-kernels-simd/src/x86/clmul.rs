//! Raw carry-less multiplication kernels using PCLMULQDQ and VPCLMULQDQ:
//! `clmul_u64` and the batch lanes return the unreduced product;
//! `clmul_barrett_reduce` multiplies and reduces modulo a field polynomial.

use crate::gf2m::{Side, WordModulus};

/// Raw carry-less multiplication of two 64-bit GF(2) polynomials.
///
/// Returns the full 128-bit product `a(x) * b(x)` with no modular reduction.
/// The result can have degree up to `deg(a) + deg(b)` (at most 126 for two 63-degree inputs).
///
/// # Safety
///
/// Requires the PCLMULQDQ and SSE4.1 CPU features. Caller must verify
/// availability before calling.
///
/// Every argument is a value, so no pointer, length or aliasing condition
/// applies.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "pclmulqdq", enable = "sse4.1")]
pub unsafe fn clmul_u64(a: u64, b: u64) -> u128 {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;

    let a_reg = _mm_set_epi64x(0, a as i64);
    let b_reg = _mm_set_epi64x(0, b as i64);
    let product = _mm_clmulepi64_si128::<0x00>(a_reg, b_reg);

    let lo = _mm_extract_epi64::<0>(product) as u64;
    let hi = _mm_extract_epi64::<1>(product) as u64;

    (hi as u128) << 64 | (lo as u128)
}

/// Sequential PCLMULQDQ batch carry-less multiplication.
///
/// Computes `out[i] = a[i] * b[i]` (carry-less, no reduction) for each index.
/// Lane selection belongs to [`crate::gf2m::detect`]; this entry point
/// executes the sequential lane without a per-call feature check.
///
/// # Panics
///
/// Panics if slices have different lengths.
///
/// # Safety
///
/// Requires the PCLMULQDQ and SSE4.1 CPU features. Caller must verify
/// availability before calling.
///
/// Every slice access is bounds-checked; the references carry pointer validity
/// and exclusive access to `out`.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "pclmulqdq", enable = "sse4.1")]
pub unsafe fn clmul_batch(a: &[u64], b: &[u64], out: &mut [u128]) {
    assert_batch_lengths(a, b, out);
    clmul_batch_sequential(a, b, out);
}

pub(crate) fn assert_batch_lengths(a: &[u64], b: &[u64], out: &[u128]) {
    assert_eq!(a.len(), b.len(), "input slices must have equal length");
    assert_eq!(
        a.len(),
        out.len(),
        "output slice must have same length as inputs"
    );
}

/// Lane tag published when [`crate::gf2m::detect_with_clmul_batch_preference`] selects the 256-bit
/// VPCLMULQDQ kernel.
pub(crate) const CLMUL_BATCH_PATH_YMM: &str = "avx2+vpclmulqdq-ymm";

/// Lane tag published when [`crate::gf2m::detect`] selects the sequential
/// PCLMULQDQ kernel.
pub(crate) const CLMUL_BATCH_PATH_XMM: &str = "pclmulqdq-scalar-xmm";

/// Reports whether this host supports the 256-bit VPCLMULQDQ raw batch lane.
///
/// The detect-time selector uses this capability predicate. It names exactly the
/// features [`clmul_batch_vpclmul`] executes:
///
/// - `avx2` for the 256-bit lane construction and 128-bit lane extraction,
/// - `vpclmulqdq` for the two-lane carry-less multiply,
/// - `pclmulqdq` and `sse4.1` for the odd-length tail through [`clmul_u64`].
///
/// AVX512VL is unnecessary for the VEX-encoded YMM instruction.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[inline]
pub(crate) fn ymm_batch_lane_supported() -> bool {
    use std::arch::is_x86_feature_detected;

    is_x86_feature_detected!("avx2")
        && is_x86_feature_detected!("vpclmulqdq")
        && is_x86_feature_detected!("pclmulqdq")
        && is_x86_feature_detected!("sse4.1")
}

/// Sequential PCLMULQDQ fallback for batch carry-less multiplication.
///
/// # Safety
///
/// The host supports PCLMULQDQ and SSE4.1. Each unaligned load reads a
/// bounds-checked slice of two words, and each store writes one `u128`, which
/// has the alignment of the vector. The references carry pointer validity and
/// exclusive access to `out`.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "pclmulqdq", enable = "sse4.1")]
unsafe fn clmul_batch_sequential(a: &[u64], b: &[u64], out: &mut [u128]) {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;

    // One load of each operand serves two products.
    let (a_runs, a_tail) = a.as_chunks::<8>();
    let (b_runs, b_tail) = b.as_chunks::<8>();
    let (out_runs, out_tail) = out.as_chunks_mut::<8>();
    for ((a, b), out) in a_runs.iter().zip(b_runs).zip(out_runs) {
        for i in 0..4 {
            let (a, b) = (&a[2 * i..][..2], &b[2 * i..][..2]);
            let out = &mut out[2 * i..][..2];
            let x = _mm_loadu_si128(a.as_ptr().cast());
            let y = _mm_loadu_si128(b.as_ptr().cast());
            _mm_store_si128((&raw mut out[0]).cast(), _mm_clmulepi64_si128::<0x00>(x, y));
            _mm_store_si128((&raw mut out[1]).cast(), _mm_clmulepi64_si128::<0x11>(x, y));
        }
    }
    for ((a, b), out) in a_tail.iter().zip(b_tail).zip(out_tail) {
        *out = clmul_u64(*a, *b);
    }
}

/// VPCLMULQDQ batch carry-less multiplication, two products per instruction.
///
/// Each `__m256i` holds two 64-bit operands in the low halves of its 128-bit
/// lanes. An odd trailing element goes through [`clmul_u64`].
///
/// # Safety
///
/// Requires the AVX2, VPCLMULQDQ, PCLMULQDQ and SSE4.1 CPU features:
/// AVX2 for the 256-bit lane construction and extraction, VPCLMULQDQ for the
/// two-lane carry-less multiply, and PCLMULQDQ with SSE4.1 for the
/// odd-length tail. [`ymm_batch_lane_supported`] is the runtime predicate
/// that establishes them.
///
/// Every slice access is bounds-checked; the references carry pointer validity
/// and exclusive access to `out`.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(
    enable = "avx2",
    enable = "vpclmulqdq",
    enable = "pclmulqdq",
    enable = "sse4.1"
)]
pub(crate) unsafe fn clmul_batch_vpclmul(a: &[u64], b: &[u64], out: &mut [u128]) {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;

    let n = a.len();
    let mut i = 0;

    while i + 2 <= n {
        let a_vec = _mm256_set_epi64x(0, a[i + 1] as i64, 0, a[i] as i64);
        let b_vec = _mm256_set_epi64x(0, b[i + 1] as i64, 0, b[i] as i64);

        let product = _mm256_clmulepi64_epi128::<0x00>(a_vec, b_vec);

        let lo_lane = _mm256_extracti128_si256::<0>(product);
        let hi_lane = _mm256_extracti128_si256::<1>(product);

        let lo0 = _mm_extract_epi64::<0>(lo_lane) as u64;
        let hi0 = _mm_extract_epi64::<1>(lo_lane) as u64;
        out[i] = (hi0 as u128) << 64 | (lo0 as u128);

        let lo1 = _mm_extract_epi64::<0>(hi_lane) as u64;
        let hi1 = _mm_extract_epi64::<1>(hi_lane) as u64;
        out[i + 1] = (hi1 as u128) << 64 | (lo1 as u128);

        i += 2;
    }

    while i < n {
        out[i] = clmul_u64(a[i], b[i]);
        i += 1;
    }
}

/// Carry-less multiplication with Barrett reduction, all in one PCLMULQDQ pass.
///
/// Performs: `a * b mod P(x)` using Barrett reduction with precomputed `mu`.
/// All three carry-less multiplications use PCLMULQDQ.
///
/// # Arguments
///
/// * `a` - First field element (m bits).
/// * `b` - Second field element (m bits).
/// * `mu` - Barrett constant `x^(2m) / P(x)`, fits in `u64` for `m <= 63`.
/// * `modulus` - Irreducible polynomial `P(x)`, fits in `u64` for `m <= 63`.
/// * `degree` - Field degree m.
///
/// # Safety
///
/// Requires the PCLMULQDQ and SSE4.1 CPU features.
///
/// Every argument is a value, so no pointer, length or aliasing condition
/// applies.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "pclmulqdq", enable = "sse4.1")]
pub unsafe fn clmul_barrett_reduce(a: u64, b: u64, mu: u64, modulus: u64, degree: u32) -> u64 {
    if a == 0 || b == 0 {
        return 0;
    }
    // SAFETY: The caller guarantees PCLMULQDQ and SSE4.1.
    unsafe {
        reduce_word(
            clmul_u64(a, b),
            WordModulus::from_leading(modulus, mu, degree),
        )
    }
}

/// Barrett reduction of a carry-less product, or a sum of products, of
/// degree below `2m`, shared with the portable lane through
/// [`WordModulus::reduce_with`].
///
/// # Safety
///
/// Requires the PCLMULQDQ and SSE4.1 CPU features.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "pclmulqdq", enable = "sse4.1")]
#[inline]
unsafe fn reduce_word(sum: u128, modulus: WordModulus) -> u64 {
    // SAFETY: The caller guarantees PCLMULQDQ and SSE4.1.
    modulus.reduce_with(sum, |a, b| unsafe { clmul_u64(a, b) })
}

/// [`reduce_word`] of a product held in an XMM register.
///
/// # Safety
///
/// Requires the PCLMULQDQ and SSE4.1 CPU features.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "pclmulqdq", enable = "sse4.1")]
#[inline]
unsafe fn reduce_lane(product: core::arch::x86_64::__m128i, modulus: WordModulus) -> u64 {
    use core::arch::x86_64::*;
    let lo = _mm_extract_epi64::<0>(product) as u64;
    let hi = _mm_extract_epi64::<1>(product) as u64;
    // SAFETY: The caller guarantees PCLMULQDQ and SSE4.1.
    unsafe { reduce_word(((hi as u128) << 64) | lo as u128, modulus) }
}

/// Barrett-reduced `Σ word(Left, a[i]) · word(Right, b[i])` over one-word
/// GF(2^m), with the carry-less products XORed unreduced.
///
/// `a` and `b` have equal length; unequal lengths give an unspecified sum.
///
/// # Safety
///
/// Requires the PCLMULQDQ and SSE4.1 CPU features. Slice accesses are
/// bounds-checked.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "pclmulqdq", enable = "sse4.1")]
pub unsafe fn dot_barrett<T>(
    a: &[T],
    b: &[T],
    modulus: WordModulus,
    word: impl Fn(Side, &T) -> u64,
) -> u64 {
    use core::arch::x86_64::*;
    let lane = |side, x: &T| _mm_set_epi64x(0, word(side, x) as i64);
    let mut acc = [_mm_setzero_si128(); 2];
    let (a_pairs, a_tail) = a.as_chunks::<2>();
    let (b_pairs, b_tail) = b.as_chunks::<2>();
    for (x, y) in a_pairs.iter().zip(b_pairs) {
        for (sum, (x, y)) in acc.iter_mut().zip(x.iter().zip(y)) {
            *sum = _mm_xor_si128(
                *sum,
                _mm_clmulepi64_si128::<0>(lane(Side::Left, x), lane(Side::Right, y)),
            );
        }
    }
    if let ([x], [y]) = (a_tail, b_tail) {
        acc[0] = _mm_xor_si128(
            acc[0],
            _mm_clmulepi64_si128::<0>(lane(Side::Left, x), lane(Side::Right, y)),
        );
    }
    // SAFETY: The caller guarantees PCLMULQDQ and SSE4.1.
    unsafe { reduce_lane(_mm_xor_si128(acc[0], acc[1]), modulus) }
}

/// Barrett-reduces a product sum of degree below `2m`.
///
/// # Safety
///
/// Requires the PCLMULQDQ and SSE4.1 CPU features.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "pclmulqdq", enable = "sse4.1")]
pub unsafe fn reduce_sum(sum: u128, modulus: WordModulus) -> u64 {
    // SAFETY: The caller guarantees PCLMULQDQ and SSE4.1.
    unsafe { reduce_word(sum, modulus) }
}

/// XORs the unreduced carry-less product `factor · word(x[i])` into
/// `sums[i]` for each index of the shorter slice.
///
/// # Safety
///
/// Requires the PCLMULQDQ and SSE4.1 CPU features.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "pclmulqdq", enable = "sse4.1")]
pub unsafe fn axpy_unreduced<T>(sums: &mut [u128], factor: u64, x: &[T], word: impl Fn(&T) -> u64) {
    use core::arch::x86_64::*;
    let factor = _mm_set_epi64x(0, factor as i64);
    for (sum, x) in sums.iter_mut().zip(x) {
        let product = _mm_clmulepi64_si128::<0>(factor, _mm_set_epi64x(0, word(x) as i64));
        let slot: *mut u128 = sum;
        // SAFETY: `slot` is a valid, exclusive 16-byte location; unaligned
        // accesses are permitted.
        unsafe {
            let total = _mm_xor_si128(_mm_loadu_si128(slot.cast()), product);
            _mm_storeu_si128(slot.cast(), total);
        }
    }
}

/// Writes the `width` Barrett-reduced product sums of each CSR row of `A`
/// times the row-major `rhs`, with the carry-less products of a row XORed
/// unreduced, under the CSR shape contract of
/// [`WordDot::csr`](crate::gf2m::WordDot::csr).
///
/// # Safety
///
/// Requires the PCLMULQDQ and SSE4.1 CPU features. Slice accesses are
/// bounds-checked.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "pclmulqdq", enable = "sse4.1")]
#[allow(clippy::too_many_arguments)]
pub unsafe fn csr_barrett<T, O>(
    row_ptr: &[usize],
    cols: &[usize],
    values: &[T],
    rhs: &[T],
    width: usize,
    out: &mut [O],
    modulus: WordModulus,
    word: impl Fn(Side, &T) -> u64,
    mut write: impl FnMut(&mut O, u64),
) {
    for (bounds, dst) in row_ptr.windows(2).zip(out.chunks_exact_mut(width)) {
        let range = bounds[0]..bounds[1];
        let (values, cols) = (&values[range.clone()], &cols[range]);
        let mut j = 0;
        // Eight accumulators leave registers for the broadcast entry and a product.
        while width - j >= 8 {
            // SAFETY: The caller guarantees PCLMULQDQ and SSE4.1.
            let sums = unsafe { row_block::<8, T>(values, cols, rhs, width, j, &word) };
            for (cell, sum) in dst[j..j + 8].iter_mut().zip(sums) {
                // SAFETY: The caller guarantees PCLMULQDQ and SSE4.1.
                write(cell, unsafe { reduce_lane(sum, modulus) });
            }
            j += 8;
        }
        while j < width {
            // SAFETY: The caller guarantees PCLMULQDQ and SSE4.1.
            let [sum] = unsafe { row_block::<1, T>(values, cols, rhs, width, j, &word) };
            // SAFETY: The caller guarantees PCLMULQDQ and SSE4.1.
            write(&mut dst[j], unsafe { reduce_lane(sum, modulus) });
            j += 1;
        }
    }
}

/// Unreduced sums of `B` adjacent output columns starting at `j`.
///
/// # Safety
///
/// Requires the PCLMULQDQ and SSE4.1 CPU features.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "pclmulqdq", enable = "sse4.1")]
#[inline]
unsafe fn row_block<const B: usize, T>(
    values: &[T],
    cols: &[usize],
    rhs: &[T],
    width: usize,
    j: usize,
    word: &impl Fn(Side, &T) -> u64,
) -> [core::arch::x86_64::__m128i; B] {
    use core::arch::x86_64::*;
    let mut acc = [_mm_setzero_si128(); B];
    for (value, &col) in values.iter().zip(cols) {
        let entry = _mm_set_epi64x(0, word(Side::Left, value) as i64);
        let row = &rhs[col * width + j..][..B];
        for (sum, x) in acc.iter_mut().zip(row) {
            let product =
                _mm_clmulepi64_si128::<0>(entry, _mm_set_epi64x(0, word(Side::Right, x) as i64));
            *sum = _mm_xor_si128(*sum, product);
        }
    }
    acc
}

#[cfg(test)]
mod tests {
    use super::*;
    // Reference oracle shared with production code. Centralising the
    // bit-by-bit algorithm in `clmul_scalar` keeps this test module in
    // lock-step with `gf2_core::gf2m::barrett::clmul`.
    use crate::clmul_u64_scalar as scalar_clmul;

    #[test]
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    fn test_clmul_u64_matches_scalar() {
        use std::arch::is_x86_feature_detected;
        crate::contract::require(&[(
            "pclmulqdq+sse4.1",
            is_x86_feature_detected!("pclmulqdq") && is_x86_feature_detected!("sse4.1"),
        )]);

        let test_cases: Vec<(u64, u64)> = vec![
            (0, 0),
            (0, 1),
            (1, 0),
            (1, 1),
            (0xFF, 0xFF),
            (0xFFFF, 0xFFFF),
            (0xFFFF_FFFF_FFFF_FFFF, 1),
            (1, 0xFFFF_FFFF_FFFF_FFFF),
            (0xDEAD_BEEF, 0xCAFE_BABE),
            (0x0123_4567_89AB_CDEF, 0xFEDC_BA98_7654_3210),
            (2, 3), // (x) * (x + 1) = x^2 + x
            (0b1011, 0b1101),
            (0x8000_0000_0000_0000, 0x8000_0000_0000_0000),
            (0x7FFF_FFFF_FFFF_FFFF, 0x7FFF_FFFF_FFFF_FFFF),
        ];

        for (a, b) in test_cases {
            let expected = scalar_clmul(a, b);
            // SAFETY: PCLMULQDQ and SSE4.1 were detected above.
            let result = unsafe { clmul_u64(a, b) };
            assert_eq!(
                result, expected,
                "clmul_u64({a:#018x}, {b:#018x}): got {result:#034x}, expected {expected:#034x}"
            );
        }
    }

    #[test]
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    fn test_clmul_u64_commutative() {
        use std::arch::is_x86_feature_detected;
        crate::contract::require(&[(
            "pclmulqdq+sse4.1",
            is_x86_feature_detected!("pclmulqdq") && is_x86_feature_detected!("sse4.1"),
        )]);

        let pairs = [
            (0xABCD_EF01u64, 0x1234_5678u64),
            (0xFFFF, 0x0001),
            (0xDEAD_BEEF_CAFE_BABE, 0x0123_4567_89AB_CDEF),
        ];

        for (a, b) in pairs {
            // SAFETY: PCLMULQDQ and SSE4.1 were detected above.
            let ab = unsafe { clmul_u64(a, b) };
            // SAFETY: PCLMULQDQ and SSE4.1 were detected above.
            let ba = unsafe { clmul_u64(b, a) };
            assert_eq!(ab, ba, "commutativity failed for ({a:#x}, {b:#x})");
        }
    }

    #[test]
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    fn test_clmul_u64_exhaustive_small() {
        use std::arch::is_x86_feature_detected;
        crate::contract::require(&[(
            "pclmulqdq+sse4.1",
            is_x86_feature_detected!("pclmulqdq") && is_x86_feature_detected!("sse4.1"),
        )]);

        for a in 0u64..=255 {
            for b in 0u64..=255 {
                let expected = scalar_clmul(a, b);
                // SAFETY: PCLMULQDQ and SSE4.1 were detected above.
                let result = unsafe { clmul_u64(a, b) };
                assert_eq!(
                    result, expected,
                    "clmul_u64({a}, {b}): got {result:#x}, expected {expected:#x}"
                );
            }
        }
    }

    /// Operand palette that stresses every structural case of a 64x64
    /// carry-less product: zero, one, the low and high single bits, the
    /// all-ones word, and the two alternating masks.
    const ADVERSARIAL: [u64; 8] = [
        0,
        1,
        0x8000_0000_0000_0000,
        0xFFFF_FFFF_FFFF_FFFF,
        0xAAAA_AAAA_AAAA_AAAA,
        0x5555_5555_5555_5555,
        0x0123_4567_89AB_CDEF,
        0xFEDC_BA98_7654_3210,
    ];

    /// SplitMix64 (`@/citation/Steele2014`), so random operands are
    /// reproducible without a dependency.
    fn splitmix64(state: &mut u64) -> u64 {
        *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = *state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// The batch cases every raw-batch lane reproduces bit for bit.
    ///
    /// Lengths cover the empty input, the odd lengths that leave a non-vector
    /// tail, and the 0/1/63/64/65 word boundaries. Operands cover the
    /// adversarial palette and seeded random words.
    fn lane_conformance_cases() -> Vec<(Vec<u64>, Vec<u64>)> {
        let lengths = [0usize, 1, 2, 3, 4, 5, 7, 63, 64, 65, 127, 128, 129];
        let mut cases = Vec::new();
        for len in lengths {
            let a: Vec<u64> = (0..len)
                .map(|i| ADVERSARIAL[i % ADVERSARIAL.len()])
                .collect();
            let b: Vec<u64> = (0..len)
                .map(|i| ADVERSARIAL[(i * 3 + 1) % ADVERSARIAL.len()])
                .collect();
            cases.push((a, b));

            let mut state = 0xC0FF_EE00_D15E_A5E5 ^ (len as u64);
            let a: Vec<u64> = (0..len).map(|_| splitmix64(&mut state)).collect();
            let b: Vec<u64> = (0..len).map(|_| splitmix64(&mut state)).collect();
            cases.push((a, b));
        }
        cases
    }

    /// The portable scalar batch reference: the workspace-wide bit-by-bit
    /// carry-less multiply applied element by element.
    fn scalar_batch(a: &[u64], b: &[u64]) -> Vec<u128> {
        a.iter()
            .zip(b.iter())
            .map(|(&x, &y)| scalar_clmul(x, y))
            .collect()
    }

    /// Runs the shared batch conformance suite against one lane.
    fn assert_lane_matches_scalar(lane: &str, mut run: impl FnMut(&[u64], &[u64], &mut [u128])) {
        for (a, b) in lane_conformance_cases() {
            let expected = scalar_batch(&a, &b);
            let mut out = vec![0u128; a.len()];
            run(&a, &b, &mut out);
            assert_eq!(
                out,
                expected,
                "{lane} lane differs from the portable scalar reference at len={}",
                a.len()
            );
        }
    }

    #[test]
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    fn ymm_lane_matches_portable_scalar() {
        crate::contract::require(&[(
            "avx2+vpclmulqdq+pclmulqdq+sse4.1",
            ymm_batch_lane_supported(),
        )]);
        let fns = crate::gf2m::detect_with_clmul_batch_preference(crate::gf2m::ClmulBatchLane::Ymm)
            .unwrap();
        assert_lane_matches_scalar(CLMUL_BATCH_PATH_YMM, fns.clmul_batch_fn.unwrap());
    }

    #[test]
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    fn sequential_lane_matches_portable_scalar() {
        use std::arch::is_x86_feature_detected;
        crate::contract::require(&[(
            "pclmulqdq+sse4.1",
            is_x86_feature_detected!("pclmulqdq") && is_x86_feature_detected!("sse4.1"),
        )]);
        // SAFETY: PCLMULQDQ and SSE4.1 were detected above.
        assert_lane_matches_scalar(CLMUL_BATCH_PATH_XMM, |a, b, out| unsafe {
            clmul_batch_sequential(a, b, out);
        });
    }

    #[test]
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    fn dispatched_batch_matches_portable_scalar() {
        use std::arch::is_x86_feature_detected;
        crate::contract::require(&[(
            "pclmulqdq+sse4.1",
            is_x86_feature_detected!("pclmulqdq") && is_x86_feature_detected!("sse4.1"),
        )]);
        let fns = crate::gf2m::detect().unwrap();
        assert_lane_matches_scalar(fns.clmul_batch_path.unwrap(), fns.clmul_batch_fn.unwrap());
    }

    #[test]
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    fn dispatched_batch_agrees_with_both_lanes() {
        crate::contract::require(&[(
            "avx2+vpclmulqdq+pclmulqdq+sse4.1",
            ymm_batch_lane_supported(),
        )]);
        for (a, b) in lane_conformance_cases() {
            let mut ymm = vec![0u128; a.len()];
            let mut xmm = vec![0u128; a.len()];
            // SAFETY: `ymm_batch_lane_supported` held above; it detects the
            // features of both lanes.
            unsafe {
                clmul_batch_vpclmul(&a, &b, &mut ymm);
                clmul_batch_sequential(&a, &b, &mut xmm);
            }
            assert_eq!(ymm, xmm, "lanes disagree at len={}", a.len());
        }
    }

    #[test]
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    fn test_clmul_barrett_reduce_matches_scalar() {
        use std::arch::is_x86_feature_detected;
        crate::contract::require(&[(
            "pclmulqdq+sse4.1",
            is_x86_feature_detected!("pclmulqdq") && is_x86_feature_detected!("sse4.1"),
        )]);

        let polys: &[(u32, u64)] = &[
            (2, 0b111),                // x^2 + x + 1
            (3, 0b1011),               // x^3 + x + 1
            (4, 0b10011),              // x^4 + x + 1
            (5, 0b100101),             // x^5 + x^2 + 1
            (6, 0b1000011),            // x^6 + x + 1
            (7, 0b10000011),           // x^7 + x + 1
            (8, 0b100011101),          // x^8 + x^4 + x^3 + x^2 + 1
            (9, 0b1000010001),         // x^9 + x^4 + 1
            (10, 0b10000001001),       // x^10 + x^3 + 1
            (11, 0b100000000101),      // x^11 + x^2 + 1
            (12, 0b1000001010011),     // x^12 + x^6 + x^4 + x + 1
            (13, 0b10000000011011),    // x^13 + x^4 + x^3 + x + 1
            (14, 0b100010001000011),   // x^14 + x^10 + x^6 + x + 1
            (15, 0b1000000000000011),  // x^15 + x + 1
            (16, 0b10001000000001011), // x^16 + x^12 + x^3 + x + 1
        ];

        for &(m, poly) in polys {
            let mut remainder: u128 = 1u128 << (2 * m);
            let mut mu: u64 = 0;
            let p = poly as u128;
            for i in (0..=m).rev() {
                let bit_pos = m + i;
                if (remainder >> bit_pos) & 1 == 1 {
                    mu |= 1u64 << i;
                    remainder ^= p << i;
                }
            }

            let field_mask = (1u64 << m) - 1;
            let num_elements = 1u64 << m;
            let test_count = if num_elements <= 256 {
                num_elements
            } else {
                256
            };

            for i in 0..test_count {
                let a = if num_elements <= 256 {
                    i
                } else {
                    i.wrapping_mul(0x9E37_79B9) & field_mask | 1
                };
                for j in 0..test_count {
                    let b = if num_elements <= 256 {
                        j
                    } else {
                        j.wrapping_mul(0x6C62_272E) & field_mask | 1
                    };

                    // SAFETY: PCLMULQDQ and SSE4.1 were detected above.
                    let simd_result = unsafe { clmul_barrett_reduce(a, b, mu, poly, m) };

                    let product = scalar_clmul(a, b);
                    let mut r = product;
                    for bit in (m..128).rev() {
                        if (r >> bit) & 1 == 1 {
                            r ^= (poly as u128) << (bit - m);
                        }
                    }
                    let expected = (r as u64) & field_mask;

                    assert_eq!(
                        simd_result, expected,
                        "m={m}, a={a:#x}, b={b:#x}: SIMD={simd_result:#x}, expected={expected:#x}"
                    );
                }
            }
        }
    }
}

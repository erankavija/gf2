//! AVX2 nibble-shuffle operations on four packed F_7 words at a time.

#[cfg(target_arch = "x86")]
use core::arch::x86::*;
#[cfg(target_arch = "x86_64")]
use core::arch::x86_64::*;

const ADD: u8 = 0;
const SUB: u8 = 1;
const MUL: u8 = 2;

/// Maps both nibbles of every byte and clears bytes containing invalid digits.
///
/// # Safety
///
/// The host must support AVX2.
#[target_feature(enable = "avx2")]
fn nibble_bytes<const OP: u8>(a: __m256i, b: __m256i) -> __m256i {
    let mask = _mm256_set1_epi8(15);
    let al = _mm256_and_si256(a, mask);
    let ah = _mm256_and_si256(_mm256_srli_epi16::<4>(a), mask);
    let bl = _mm256_and_si256(b, mask);
    let bh = _mm256_and_si256(_mm256_srli_epi16::<4>(b), mask);
    let largest = _mm256_max_epu8(_mm256_max_epu8(al, ah), _mm256_max_epu8(bl, bh));
    let valid = _mm256_cmpgt_epi8(_mm256_set1_epi8(7), largest);
    let lo = nibble_op::<OP>(al, bl);
    let hi = nibble_op::<OP>(ah, bh);
    _mm256_and_si256(valid, _mm256_or_si256(lo, _mm256_slli_epi16::<4>(hi)))
}

/// Computes one field operation per byte lane.
///
/// # Safety
///
/// The host must support AVX2.
#[target_feature(enable = "avx2")]
fn nibble_op<const OP: u8>(a: __m256i, b: __m256i) -> __m256i {
    if OP == MUL {
        // Base 3 generates the six nonzero residues. The sum of two logs is 0..=10.
        let log = _mm256_broadcastsi128_si256(_mm_setr_epi8(
            0, 0, 2, 1, 4, 5, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        ));
        let exp = _mm256_broadcastsi128_si256(_mm_setr_epi8(
            1, 3, 2, 6, 4, 5, 1, 3, 2, 6, 4, 0, 0, 0, 0, 0,
        ));
        let sum = _mm256_add_epi8(_mm256_shuffle_epi8(log, a), _mm256_shuffle_epi8(log, b));
        let nonzero = _mm256_cmpgt_epi8(_mm256_min_epu8(a, b), _mm256_setzero_si256());
        return _mm256_and_si256(nonzero, _mm256_shuffle_epi8(exp, sum));
    }
    let reduce = _mm256_broadcastsi128_si256(_mm_setr_epi8(
        0, 1, 2, 3, 4, 5, 6, 0, 1, 2, 3, 4, 5, 6, 0, 1,
    ));
    let sum = if OP == ADD {
        _mm256_add_epi8(a, b)
    } else {
        _mm256_add_epi8(_mm256_sub_epi8(a, b), _mm256_set1_epi8(7))
    };
    _mm256_shuffle_epi8(reduce, sum)
}

/// # Safety
///
/// `offset + 4 <= src.len()` and the host supports AVX2. `src` is read through
/// a reference that carries pointer validity.
#[inline(always)]
unsafe fn load256(src: &[u64], offset: usize) -> __m256i {
    _mm256_loadu_si256(src.as_ptr().add(offset) as *const __m256i)
}

/// # Safety
///
/// `offset + 4 <= dst.len()` and the host supports AVX2. The exclusive
/// reference to `dst` carries pointer validity.
#[inline(always)]
unsafe fn store256(dst: &mut [u64], offset: usize, v: __m256i) {
    _mm256_storeu_si256(dst.as_mut_ptr().add(offset) as *mut __m256i, v)
}

/// Apply F_7 add over packed word streams via AVX2.
///
/// Each AVX2 lane covers 4 u64 words (= 64 F_7 elements). All three slices
/// (`a`, `b`, `out`) must have the same length `n` where `n % 4 == 0`. Empty
/// input is allowed (no-op).
///
/// # Safety
///
/// AVX2 must be available at runtime. All three slices share the same length
/// divisible by 4. Behaviour is undefined otherwise.
#[inline]
#[target_feature(enable = "avx2")]
pub unsafe fn run_add7_batch(a: &[u64], b: &[u64], out: &mut [u64]) {
    // SAFETY: AVX2 + bounds + multiple-of-4 are the caller's preconditions.
    debug_assert_eq!(a.len() % 4, 0);
    debug_assert_eq!(a.len(), b.len());
    debug_assert_eq!(a.len(), out.len());
    let n = a.len();
    let mut i = 0usize;
    while i < n {
        let va = load256(a, i);
        let vb = load256(b, i);
        let vr = nibble_bytes::<ADD>(va, vb);
        store256(out, i, vr);
        i += 4;
    }
}

/// Apply F_7 sub over packed word streams via AVX2.
///
/// See [`run_add7_batch`] for the slice-shape contract.
///
/// # Safety
///
/// AVX2 must be available at runtime. All three slices share the same length
/// divisible by 4.
#[inline]
#[target_feature(enable = "avx2")]
pub unsafe fn run_sub7_batch(a: &[u64], b: &[u64], out: &mut [u64]) {
    // SAFETY: AVX2 + bounds + multiple-of-4 are the caller's preconditions.
    debug_assert_eq!(a.len() % 4, 0);
    debug_assert_eq!(a.len(), b.len());
    debug_assert_eq!(a.len(), out.len());
    let n = a.len();
    let mut i = 0usize;
    while i < n {
        let va = load256(a, i);
        let vb = load256(b, i);
        let vr = nibble_bytes::<SUB>(va, vb);
        store256(out, i, vr);
        i += 4;
    }
}

/// Apply F_7 mul over packed word streams via AVX2.
///
/// See [`run_add7_batch`] for the slice-shape contract.
///
/// # Safety
///
/// AVX2 must be available at runtime. All three slices share the same length
/// divisible by 4.
#[inline]
#[target_feature(enable = "avx2")]
pub unsafe fn run_mul7_batch(a: &[u64], b: &[u64], out: &mut [u64]) {
    // SAFETY: AVX2 + bounds + multiple-of-4 are the caller's preconditions.
    debug_assert_eq!(a.len() % 4, 0);
    debug_assert_eq!(a.len(), b.len());
    debug_assert_eq!(a.len(), out.len());
    let n = a.len();
    let mut i = 0usize;
    while i < n {
        let va = load256(a, i);
        let vb = load256(b, i);
        let vr = nibble_bytes::<MUL>(va, vb);
        store256(out, i, vr);
        i += 4;
    }
}

/// Apply F_7 neg over packed word streams via AVX2.
///
/// # Safety
///
/// AVX2 must be available at runtime. Both slices share the same length
/// divisible by 4.
#[inline]
#[target_feature(enable = "avx2")]
pub unsafe fn run_neg7_batch(a: &[u64], out: &mut [u64]) {
    // SAFETY: AVX2 + bounds + multiple-of-4 are the caller's preconditions.
    debug_assert_eq!(a.len() % 4, 0);
    debug_assert_eq!(a.len(), out.len());
    let n = a.len();
    let mut i = 0usize;
    while i < n {
        let va = load256(a, i);
        let vr = nibble_bytes::<SUB>(_mm256_setzero_si256(), va);
        store256(out, i, vr);
        i += 4;
    }
}

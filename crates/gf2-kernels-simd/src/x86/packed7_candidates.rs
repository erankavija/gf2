//! AVX2 candidates for the packed F_7 kernel comparison (@/issue/bb64ee0e).

#[cfg(target_arch = "x86")]
use core::arch::x86::*;
#[cfg(target_arch = "x86_64")]
use core::arch::x86_64::*;

use crate::bipedal::packed7::{has_avx2_f7, F7AvxFns, ADD7_LUT, MUL7_LUT, SUB7_LUT};
use crate::entry_check::assert_packed_lengths;

const ADD: u8 = 0;
const SUB: u8 = 1;
const MUL: u8 = 2;
const NEG: u8 = 3;

/// Detects the register-shuffle candidate for packed F_7 on AVX2 hosts.
/// Its kernels require equal slice lengths divisible by four and panic otherwise.
pub fn detect_avx2_f7_nibble() -> Option<F7AvxFns> {
    detect::<false>()
}

/// Detects the byte-pair table gather candidate for packed F_7 on AVX2 hosts.
/// Its kernels require equal slice lengths divisible by four and panic otherwise.
pub fn detect_avx2_f7_gather() -> Option<F7AvxFns> {
    detect::<true>()
}

fn detect<const GATHER: bool>() -> Option<F7AvxFns> {
    has_avx2_f7().then_some(F7AvxFns {
        add_fn: checked::<GATHER, ADD>,
        sub_fn: checked::<GATHER, SUB>,
        mul_fn: checked::<GATHER, MUL>,
        neg_fn: |a, out| checked::<GATHER, NEG>(a, a, out),
    })
}

fn checked<const GATHER: bool, const OP: u8>(a: &[u64], b: &[u64], out: &mut [u64]) {
    assert_packed_lengths("F_7 candidate kernel", [a.len(), b.len(), out.len()]);
    // SAFETY: only detect returns these function pointers, after checking AVX2.
    // The shape assertion establishes four readable/writable words per step.
    unsafe { run::<GATHER, OP>(a, b, out) }
}

/// # Safety
///
/// The host must support AVX2 and the slices must share a length divisible by four.
#[target_feature(enable = "avx2")]
unsafe fn run<const GATHER: bool, const OP: u8>(a: &[u64], b: &[u64], out: &mut [u64]) {
    for i in (0..out.len()).step_by(4) {
        let left = if OP == NEG {
            _mm256_setzero_si256()
        } else {
            _mm256_loadu_si256(a.as_ptr().add(i).cast())
        };
        let right = _mm256_loadu_si256(b.as_ptr().add(i).cast());
        let result = if GATHER {
            let table = match OP {
                ADD => &ADD7_LUT,
                MUL => &MUL7_LUT,
                _ => &SUB7_LUT,
            };
            let lo = _mm256_or_si256(
                gather_byte::<0>(left, right, table),
                gather_byte::<8>(left, right, table),
            );
            let hi = _mm256_or_si256(
                gather_byte::<16>(left, right, table),
                gather_byte::<24>(left, right, table),
            );
            _mm256_or_si256(lo, hi)
        } else {
            nibble_bytes::<OP>(left, right)
        };
        _mm256_storeu_si256(out.as_mut_ptr().add(i).cast(), result);
    }
}

/// Each of the eight dwords contributes the byte at SHIFT to a vector lookup.
///
/// # Safety
///
/// The host must support AVX2.
#[target_feature(enable = "avx2")]
fn gather_byte<const SHIFT: i32>(a: __m256i, b: __m256i, lut: &[u8; 65536]) -> __m256i {
    let mask = _mm256_set1_epi32(255);
    let lo = _mm256_and_si256(_mm256_srli_epi32::<SHIFT>(a), mask);
    let hi = _mm256_and_si256(_mm256_srli_epi32::<SHIFT>(b), mask);
    let key = _mm256_or_si256(lo, _mm256_slli_epi32::<8>(hi));
    let index = _mm256_srli_epi32::<2>(key);
    // SAFETY: the base pointer retains the table's provenance. The unaligned
    // dword reads start at 4*(key/4) <= 65532 and end within this same table.
    let word = unsafe { _mm256_i32gather_epi32::<4>(lut.as_ptr().cast(), index) };
    let shift = _mm256_slli_epi32::<3>(_mm256_and_si256(key, _mm256_set1_epi32(3)));
    let byte = _mm256_and_si256(_mm256_srlv_epi32(word, shift), mask);
    _mm256_slli_epi32::<SHIFT>(byte)
}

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

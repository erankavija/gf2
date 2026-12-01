//! The default AVX2 F7 kernel implements the same packed-byte contract as the scalar tables.
#![cfg(all(
    feature = "test-support",
    any(target_arch = "x86", target_arch = "x86_64")
))]

use gf2_kernels_simd::bipedal::packed7::{
    detect_avx2_f7, scalar_add7_batch, scalar_mul7_batch, scalar_neg7_batch, scalar_sub7_batch,
    F7AvxFns, F7BinaryKernelFn,
};
use gf2_kernels_simd::contract::require_detected;

fn compare(a: &[u64], b: &[u64], fns: &F7AvxFns) {
    const GUARD: u64 = 0x8d9f_ea7c_5b0d_1632;
    let n = a.len();
    let mut expected = vec![GUARD; n + 2];
    let mut actual = expected.clone();
    for (op, scalar, candidate) in [
        ("add", scalar_add7_batch as F7BinaryKernelFn, fns.add_fn),
        ("sub", scalar_sub7_batch, fns.sub_fn),
        ("mul", scalar_mul7_batch, fns.mul_fn),
    ] {
        scalar(a, b, &mut expected[1..=n]);
        actual.fill(GUARD);
        candidate(a, b, &mut actual[1..=n]);
        assert_eq!(actual, expected, "{op}, {n} words");
    }
    scalar_neg7_batch(a, &mut expected[1..=n]);
    actual.fill(GUARD);
    (fns.neg_fn)(a, &mut actual[1..=n]);
    assert_eq!(actual, expected, "neg, {n} words");
}

#[test]
fn all_raw_byte_pairs_match_scalar_tables() {
    // The odd multiplier permutes every key, varying both operand bytes
    // across adjacent lanes, words, and 128-bit halves of the register.
    let mut a = Vec::new();
    let mut b = Vec::new();
    for word in 0..8192 {
        let keys: [u16; 8] =
            std::array::from_fn(|byte| ((8 * word + byte) as u16).wrapping_mul(0x9e37));
        a.push(u64::from_le_bytes(keys.map(|key| key as u8)));
        b.push(u64::from_le_bytes(keys.map(|key| (key >> 8) as u8)));
    }
    compare(&a, &b, &require_detected("avx2", detect_avx2_f7()));
}

#[test]
fn seams_and_partial_last_words_preserve_output_guards() {
    let fns = require_detected("avx2", detect_avx2_f7());
    compare(&[], &[], &fns);
    for n in [4, 8] {
        let mut a = vec![0u64; n];
        let mut b = a.clone();
        for i in 0..n * 16 {
            a[i / 16] |= (i as u64 % 7) << (4 * (i % 16));
            b[i / 16] |= ((i / 7 + 3 * i) as u64 % 7) << (4 * (i % 16));
        }
        // Put the final LUT key immediately on either side of a 128-bit
        // seam with valid, distinguishable neighbors in every other lane.
        for byte in [15, 16] {
            let mut x = a.clone();
            let mut y = b.clone();
            x[byte / 8] |= 0xff << (8 * (byte % 8));
            y[byte / 8] |= 0xff << (8 * (byte % 8));
            compare(&x, &y, &fns);
        }
        compare(&a, &b, &fns);
        for slots in [1, 5, 15] {
            let mut x = a.clone();
            let mut y = b.clone();
            let mask = (1u64 << (4 * slots)) - 1;
            x[n - 1] &= mask;
            y[n - 1] &= mask;
            compare(&x, &y, &fns);
        }
    }
}

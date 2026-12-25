//! The `Packed5` SIMD kernels match the scalar packed operations.

use gf2_algebra::packed::{Packed5, PackedField};
use gf2_core::gfp::Fp;
use gf2_kernels_simd::bipedal::packed5::*;
use proptest::prelude::*;

/// Build a `Packed5` from a word-triple `(b0, b1, b2)`.
fn packed5_from_words(b0: u64, b1: u64, b2: u64) -> Packed5 {
    let mut p = Packed5::zero();
    for i in 0..64usize {
        let val = ((b0 >> i) & 1) | (((b1 >> i) & 1) << 1) | (((b2 >> i) & 1) << 2);
        p = p.with_lane(i, Fp::<5>::new(val));
    }
    p
}

/// Strategy producing one canonical word-triple.
fn word_triple_strategy() -> impl Strategy<Value = (u64, u64, u64)> {
    prop::collection::vec(0u64..5u64, 64).prop_map(|vals| {
        let mut b0 = 0u64;
        let mut b1 = 0u64;
        let mut b2 = 0u64;
        for (i, &v) in vals.iter().enumerate() {
            if (v & 1) != 0 {
                b0 |= 1u64 << i;
            }
            if (v & 2) != 0 {
                b1 |= 1u64 << i;
            }
            if (v & 4) != 0 {
                b2 |= 1u64 << i;
            }
        }
        (b0, b1, b2)
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(1000))]

    #[test]
    fn test_add5_word_vs_packed5(
        (b0a, b1a, b2a) in word_triple_strategy(),
        (b0b, b1b, b2b) in word_triple_strategy(),
    ) {
        let pa = packed5_from_words(b0a, b1a, b2a);
        let pb = packed5_from_words(b0b, b1b, b2b);
        let expected = pa.add(pb);
        let (mut c0, mut c1, mut c2) = ([0], [0], [0]);
        scalar_add5_batch(&[b0a], &[b1a], &[b2a], &[b0b], &[b1b], &[b2b], &mut c0, &mut c1, &mut c2);
        let (ex_b0, ex_b1, ex_b2) = expected.to_raw();
        prop_assert_eq!(c0[0], ex_b0, "add5 b0 mismatch");
        prop_assert_eq!(c1[0], ex_b1, "add5 b1 mismatch");
        prop_assert_eq!(c2[0], ex_b2, "add5 b2 mismatch");
    }

    #[test]
    fn test_sub5_word_vs_packed5(
        (b0a, b1a, b2a) in word_triple_strategy(),
        (b0b, b1b, b2b) in word_triple_strategy(),
    ) {
        let pa = packed5_from_words(b0a, b1a, b2a);
        let pb = packed5_from_words(b0b, b1b, b2b);
        let expected = pa.sub(pb);
        let (mut c0, mut c1, mut c2) = ([0], [0], [0]);
        scalar_sub5_batch(&[b0a], &[b1a], &[b2a], &[b0b], &[b1b], &[b2b], &mut c0, &mut c1, &mut c2);
        let (ex_b0, ex_b1, ex_b2) = expected.to_raw();
        prop_assert_eq!(c0[0], ex_b0, "sub5 b0 mismatch");
        prop_assert_eq!(c1[0], ex_b1, "sub5 b1 mismatch");
        prop_assert_eq!(c2[0], ex_b2, "sub5 b2 mismatch");
    }

    #[test]
    fn test_mul5_word_vs_packed5(
        (b0a, b1a, b2a) in word_triple_strategy(),
        (b0b, b1b, b2b) in word_triple_strategy(),
    ) {
        let pa = packed5_from_words(b0a, b1a, b2a);
        let pb = packed5_from_words(b0b, b1b, b2b);
        let expected = pa.mul(pb);
        let (mut c0, mut c1, mut c2) = ([0], [0], [0]);
        scalar_mul5_batch(&[b0a], &[b1a], &[b2a], &[b0b], &[b1b], &[b2b], &mut c0, &mut c1, &mut c2);
        let (ex_b0, ex_b1, ex_b2) = expected.to_raw();
        prop_assert_eq!(c0[0], ex_b0, "mul5 b0 mismatch");
        prop_assert_eq!(c1[0], ex_b1, "mul5 b1 mismatch");
        prop_assert_eq!(c2[0], ex_b2, "mul5 b2 mismatch");
    }

    #[test]
    fn test_neg5_word_vs_packed5(
        (b0, b1, b2) in word_triple_strategy(),
    ) {
        let pa = packed5_from_words(b0, b1, b2);
        let expected = pa.neg();
        let (mut c0, mut c1, mut c2) = ([0], [0], [0]);
        scalar_neg5_batch(&[b0], &[b1], &[b2], &mut c0, &mut c1, &mut c2);
        let (ex_b0, ex_b1, ex_b2) = expected.to_raw();
        prop_assert_eq!(c0[0], ex_b0, "neg5 b0 mismatch");
        prop_assert_eq!(c1[0], ex_b1, "neg5 b1 mismatch");
        prop_assert_eq!(c2[0], ex_b2, "neg5 b2 mismatch");
    }
}

//! The `Packed7` SIMD kernels match the scalar packed operations.

use gf2_algebra::packed::{Packed7, PackedField};
use gf2_core::gfp::Fp;
use gf2_kernels_simd::bipedal::packed7::*;
use proptest::prelude::*;

fn packed7_from_word(w: u64) -> Packed7 {
    let mut p = Packed7::zero();
    for i in 0..16 {
        let v = (w >> (4 * i)) & 0xf;
        p = p.with_lane(i, Fp::<7>::new(v));
    }
    p
}

fn word_from_packed7(p: Packed7) -> u64 {
    let mut w = 0u64;
    for i in 0..16 {
        w |= p.lane(i).value() << (4 * i);
    }
    w
}

fn f7_word_strategy() -> impl Strategy<Value = u64> {
    prop::collection::vec(0u64..7u64, 16).prop_map(|vals| {
        let mut w = 0u64;
        for (i, &v) in vals.iter().enumerate() {
            w |= v << (4 * i);
        }
        w
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(1000))]

    #[test]
    fn test_add7_word_vs_packed7(a in f7_word_strategy(), b in f7_word_strategy()) {
        let pa = packed7_from_word(a);
        let pb = packed7_from_word(b);
        let expected = word_from_packed7(pa.add(pb));
        let mut got = [0];
        scalar_add7_batch(&[a], &[b], &mut got);
        prop_assert_eq!(got[0], expected, "add7 word mismatch");
    }

    #[test]
    fn test_sub7_word_vs_packed7(a in f7_word_strategy(), b in f7_word_strategy()) {
        let pa = packed7_from_word(a);
        let pb = packed7_from_word(b);
        let expected = word_from_packed7(pa.sub(pb));
        let mut got = [0];
        scalar_sub7_batch(&[a], &[b], &mut got);
        prop_assert_eq!(got[0], expected, "sub7 word mismatch");
    }

    #[test]
    fn test_mul7_word_vs_packed7(a in f7_word_strategy(), b in f7_word_strategy()) {
        let pa = packed7_from_word(a);
        let pb = packed7_from_word(b);
        let expected = word_from_packed7(pa.mul(pb));
        let mut got = [0];
        scalar_mul7_batch(&[a], &[b], &mut got);
        prop_assert_eq!(got[0], expected, "mul7 word mismatch");
    }

    #[test]
    fn test_neg7_word_vs_packed7(a in f7_word_strategy()) {
        let pa = packed7_from_word(a);
        let expected = word_from_packed7(pa.neg());
        let mut got = [0];
        scalar_neg7_batch(&[a], &mut got);
        prop_assert_eq!(got[0], expected, "neg7 word mismatch");
    }
}

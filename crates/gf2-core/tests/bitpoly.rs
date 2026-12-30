//! Packed arithmetic against coefficient-wise GF(2)[x].

use gf2_core::field::FieldPoly;
use gf2_core::gf2m::wide::{clmul_slice_overwrite, last_clmul_wide_lane, WideProductLane};
use gf2_core::gfp::Fp;
use gf2_core::rng::splitmix64;
use gf2_core::{BitPoly, BitPolyThresholds, BitVec};

type Poly = FieldPoly<Fp<2>>;

fn sample(len: usize, seed: &mut u64) -> BitPoly {
    let words = (0..len.div_ceil(64)).map(|_| splitmix64(seed)).collect();
    let mut bits = BitVec::from_words(words, len);
    if len != 0 {
        bits.set(len - 1, true);
    }
    BitPoly::from(&bits)
}

fn field_xgcd(a: &Poly, b: &Poly) -> (Poly, Poly, Poly) {
    let zero = Poly::new(vec![]);
    let one = Poly::new(vec![Fp::new(1)]);
    let (mut a, mut b) = (a.clone(), b.clone());
    let (mut s, mut t) = (one.clone(), zero.clone());
    let (mut u, mut v) = (zero, one);
    while !b.is_zero() {
        let (q, r) = a.div_rem(&b);
        (a, b) = (b, r);
        let next_s = &s + &(&q * &u);
        let next_t = &t + &(&q * &v);
        (s, u) = (u, next_s);
        (t, v) = (v, next_t);
    }
    (a, s, t)
}

#[test]
fn seeded_field_conformance() {
    let mut seed = 0x19b3870c;
    let x1 = Poly::new(vec![Fp::new(1); 2]);
    for len in [0, 1, 2, 64, 65, 66, 131, 259] {
        let a = sample(len, &mut seed);
        let f = Poly::from(&a);
        assert_eq!(a.degree(), len.checked_sub(1));
        assert_eq!(a.is_zero(), len == 0);
        assert_eq!(a, BitPoly::from(&f));
        let shifted = (0..f.len()).rev().fold(Poly::new(vec![]), |acc, i| {
            &(&acc * &x1) + &Poly::constant(f.coeff(i))
        });
        assert_eq!(Poly::from(&a.translate_one()), shifted);
        for size in [0, 1, 2, 64, 65, 66, 129] {
            let b = sample(size, &mut seed);
            let g = Poly::from(&b);
            assert_eq!(Poly::from(&(&a + &b)), &f + &g);
            assert_eq!(Poly::from(&(&a * &b)), &f * &g);
            if !b.is_zero() {
                let (q, r) = a.div_rem(&b);
                assert_eq!((Poly::from(&q), Poly::from(&r)), f.div_rem(&g));
            }
            assert_eq!(Poly::from(&a.gcd(&b)), f.gcd(&g));
            let (d, s, t) = a.extended_gcd(&b);
            assert_eq!(
                (Poly::from(&d), Poly::from(&s), Poly::from(&t)),
                field_xgcd(&f, &g)
            );
        }
    }
}

#[test]
fn packed_conversions_preserve_padding_and_value() {
    for len in [0, 1, 63, 64, 65, 193] {
        for low in [0, 1, u64::MAX] {
            let bits = BitVec::from_words(vec![low, 0, 0, 0], len);
            let p = BitPoly::from(&bits);
            assert_eq!(BitVec::from(&p), bits);
            assert_eq!(
                Poly::from(&p),
                Poly::new((0..len).map(|i| Fp::new(bits.get(i) as u64)).collect())
            );
            let mut words = bits.words().to_vec();
            words.extend([0, 0]);
            assert_eq!(p, BitPoly::from_words(words));
            assert_ne!(p.words().last(), Some(&0));
        }
    }
}

#[test]
fn exponents_pack_and_cancel() {
    let poly = BitPoly::from_exponents(&[193, 65, 1, 129, 64, 0, 193, 63, 129]);
    assert_eq!(poly.words(), &[(1 << 63) | 3, 3]);
    assert_eq!(poly.degree(), Some(65));
    assert_eq!(BitVec::from(&poly).len(), 66);
    assert_eq!(BitPoly::from_exponents(&[]), BitPoly::zero());
    assert_eq!(BitPoly::from_exponents(&[64, 64]), BitPoly::zero());
}

#[test]
fn modular_arithmetic_matches_product_and_division() {
    let mut seed = 0xda30ba0f;
    for len in [0, 1, 2, 64, 65, 66, 131, 259] {
        let a = sample(len, &mut seed);
        let b = sample(259 - len, &mut seed);
        for size in [1, 2, 64, 65, 66, 131, 259] {
            let modulus = sample(size, &mut seed);
            assert_eq!(a.mul_mod(&b, &modulus), a.mul(&b).div_rem(&modulus).1);
            assert_eq!(a.square_mod(&modulus), a.mul(&a).div_rem(&modulus).1);

            let mut expected = BitPoly::one().div_rem(&modulus).1;
            for exponent in 0..=9 {
                assert_eq!(a.pow_mod(exponent, &modulus), expected);
                expected = expected.mul(&a).div_rem(&modulus).1;
            }
        }
    }
}

#[test]
fn modular_power_uses_full_u128_exponent() {
    let x = BitPoly::from_exponents(&[1]);
    let modulus = BitPoly::from_exponents(&[3, 0]);
    assert_eq!(x.pow_mod(1 << 127, &modulus), BitPoly::from_exponents(&[2]));
    assert_eq!(x.pow_mod(u128::MAX, &modulus), BitPoly::one());
}

#[test]
#[should_panic(expected = "division by zero polynomial")]
fn modular_product_by_zero_panics() {
    BitPoly::zero().mul_mod(&BitPoly::one(), &BitPoly::zero());
}

#[test]
#[should_panic(expected = "division by zero polynomial")]
fn modular_square_by_zero_panics() {
    BitPoly::zero().square_mod(&BitPoly::zero());
}

#[test]
#[should_panic(expected = "division by zero polynomial")]
fn modular_power_by_zero_panics_even_at_exponent_zero() {
    BitPoly::zero().pow_mod(0, &BitPoly::zero());
}

#[test]
fn product_matches_field_and_dispatched_lane() {
    let mut seed = 321;
    let a = sample(572, &mut seed);
    let b = sample(311, &mut seed);
    let expected = &Poly::from(&a) * &Poly::from(&b);
    // Every rectangular block enters dispatch at the shorter width.
    let width = b.words().len();
    clmul_slice_overwrite(&a.words()[..width], b.words(), &mut vec![0; 2 * width]);
    let expected_lane = last_clmul_wide_lane();
    let product = &a * &b;
    assert_eq!(last_clmul_wide_lane(), expected_lane);
    assert_eq!(Poly::from(&product), expected);

    let product = gf2_core::reference::bitpoly_mul_portable(&a, &b);
    assert_eq!(last_clmul_wide_lane(), WideProductLane::Portable);
    assert_eq!(Poly::from(&product), expected);
}

#[test]
#[should_panic(expected = "division by zero polynomial")]
fn division_by_zero_panics() {
    BitPoly::zero().div_rem(&BitPoly::zero());
}

#[test]
fn thresholds_match_schoolbook() {
    let defaults = BitPolyThresholds::default();
    let school = BitPolyThresholds {
        division_words: usize::MAX,
        gcd_words: usize::MAX,
    };
    let recurse = BitPolyThresholds {
        division_words: 0,
        gcd_words: 0,
    };
    let mut seed = 0xabcd;
    for width in [defaults.division_words, defaults.gcd_words, 3] {
        for len in [64 * width - 1, 64 * width, 64 * width + 1] {
            let factor = sample(8, &mut seed);
            // Both the dividend quotient and the larger gcd operand straddle
            // the cutoff at exactly len bits. The gcd has a nonconstant factor.
            let a = &sample(len - 7, &mut seed) * &factor;
            let b = &sample(len - 29, &mut seed) * &factor;
            let quotient = sample(len, &mut seed);
            let dividend = &quotient * &a + &factor;
            let expected = dividend.div_rem_with(&a, school);
            assert_eq!(expected, (quotient, factor));
            let bezout = a.extended_gcd_with(&b, school);
            assert_eq!(&(&bezout.1 * &a) + &(&bezout.2 * &b), bezout.0);
            for limits in [defaults, recurse] {
                assert_eq!(dividend.div_rem_with(&a, limits), expected);
                assert_eq!(a.gcd_with(&b, limits), bezout.0);
                assert_eq!(a.extended_gcd_with(&b, limits), bezout);
            }
        }
    }
}

#[test]
fn newton_keeps_zero_low_quotient_words() {
    // Reversing at the normalized inverse-product length would lose x^128.
    let q = BitPoly::from_words(vec![0, 0, 1]);
    let b = BitPoly::from_words(vec![0, u64::MAX, 1]);
    let a = &q * &b;
    let limits = BitPolyThresholds {
        division_words: 0,
        gcd_words: 0,
    };
    assert_eq!(a.div_rem_with(&b, limits), (q, BitPoly::zero()));
    assert_eq!(
        b.extended_gcd_with(&a, limits),
        (b.clone(), BitPoly::one(), BitPoly::zero())
    );
}

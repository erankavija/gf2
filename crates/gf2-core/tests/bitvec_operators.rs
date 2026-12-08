//! `BitVec` logical operators `^=`, `&=`, `|=` and their named forms, and `not_into`,
//! against a bit-serial reference at word-boundary lengths.

use gf2_core::BitVec;

const LENGTHS: [usize; 5] = [0, 1, 63, 64, 65];

/// A length-`len` vector whose bit `i` follows `pattern(i)`.
fn pattern(len: usize, f: impl Fn(usize) -> bool) -> BitVec {
    let mut v = BitVec::zeros(len);
    for i in 0..len {
        v.set(i, f(i));
    }
    v
}

/// Bit 64 is set in the first operand and clear in the second, so at length 65
/// AND changes the second word of `a op= b` and OR and XOR change it of `b op= a`.
fn operands(len: usize) -> (BitVec, BitVec) {
    (
        pattern(len, |i| (i * 7 + 3) % 5 < 2),
        pattern(len, |i| i != 64 && (i * 11 + 1) % 3 == 0),
    )
}

/// Asserts bit `i` of `v` is `expected(i)` and the padding past `len` is zero.
fn assert_bits(v: &BitVec, len: usize, expected: impl Fn(usize) -> bool) {
    assert_eq!(v.len(), len);
    for i in 0..len {
        assert_eq!(v.get(i), expected(i), "bit {i} of {len}");
    }
    assert_eq!(v.words().len(), len.div_ceil(64));
    if !len.is_multiple_of(64) {
        let last = *v.words().last().unwrap();
        assert_eq!(last >> (len % 64), 0, "tail padding of {len}");
    }
}

#[test]
fn xor_assign_matches_bitwise_reference() {
    for len in LENGTHS {
        let (x, y) = operands(len);
        for (mut a, b) in [(x.clone(), y.clone()), (y, x)] {
            let reference = a.clone();
            a ^= &b;
            assert_bits(&a, len, |i| reference.get(i) ^ b.get(i));
            let mut named = reference.clone();
            named.xor_into(&b);
            assert_eq!(named, a);
        }
    }
}

#[test]
fn and_assign_matches_bitwise_reference() {
    for len in LENGTHS {
        let (x, y) = operands(len);
        for (mut a, b) in [(x.clone(), y.clone()), (y, x)] {
            let reference = a.clone();
            a &= &b;
            assert_bits(&a, len, |i| reference.get(i) & b.get(i));
            let mut named = reference.clone();
            named.and_into(&b);
            assert_eq!(named, a);
        }
    }
}

#[test]
fn or_assign_matches_bitwise_reference() {
    for len in LENGTHS {
        let (x, y) = operands(len);
        for (mut a, b) in [(x.clone(), y.clone()), (y, x)] {
            let reference = a.clone();
            a |= &b;
            assert_bits(&a, len, |i| reference.get(i) | b.get(i));
            let mut named = reference.clone();
            named.or_into(&b);
            assert_eq!(named, a);
        }
    }
}

#[test]
fn not_into_complements_and_keeps_tail_zero() {
    for len in LENGTHS {
        let (a, _) = operands(len);
        let reference = a.clone();
        let mut v = a;
        v.not_into();
        assert_bits(&v, len, |i| !reference.get(i));
        assert_eq!(v.count_ones(), len - reference.count_ones());
        v.not_into();
        assert_eq!(v, reference);
    }
}

#[test]
fn not_into_of_zeros_is_ones() {
    for len in LENGTHS {
        let mut v = BitVec::zeros(len);
        v.not_into();
        assert_eq!(v, BitVec::ones(len));
        assert_bits(&v, len, |_| true);
    }
}

#[test]
#[should_panic(expected = "BitVec lengths must match")]
fn xor_assign_panics_on_length_mismatch() {
    let mut a = BitVec::zeros(64);
    a ^= &BitVec::zeros(65);
}

#[test]
#[should_panic(expected = "BitVec lengths must match")]
fn and_assign_panics_on_length_mismatch() {
    let mut a = BitVec::zeros(1);
    a &= &BitVec::zeros(0);
}

#[test]
#[should_panic(expected = "BitVec lengths must match")]
fn or_assign_panics_on_length_mismatch() {
    let mut a = BitVec::zeros(63);
    a |= &BitVec::zeros(64);
}

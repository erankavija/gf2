use std::fmt::Debug;

use proptest::prelude::*;

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
pub(crate) const BYTE_LANE_BOUNDARY_PRIMES: [u8; 6] = [3, 5, 7, 17, 241, 251];

/// Newton iteration doubles the precision of the inverse of the odd modulus.
pub(super) fn montgomery_neg_inv(p: u64) -> u64 {
    let mut inv = 1u64;
    for _ in 0..6 {
        inv = inv.wrapping_mul(2u64.wrapping_sub(p.wrapping_mul(inv)));
    }
    inv.wrapping_neg()
}

type BatchOp<'a, T> = &'a dyn Fn(&[T], &[T], &mut [T]);

fn apply<T: Copy + Default>(op: BatchOp<'_, T>, a: &[T], b: &[T]) -> Vec<T> {
    let mut out = vec![T::default(); a.len()];
    op(a, b, &mut out);
    out
}

/// `unit` is 1 in canonical storage and 2^64 mod p in Montgomery storage.
/// The oracle evaluates in canonical residues, then encodes the result.
pub(super) fn check_field<T>(
    p: u64,
    unit: u64,
    lanes: usize,
    add: BatchOp<'_, T>,
    sub: BatchOp<'_, T>,
    mul: BatchOp<'_, T>,
) where
    T: Copy + Debug + Default + Eq + TryFrom<u64>,
    T::Error: Debug,
{
    let modulus = u128::from(p);
    let encode = |x: u128| {
        let residue = x % modulus * u128::from(unit) % modulus;
        T::try_from(residue as u64).unwrap()
    };
    let element = prop_oneof![1 => Just(0), 1 => Just(1), 1 => Just(p - 1), 4 => 0..p];
    let triple = (element.clone(), element.clone(), element);
    let check = |input: Vec<(u64, u64, u64)>| {
        let mut a = Vec::new();
        let mut b = Vec::new();
        let mut c = Vec::new();
        let mut sums = Vec::new();
        let mut diffs = Vec::new();
        let mut products = Vec::new();
        for (x, y, z) in input {
            let (x, y, z) = (u128::from(x), u128::from(y), u128::from(z));
            a.push(encode(x));
            b.push(encode(y));
            c.push(encode(z));
            sums.push(encode(x + y));
            diffs.push(encode(x + modulus - y));
            products.push(encode(x * y));
        }
        let add = |x: &[T], y: &[T]| apply(add, x, y);
        let sub = |x: &[T], y: &[T]| apply(sub, x, y);
        let mul = |x: &[T], y: &[T]| apply(mul, x, y);
        let sum = add(&a, &b);
        let product = mul(&a, &b);
        prop_assert_eq!(&sum, &sums);
        prop_assert_eq!(sub(&a, &b), diffs);
        prop_assert_eq!(&product, &products);
        prop_assert_eq!(add(&b, &a), sum.clone());
        prop_assert_eq!(mul(&b, &a), product.clone());
        prop_assert_eq!(add(&sum, &c), add(&a, &add(&b, &c)));
        prop_assert_eq!(mul(&product, &c), mul(&a, &mul(&b, &c)));
        prop_assert_eq!(mul(&a, &add(&b, &c)), add(&product, &mul(&a, &c)));

        let zeros = vec![encode(0); a.len()];
        let ones = vec![encode(1); a.len()];
        prop_assert_eq!(add(&a, &zeros), a.clone());
        prop_assert_eq!(mul(&a, &ones), a.clone());
        prop_assert_eq!(add(&a, &sub(&zeros, &a)), zeros.clone());
        prop_assert_eq!(mul(&a, &zeros), zeros);

        // For every nonzero lane, a^(p-2) is its multiplicative inverse.
        let mut power = a.clone();
        let mut inverse = ones;
        let mut exponent = p - 2;
        while exponent != 0 {
            if exponent & 1 != 0 {
                inverse = mul(&inverse, &power);
            }
            power = mul(&power, &power);
            exponent >>= 1;
        }
        let expected: Vec<_> = a
            .iter()
            .map(|&x| encode(u128::from(x != encode(0))))
            .collect();
        prop_assert_eq!(mul(&a, &inverse), expected);
        Ok(())
    };

    let mut lengths = vec![0, 1, 1024];
    for boundary in [lanes, 2 * lanes, 64, 128, 256] {
        lengths.extend([boundary - 1, boundary, boundary + 1]);
    }
    lengths.sort_unstable();
    lengths.dedup();
    let fixed = lengths.into_iter().map(|len| (len..=len, 1));
    for (lengths, cases) in fixed.chain(std::iter::once((0..=4 * lanes + 1, 64))) {
        let triples = prop::collection::vec(triple.clone(), lengths);
        proptest!(ProptestConfig::with_cases(cases), |(input in triples)| { check(input)?; });
    }
}

//! Shared conformance suite for the wide carry-less product: the public
//! [`clmul_wide`] and [`clmul_wide_slice`] API, the capability dispatch and the
//! portable product of [`clmul_wide_portable`] are compared, over the complete
//! double-width output, against the independent shift-and-XOR oracle [`bitwise_product`].

#![cfg(feature = "test-support")]

use gf2_core::gf2m::wide::{
    clmul_slice, clmul_slice_overwrite, clmul_wide, clmul_wide_slice, clmul_wide_slice_portable,
    last_clmul_wide_lane, WideProductLane,
};
use gf2_core::gf2m::{Gf2mWide, Gf2mWideConfig, ScalarDispatch};
use gf2_core::reference::clmul_wide_portable;
use gf2_core::rng::splitmix64;

const RANDOM_PAIRS: usize = 48;

/// Independent oracle: the carry-less product of `a` and `b` as `2 * N` words,
/// by shift-and-XOR over the set bits of `b` (bit `i` lives at
/// `words[i >> 6] >> (i & 63) & 1`).
fn bitwise_product<const N: usize>(a: &[u64; N], b: &[u64; N]) -> Vec<u64> {
    let mut out = vec![0u64; 2 * N];
    for bit in 0..(64 * N) {
        if (b[bit >> 6] >> (bit & 63)) & 1 == 0 {
            continue;
        }
        let word_shift = bit >> 6;
        let bit_shift = bit & 63;
        for (index, operand) in a.iter().enumerate() {
            out[index + word_shift] ^= operand << bit_shift;
            if bit_shift != 0 {
                out[index + word_shift + 1] ^= operand >> (64 - bit_shift);
            }
        }
    }
    out
}

/// Operand pairs that stress carry propagation, lane tails and boundaries.
fn adversarial_pairs<const N: usize>() -> Vec<([u64; N], [u64; N])> {
    let zero = [0u64; N];
    let one = {
        let mut words = [0u64; N];
        words[0] = 1;
        words
    };
    let ones = [u64::MAX; N];
    let alternating = [0x5555_5555_5555_5555u64; N];
    let inverted = [0xAAAA_AAAA_AAAA_AAAAu64; N];
    let low_bits = {
        // The word-boundary bits 0, 1, 63, 64 and 65.
        let mut words = [0u64; N];
        words[0] = 0b11 | (1 << 63);
        if N > 1 {
            words[1] = 0b11;
        }
        words
    };
    let top_bit = {
        let mut words = [0u64; N];
        words[N - 1] = 1 << 63;
        words
    };
    let sparse = {
        let mut words = [0u64; N];
        for (index, word) in words.iter_mut().enumerate() {
            *word = 1u64 << ((index * 17) % 64);
        }
        words
    };
    vec![
        (zero, ones),
        (ones, zero),
        (one, ones),
        (ones, one),
        (ones, ones),
        (alternating, inverted),
        (inverted, alternating),
        (low_bits, low_bits),
        (top_bit, top_bit),
        (top_bit, ones),
        (sparse, ones),
        (sparse, sparse),
        (alternating, ones),
    ]
}

fn random_pairs<const N: usize>(seed: u64) -> Vec<([u64; N], [u64; N])> {
    let mut state = seed;
    (0..RANDOM_PAIRS)
        .map(|_| {
            let mut a = [0u64; N];
            let mut b = [0u64; N];
            for word in a.iter_mut().chain(b.iter_mut()) {
                *word = splitmix64(&mut state);
            }
            (a, b)
        })
        .collect()
}

fn pairs<const N: usize>(seed: u64) -> Vec<([u64; N], [u64; N])> {
    let mut all = adversarial_pairs::<N>();
    all.extend(random_pairs::<N>(seed));
    all
}

fn polynomial_degree(words: &[u64]) -> Option<usize> {
    let i = words.iter().rposition(|&word| word != 0)?;
    Some(64 * i + words[i].ilog2() as usize)
}

/// Asserts that both public entry points agree with the oracle at width `N`,
/// over the complete `M == 2 * N`-word output, and that the slice form's
/// XOR-accumulating contract holds on a dirty destination.
fn check_public_product<const N: usize, const M: usize>() {
    let check = |(a, b): ([u64; N], [u64; N])| {
        let expected = bitwise_product::<N>(&a, &b);

        let owned = clmul_wide::<N, M>(&a, &b);
        let mut portable = [0u64; M];
        clmul_wide_slice_portable(&a, &b, &mut portable);
        assert_eq!(owned, portable);
        assert_eq!(owned, clmul_wide::<N, M>(&b, &a));
        let degree = polynomial_degree(&a).zip(polynomial_degree(&b));
        assert_eq!(polynomial_degree(&owned), degree.map(|(a, b)| a + b));
        assert_eq!(
            owned.as_slice(),
            expected.as_slice(),
            "clmul_wide::<{N}, {M}> disagrees with the oracle for a={a:?}, b={b:?}"
        );

        let mut fresh = vec![0u64; M];
        clmul_wide_slice::<N>(&a, &b, &mut fresh);
        assert_eq!(
            fresh.as_slice(),
            expected.as_slice(),
            "clmul_wide_slice::<{N}> disagrees with the oracle for a={a:?}, b={b:?}"
        );

        // The slice form XOR-accumulates: a destination holding `prior` must
        // come back holding `prior ^ product`.
        let prior: Vec<u64> = (0..M)
            .map(|i| 0x0F0F_0F0F_0F0F_0F0Fu64 ^ i as u64)
            .collect();
        let mut dirty = prior.clone();
        clmul_wide_slice::<N>(&a, &b, &mut dirty);
        let accumulated: Vec<u64> = prior
            .iter()
            .zip(expected.iter())
            .map(|(p, e)| p ^ e)
            .collect();
        assert_eq!(
            dirty, accumulated,
            "clmul_wide_slice::<{N}> did not XOR-accumulate for a={a:?}, b={b:?}"
        );
    };
    for pair in adversarial_pairs::<N>() {
        check(pair);
    }
    let words = proptest::array::uniform(proptest::prelude::any::<u64>());
    let config = proptest::test_runner::Config::with_cases(RANDOM_PAIRS as u32);
    proptest::proptest!(config, |(pair in (words, words))| check(pair));
}

#[test]
fn two_word_writes_match_the_oracle_and_padded_reference() {
    let basis = |i: usize| {
        let mut words = [0; 2];
        words[i / 64] = 1u64 << (i % 64);
        words
    };
    let single_bits = (0..128).flat_map(|i| (0..128).map(move |j| (basis(i), basis(j))));
    for (a, b) in pairs::<2>(0x1C60_2857_0302).into_iter().chain(single_bits) {
        let product = bitwise_product(&a, &b);
        assert_eq!(product[3] >> 63, 0);
        for accumulate in [false, true] {
            let dirty = [1, 2, 3, u64::MAX];
            let expected: [u64; 4] =
                std::array::from_fn(|i| product[i] ^ if accumulate { dirty[i] } else { 0 });
            let mut reference = dirty;
            if accumulate {
                clmul_slice(&a, &b, &mut reference);
            } else {
                clmul_slice_overwrite(&a, &b, &mut reference);
            }
            assert_eq!(reference, expected);
            let mut fixed = dirty;
            clmul_wide_portable(&a, &b, &mut fixed, accumulate);
            assert_eq!(fixed, expected);
            let mut fixed = dirty;
            if accumulate {
                clmul_wide_slice(&a, &b, &mut fixed);
            } else {
                fixed = clmul_wide::<2, 4>(&a, &b);
            }
            assert_eq!(fixed, expected);
        }
    }
}

/// The lane a width is required to run on when the host has the capability
/// and the build enables it. Every kernel in the detected bundle shares a lane.
#[cfg(feature = "simd")]
fn expected_lane() -> WideProductLane {
    let Some(fns) = gf2_kernels_simd::gf2m_wide::detect() else {
        return WideProductLane::Portable;
    };
    WideProductLane::Kernel(fns.lane)
}

/// Without the `simd` feature no width dispatches, whatever the host detects.
#[cfg(not(feature = "simd"))]
fn expected_lane() -> WideProductLane {
    WideProductLane::Portable
}

/// Asserts that both public entry points run on the dispatched lane of width
/// `N`, and that [`clmul_wide_portable`] runs both write modes on the portable
/// lane without changing a single output word.
fn check_public_dispatch<const N: usize, const M: usize>(seed: u64) {
    let lane = expected_lane();
    eprintln!("dispatch-lane-witness N={N} lane={}", lane.name());
    let (a, b) = pairs::<N>(seed)[0];

    let dispatched_owned = clmul_wide::<N, M>(&a, &b);
    assert_eq!(
        last_clmul_wide_lane(),
        lane,
        "clmul_wide::<{N}, {M}> did not reach the capability dispatch"
    );
    let mut dispatched_slice = vec![0u64; M];
    clmul_wide_slice::<N>(&a, &b, &mut dispatched_slice);
    assert_eq!(
        last_clmul_wide_lane(),
        lane,
        "clmul_wide_slice::<{N}> did not reach the capability dispatch"
    );

    let mut portable_owned = vec![u64::MAX; M];
    clmul_wide_portable::<N>(&a, &b, &mut portable_owned, false);
    assert_eq!(
        last_clmul_wide_lane(),
        WideProductLane::Portable,
        "the portable overwrite at width {N} left its lane"
    );
    let mut portable_slice = vec![0u64; M];
    clmul_wide_portable::<N>(&a, &b, &mut portable_slice, true);
    assert_eq!(
        last_clmul_wide_lane(),
        WideProductLane::Portable,
        "the portable accumulation at width {N} left its lane"
    );

    assert_eq!(
        dispatched_owned.as_slice(),
        portable_owned.as_slice(),
        "clmul_wide::<{N}, {M}> lanes disagree"
    );
    assert_eq!(
        dispatched_slice, portable_slice,
        "clmul_wide_slice::<{N}> lanes disagree"
    );
}

/// Asserts that [`clmul_wide_portable`] produces the oracle's words at width
/// `N` for every operand pair, which is the coverage a host outside `clmul_wide_dispatch`'s dispatch predicate gets
/// from its own dispatch.
fn check_portable_fallback<const N: usize, const M: usize>(seed: u64) {
    for (a, b) in pairs::<N>(seed) {
        let expected = bitwise_product::<N>(&a, &b);
        let mut owned = vec![u64::MAX; M];
        clmul_wide_portable::<N>(&a, &b, &mut owned, false);
        assert_eq!(
            owned.as_slice(),
            expected.as_slice(),
            "the portable fallback of clmul_wide::<{N}, {M}> disagrees with the oracle"
        );
        assert_eq!(last_clmul_wide_lane(), WideProductLane::Portable);
        let mut slice = vec![0u64; M];
        clmul_wide_portable::<N>(&a, &b, &mut slice, true);
        assert_eq!(
            slice.as_slice(),
            expected.as_slice(),
            "the portable fallback of clmul_wide_slice::<{N}> disagrees with the oracle"
        );
    }
}

/// GF(2^256) with the `@/citation/Seroussi1998` Table 1 pentanomial for m = 256.
struct Gf2m256Config;

impl Gf2mWideConfig<4> for Gf2m256Config {
    const M: usize = 256;
    const MODULUS: [u64; 4] = [0x425, 0, 0, 0];
    const NAME: &'static str = "Gf2m256Config";
}

#[test]
fn public_product_matches_the_oracle_at_every_width() {
    #[cfg(feature = "simd")]
    let implementations = {
        let mut implementations = vec![(WideProductLane::Portable.name(), true)];
        let candidate = (expected_lane().name(), true);
        if !implementations.contains(&candidate) {
            implementations.push(candidate);
        }
        implementations
    };
    #[cfg(not(feature = "simd"))]
    let implementations = vec![(WideProductLane::Portable.name(), true)];
    gf2_kernels_simd::contract::require(&implementations);

    check_public_product::<1, 2>();
    check_public_product::<2, 4>();
    check_public_product::<3, 6>();
    check_public_product::<4, 8>();
    check_public_product::<5, 10>();
    check_public_product::<8, 16>();
    check_public_product::<9, 18>();
    check_public_product::<16, 32>();
}

#[test]
fn portable_fallback_matches_the_oracle_at_every_width() {
    check_portable_fallback::<1, 2>(0x1C60_2857_0101);
    check_portable_fallback::<2, 4>(0x1C60_2857_0102);
    check_portable_fallback::<4, 8>(0x1C60_2857_0104);
    check_portable_fallback::<9, 18>(0x1C60_2857_0109);
    check_portable_fallback::<16, 32>(0x1C60_2857_0110);
}

#[test]
fn public_product_reaches_capability_dispatch() {
    check_public_dispatch::<1, 2>(0x1C60_2857_0201);
    check_public_dispatch::<2, 4>(0x1C60_2857_0202);
    check_public_dispatch::<4, 8>(0x1C60_2857_0204);
    check_public_dispatch::<9, 18>(0x1C60_2857_0209);
    check_public_dispatch::<16, 32>(0x1C60_2857_0210);
}

/// `Gf2mWide` multiplication reaches the canonical dispatch for its product
/// and twice more inside Barrett reduction, so a configuration with the
/// scalar choice moves all three onto the portable lane and returns the same
/// field element.
#[test]
fn field_multiplication_shares_the_canonical_dispatch() {
    let a = Gf2mWide::<4, Gf2m256Config>::new([
        0xDEAD_BEEF_CAFE_BABE,
        0x0123_4567_89AB_CDEF,
        0xFEDC_BA98_7654_3210,
        0xAAAA_5555_AAAA_5555,
    ]);
    let b = Gf2mWide::<4, Gf2m256Config>::new([
        0x5555_AAAA_5555_AAAA,
        0x1122_3344_5566_7788,
        0xFFFF_FFFF_0000_0000,
        0x0F0F_F0F0_0F0F_F0F0,
    ]);

    let dispatched = a * b;
    assert_eq!(last_clmul_wide_lane(), expected_lane());

    let scalar = |x: Gf2mWide<4, Gf2m256Config>| {
        Gf2mWide::<4, ScalarDispatch<Gf2m256Config>>::new(*x.words())
    };
    let portable = scalar(a) * scalar(b);
    assert_eq!(last_clmul_wide_lane(), WideProductLane::Portable);

    assert_eq!(dispatched.words(), portable.words());
}

/// GF(2^63) with the trinomial x^63 + x + 1.
struct Gf2m63Config;

impl Gf2mWideConfig<1> for Gf2m63Config {
    const M: usize = 63;
    const MODULUS: [u64; 1] = [0x3];
    const NAME: &'static str = "Gf2m63Config";
}

#[test]
fn scalar_dispatch_keeps_one_word_products_portable() {
    // A dispatched four-word product leaves its lane as the witness's start.
    let mut seeded = [0u64; 8];
    clmul_wide_slice::<4>(&[1, 2, 3, 4], &[5, 6, 7, 8], &mut seeded);
    // A build without `simd` has no other lane to leave.
    #[cfg(feature = "simd")]
    {
        gf2_kernels_simd::contract::require_detected(
            "pclmulqdq+sse4.1",
            gf2_kernels_simd::gf2m_wide::detect(),
        );
        assert_ne!(last_clmul_wide_lane(), WideProductLane::Portable);
    }
    let a = Gf2mWide::<1, ScalarDispatch<Gf2m63Config>>::new([0xDEAD_BEEF_CAFE_BABE >> 1]);
    let b = Gf2mWide::<1, ScalarDispatch<Gf2m63Config>>::new([0x0123_4567_89AB_CDEF]);
    let portable = a * b;
    assert_eq!(last_clmul_wide_lane(), WideProductLane::Portable);
    let dispatched =
        Gf2mWide::<1, Gf2m63Config>::new(*a.words()) * Gf2mWide::<1, Gf2m63Config>::new(*b.words());
    assert_eq!(portable.words(), dispatched.words());
}

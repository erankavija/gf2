//! Arithmetic and reducer properties for public prime-field APIs.

#[test]
fn vector_dispatch_matches_element_arithmetic_across_prime_families() {
    use gf2_core::field::FieldVec;
    use gf2_core::gfp::Fp;

    fn check<const P: u64>() {
        for n in [0, 1, 63, 64, 65] {
            let a: FieldVec<_> = (0..n).map(|i| Fp::<P>::new(P - 1 - i as u64 % P)).collect();
            let b: FieldVec<_> = (0..n).map(|i| Fp::<P>::new(17 * i as u64 + 3)).collect();
            #[cfg(not(feature = "simd"))]
            {
                use gf2_core::gfp::simd_ops::SimdVecOps;
                assert!(Fp::try_simd_add_vec(a.as_slice(), b.as_slice()).is_none());
                assert!(Fp::try_simd_sub_vec(a.as_slice(), b.as_slice()).is_none());
                assert!(Fp::try_simd_mul_vec(a.as_slice(), b.as_slice()).is_none());
            }
            let sum = a.add_vec(&b);
            let difference = a.sub_vec(&b);
            let product = a.mul_vec(&b);
            assert_eq!((sum.len(), difference.len(), product.len()), (n, n, n));
            for i in 0..n {
                assert_eq!(sum[i], a[i] + b[i]);
                assert_eq!(difference[i], a[i] - b[i]);
                assert_eq!(product[i], a[i] * b[i]);
            }
        }
    }

    check::<251>();
    check::<65521>();
    check::<65537>();
    check::<2_147_483_647>();
    check::<16_777_213>();
}

#[test]
fn small_prime_spmm_at_u32_accumulator_boundary() {
    use gf2_core::field::matrix::FieldMatrix;
    use gf2_core::field::sparse_matrix::SparseFieldMatrix;
    use gf2_core::field::FiniteField;
    use gf2_core::gfp::Fp;

    type F = Fp<251>;
    // One AVX2 block and one scalar tail column. Every product is 1 mod 251.
    const WIDTH: usize = 17;
    let minus_one = F::new(250);
    for nnz in [68_718, 68_719, 68_720, 70_000] {
        let a = SparseFieldMatrix::from_triplets(1, nnz, (0..nnz).map(|k| (0, k, minus_one)));
        let b = FieldMatrix::new(nnz, WIDTH, minus_one);
        let expected = [F::new(nnz as u64); WIDTH];
        assert_eq!(a.matmat(&b).row(0), expected, "nnz={nnz}");

        let (rows, cols, values) = a.as_raw_parts();
        let data = b.into_row_major();
        let mut out = [F::new(0); WIDTH];
        let dispatched =
            F::try_simd_spmm(rows, cols, values, data.as_slice(), nnz, WIDTH, &mut out);
        assert_eq!(
            dispatched,
            cfg!(feature = "simd") && gf2_kernels_simd::fp_small::detect().is_some()
        );
        if dispatched {
            assert_eq!(out, expected, "SIMD nnz={nnz}");
        }
    }
}

mod proptest_cross_verify {
    use gf2_core::field::FiniteField;
    use gf2_core::gfp::Fp;
    use proptest::prelude::*;

    const MERSENNE_61: u64 = (1u64 << 61) - 1;

    proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(2000))]
        #[test]
        fn test_gf3_add(a in 0..3u64, b in 0..3u64) {
            let result = (Fp::<3>::new(a) + Fp::<3>::new(b)).value();
            prop_assert_eq!(result, (a + b) % 3);
        }

        #[test]
        fn test_gf3_sub(a in 0..3u64, b in 0..3u64) {
            let result = (Fp::<3>::new(a) - Fp::<3>::new(b)).value();
            prop_assert_eq!(result, (a + 3 - b) % 3);
        }

        #[test]
        fn test_gf3_mul(a in 0..3u64, b in 0..3u64) {
            let result = (Fp::<3>::new(a) * Fp::<3>::new(b)).value();
            prop_assert_eq!(result, (a * b) % 3);
        }

        #[test]
        fn test_gf3_inv(a in 1..3u64) {
            let fa = Fp::<3>::new(a);
            let inv = fa.inv().unwrap();
            prop_assert!((fa * inv).is_one());
        }

        #[test]
        fn test_gf3_neg(a in 0..3u64) {
            let result = (-Fp::<3>::new(a)).value();
            let expected = if a == 0 { 0 } else { 3 - a };
            prop_assert_eq!(result, expected);
        }

        #[test]
        fn test_gf65537_add(a in 0..65537u64, b in 0..65537u64) {
            let result = (Fp::<65537>::new(a) + Fp::<65537>::new(b)).value();
            prop_assert_eq!(result, (a + b) % 65537);
        }

        #[test]
        fn test_gf65537_sub(a in 0..65537u64, b in 0..65537u64) {
            let result = (Fp::<65537>::new(a) - Fp::<65537>::new(b)).value();
            prop_assert_eq!(result, (a + 65537 - b) % 65537);
        }

        #[test]
        fn test_gf65537_mul(a in 0..65537u64, b in 0..65537u64) {
            let result = (Fp::<65537>::new(a) * Fp::<65537>::new(b)).value();
            let expected = ((a as u128 * b as u128) % 65537) as u64;
            prop_assert_eq!(result, expected);
        }

        #[test]
        fn test_gf65537_inv(a in 1..65537u64) {
            let fa = Fp::<65537>::new(a);
            let inv = fa.inv().unwrap();
            prop_assert!((fa * inv).is_one());
        }

        #[test]
        fn test_gf65537_neg(a in 0..65537u64) {
            let result = (-Fp::<65537>::new(a)).value();
            let expected = if a == 0 { 0 } else { 65537 - a };
            prop_assert_eq!(result, expected);
        }

        #[test]
        fn test_mersenne61_add(a in 0..MERSENNE_61, b in 0..MERSENNE_61) {
            let result = (Fp::<MERSENNE_61>::new(a) + Fp::<MERSENNE_61>::new(b)).value();
            let expected = ((a as u128 + b as u128) % MERSENNE_61 as u128) as u64;
            prop_assert_eq!(result, expected);
        }

        #[test]
        fn test_mersenne61_sub(a in 0..MERSENNE_61, b in 0..MERSENNE_61) {
            let result = (Fp::<MERSENNE_61>::new(a) - Fp::<MERSENNE_61>::new(b)).value();
            let expected = ((a as u128 + MERSENNE_61 as u128 - b as u128) % MERSENNE_61 as u128) as u64;
            prop_assert_eq!(result, expected);
        }

        #[test]
        fn test_mersenne61_mul(a in 0..MERSENNE_61, b in 0..MERSENNE_61) {
            let result = (Fp::<MERSENNE_61>::new(a) * Fp::<MERSENNE_61>::new(b)).value();
            let expected = ((a as u128 * b as u128) % MERSENNE_61 as u128) as u64;
            prop_assert_eq!(result, expected);
        }

        #[test]
        fn test_mersenne61_inv(a in 1..MERSENNE_61) {
            let fa = Fp::<MERSENNE_61>::new(a);
            let inv = fa.inv().unwrap();
            prop_assert!((fa * inv).is_one());
        }

        #[test]
        fn test_mersenne61_neg(a in 0..MERSENNE_61) {
            let result = (-Fp::<MERSENNE_61>::new(a)).value();
            let expected = if a == 0 { 0 } else { MERSENNE_61 - a };
            prop_assert_eq!(result, expected);
        }
    }
}

mod specialized {
    use gf2_core::field::{two_adic::BABYBEAR_P, FiniteField};
    use gf2_core::gfp::specialized::{
        batch_dot_mersenne31, batch_mul_mersenne31, goldilocks_reduce_fast, mersenne_reduce,
        proth_reduce, GoldilocksFp, GOLDILOCKS_PRIME,
    };
    use gf2_core::gfp::Fp;
    use proptest::prelude::*;

    /// Checks `mersenne_reduce::<N>` against `%` on boundary and pseudo-random
    /// `u128` inputs for each listed exponent.
    macro_rules! mersenne_reduce_percent_reference_cases {
        ($($name:ident: $n:literal),* $(,)?) => {$(
            #[test]
            fn $name() {
                const N: u32 = $n;
                const P: u128 = (1u128 << N) - 1;
                let mut inputs = vec![
                    0u128, 1, P - 1, P, P + 1, 2 * P, 2 * P + 1, 1u128 << N,
                    (1u128 << N) + 1, P * P, (P - 1) * (P - 1),
                    u64::MAX as u128, 1u128 << 64, (1u128 << 64) + 1,
                    (1u128 << 127) - 1, 1u128 << 127, u128::MAX - 1, u128::MAX,
                ];
                for shift in [N, 2 * N, 3 * N, 4 * N, 5 * N] {
                    if shift < 128 {
                        inputs.push(1u128 << shift);
                        inputs.push((1u128 << shift) - 1);
                    }
                }
                let mut state = 0x9E37_79B9_7F4A_7C15u128 ^ N as u128;
                for _ in 0..256 {
                    state = state
                        .wrapping_mul(0x2360_ED05_1FC6_5DA4_4385_DF64_9FCC_F645)
                        .wrapping_add(0x5851_F42D_4C95_7F2D);
                    inputs.push(state);
                    inputs.push(state >> (state as u32 % 128));
                }
                for x in inputs {
                    assert_eq!(mersenne_reduce::<N>(x) as u128, x % P, "N={N} x={x}");
                }
            }
        )*};
    }

    mersenne_reduce_percent_reference_cases! {
        mersenne_reduce_n4_matches_percent_reference: 4,
        mersenne_reduce_n5_matches_percent_reference: 5,
        mersenne_reduce_n7_matches_percent_reference: 7,
        mersenne_reduce_n13_matches_percent_reference: 13,
        mersenne_reduce_n17_matches_percent_reference: 17,
        mersenne_reduce_n19_matches_percent_reference: 19,
        mersenne_reduce_n22_matches_percent_reference: 22,
        mersenne_reduce_n25_matches_percent_reference: 25,
        mersenne_reduce_n26_matches_percent_reference: 26,
        mersenne_reduce_n31_matches_percent_reference: 31,
        mersenne_reduce_n32_matches_percent_reference: 32,
        mersenne_reduce_n42_matches_percent_reference: 42,
        mersenne_reduce_n43_matches_percent_reference: 43,
        mersenne_reduce_n60_matches_percent_reference: 60,
        mersenne_reduce_n61_matches_percent_reference: 61,
        mersenne_reduce_n62_matches_percent_reference: 62,
    }

    proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(500))]

        #[test]
        fn proptest_mersenne31_reduce_matches_percent_reference(x_lo in any::<u64>(), x_hi in any::<u64>()) {
            const N: u32 = 31;
            const P: u64 = (1u64 << N) - 1;
            let x = (x_hi as u128) << 64 | (x_lo as u128);
            let got = mersenne_reduce::<N>(x);
            let expected = (x % P as u128) as u64;
            prop_assert_eq!(got, expected);
        }

        #[test]
        fn proptest_mersenne61_reduce_matches_percent_reference(x_lo in any::<u64>(), x_hi in any::<u64>()) {
            const N: u32 = 61;
            const P: u64 = (1u64 << N) - 1;
            let x = (x_hi as u128) << 64 | (x_lo as u128);
            let got = mersenne_reduce::<N>(x);
            let expected = (x % P as u128) as u64;
            prop_assert_eq!(got, expected);
        }

        #[test]
        fn proptest_proth_reduce_matches_naive(x_lo in any::<u64>(), x_hi in any::<u64>()) {
            const K: u64 = 15;
            const N: u32 = 27;
            let p = K * (1u64 << N) + 1;
            let x = (x_hi as u128) << 64 | (x_lo as u128);
            let got = proth_reduce::<K, N>(x);
            let expected = (x % p as u128) as u64;
            prop_assert_eq!(got, expected);
        }

        #[test]
        fn proptest_goldilocks_reduce_fast_matches_naive(x_lo in any::<u64>(), x_hi in any::<u64>()) {
            let p = GOLDILOCKS_PRIME as u128;
            let x = (x_hi as u128) << 64 | (x_lo as u128);
            let got = goldilocks_reduce_fast(x);
            let expected = (x % p) as u64;
            prop_assert_eq!(got, expected);
        }

        #[test]
        fn proptest_goldilocks_add_matches_naive(a in any::<u64>(), b in any::<u64>()) {
            let fa = GoldilocksFp::new(a);
            let fb = GoldilocksFp::new(b);
            let got = (fa + fb).value();
            let expected = ((fa.value() as u128 + fb.value() as u128) % GOLDILOCKS_PRIME as u128) as u64;
            prop_assert_eq!(got, expected);
        }

        #[test]
        fn proptest_goldilocks_sub_matches_naive(a in any::<u64>(), b in any::<u64>()) {
            let fa = GoldilocksFp::new(a);
            let fb = GoldilocksFp::new(b);
            let got = (fa - fb).value();
            let p = GOLDILOCKS_PRIME as u128;
            let expected = ((fa.value() as u128 + p - fb.value() as u128) % p) as u64;
            prop_assert_eq!(got, expected);
        }

        #[test]
        fn proptest_goldilocks_mul_matches_naive(a in any::<u64>(), b in any::<u64>()) {
            let fa = GoldilocksFp::new(a);
            let fb = GoldilocksFp::new(b);
            let got = (fa * fb).value();
            let expected = (fa.value() as u128 * fb.value() as u128 % GOLDILOCKS_PRIME as u128) as u64;
            prop_assert_eq!(got, expected);
        }
    }

    const M31: u64 = (1u64 << 31) - 1;
    const M61: u64 = (1u64 << 61) - 1;
    const PROTH: u64 = BABYBEAR_P;

    // Naive Montgomery reference (standalone; independent of the main
    // gfp::montgomery module, so a bug in that module cannot paper over a
    // bug in the specialised path and vice versa).
    //
    // R = 2^64. We work in u128 throughout to stay obviously correct.
    //
    // Preconditions: P must be an *odd* prime with `P ≤ 2^63`.
    // Goldilocks exceeds the bound and is cross-verified via the `%`
    // reference path instead (`proptest_goldilocks_mul_matches_naive`).

    /// `-P^{-1} mod 2^64` computed via Hensel lifting (requires odd P).
    const fn ref_mont_p_inv(p: u64) -> u64 {
        let mut inv: u64 = 1;
        let mut i = 0;
        while i < 6 {
            inv = inv.wrapping_mul(2u64.wrapping_sub(p.wrapping_mul(inv)));
            i += 1;
        }
        inv.wrapping_neg()
    }

    /// Montgomery REDC: `t · R^{-1} mod p`, canonicalised to `[0, p)`.
    /// Uses `overflowing_sub` so the post-fold fixup is safe even when
    /// the intermediate `u` saturates the top bit of `u64`.
    const fn ref_redc(t: u128, p: u64) -> u64 {
        let t_lo = t as u64;
        let m = t_lo.wrapping_mul(ref_mont_p_inv(p));
        let mp = m as u128 * p as u128;
        let u = ((t + mp) >> 64) as u64;
        let (sub, borrow) = u.overflowing_sub(p);
        if borrow {
            u
        } else {
            sub
        }
    }

    const fn ref_to_mont(a: u64, p: u64) -> u64 {
        let r_mod_p = (1u128 << 64) % p as u128;
        let r2_mod_p = ((r_mod_p * r_mod_p) % p as u128) as u64;
        ref_redc(a as u128 * r2_mod_p as u128, p)
    }

    const fn ref_from_mont(a: u64, p: u64) -> u64 {
        ref_redc(a as u128, p)
    }

    /// Full reference Montgomery multiplication:
    ///   a · b mod p  computed as  from_mont(redc(to_mont(a) * to_mont(b))).
    ///
    /// Valid only for odd `p ≤ 2^63` (matches the `Fp<P>` bound).
    fn ref_montgomery_mul(a: u64, b: u64, p: u64) -> u64 {
        debug_assert!(p & 1 == 1 && p <= 1u64 << 63);
        let am = ref_to_mont(a, p);
        let bm = ref_to_mont(b, p);
        let prod_m = ref_redc(am as u128 * bm as u128, p);
        ref_from_mont(prod_m, p)
    }

    fn ref_canonical_add(a: u64, b: u64, p: u64) -> u64 {
        ((a as u128 + b as u128) % p as u128) as u64
    }
    fn ref_canonical_sub(a: u64, b: u64, p: u64) -> u64 {
        ((a as u128 + p as u128 - b as u128) % p as u128) as u64
    }

    #[test]
    fn ref_montgomery_mul_sanity() {
        assert_eq!(ref_montgomery_mul(0, 5, 7), 0);
        assert_eq!(ref_montgomery_mul(3, 5, 7), 1);
        assert_eq!(ref_montgomery_mul(6, 6, 7), 1);
        assert_eq!(
            ref_montgomery_mul(123_456_789, 987_654_321, M31),
            ((123_456_789u128 * 987_654_321u128) % M31 as u128) as u64
        );
        assert_eq!(
            ref_montgomery_mul(123_456_789, 987_654_321, M61),
            ((123_456_789u128 * 987_654_321u128) % M61 as u128) as u64
        );
        assert_eq!(
            ref_montgomery_mul(123_456_789, 987_654_321, PROTH),
            ((123_456_789u128 * 987_654_321u128) % PROTH as u128) as u64
        );
    }

    proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(500))]

        #[test]
        fn proptest_fp_mersenne31_add_matches_naive(a in 0..M31, b in 0..M31) {
            let result = (Fp::<M31>::new(a) + Fp::<M31>::new(b)).value();
            prop_assert_eq!(result, (a + b) % M31);
        }

        #[test]
        fn proptest_fp_mersenne31_sub_matches_naive(a in 0..M31, b in 0..M31) {
            let result = (Fp::<M31>::new(a) - Fp::<M31>::new(b)).value();
            prop_assert_eq!(result, (a + M31 - b) % M31);
        }

        #[test]
        fn proptest_fp_mersenne31_mul_matches_naive(a in 0..M31, b in 0..M31) {
            let result = (Fp::<M31>::new(a) * Fp::<M31>::new(b)).value();
            let expected = ((a as u128 * b as u128) % M31 as u128) as u64;
            prop_assert_eq!(result, expected);
        }

        #[test]
        fn proptest_fp_mersenne31_inv_matches_naive(a in 1..M31) {
            let fa = Fp::<M31>::new(a);
            let inv = fa.inv().unwrap();
            prop_assert!((fa * inv).is_one());
        }

        #[test]
        fn proptest_fp_mersenne61_mul_matches_naive(a in 0..M61, b in 0..M61) {
            let result = (Fp::<M61>::new(a) * Fp::<M61>::new(b)).value();
            let expected = ((a as u128 * b as u128) % M61 as u128) as u64;
            prop_assert_eq!(result, expected);
        }

        #[test]
        fn proptest_fp_mersenne61_inv_matches_naive(a in 1..M61) {
            let fa = Fp::<M61>::new(a);
            let inv = fa.inv().unwrap();
            prop_assert!((fa * inv).is_one());
        }

        #[test]
        fn proptest_fp_proth_mul_matches_naive(a in 0..PROTH, b in 0..PROTH) {
            let result = (Fp::<PROTH>::new(a) * Fp::<PROTH>::new(b)).value();
            let expected = ((a as u128 * b as u128) % PROTH as u128) as u64;
            prop_assert_eq!(result, expected);
        }

        #[test]
        fn proptest_fp_proth_inv_matches_naive(a in 1..PROTH) {
            let fa = Fp::<PROTH>::new(a);
            let inv = fa.inv().unwrap();
            prop_assert!((fa * inv).is_one());
        }


        #[test]
        fn proptest_fp_mersenne31_mul_matches_montgomery(a in 0..M31, b in 0..M31) {
            let specialized = (Fp::<M31>::new(a) * Fp::<M31>::new(b)).value();
            let montgomery = ref_montgomery_mul(a, b, M31);
            prop_assert_eq!(specialized, montgomery);
        }

        #[test]
        fn proptest_fp_mersenne31_add_matches_percent_reference(a in 0..M31, b in 0..M31) {
            let specialized = (Fp::<M31>::new(a) + Fp::<M31>::new(b)).value();
            let reference = ref_canonical_add(a, b, M31);
            prop_assert_eq!(specialized, reference);
        }

        #[test]
        fn proptest_fp_mersenne31_sub_matches_percent_reference(a in 0..M31, b in 0..M31) {
            let specialized = (Fp::<M31>::new(a) - Fp::<M31>::new(b)).value();
            let reference = ref_canonical_sub(a, b, M31);
            prop_assert_eq!(specialized, reference);
        }

        #[test]
        fn proptest_fp_mersenne61_mul_matches_montgomery(a in 0..M61, b in 0..M61) {
            let specialized = (Fp::<M61>::new(a) * Fp::<M61>::new(b)).value();
            let montgomery = ref_montgomery_mul(a, b, M61);
            prop_assert_eq!(specialized, montgomery);
        }

        #[test]
        fn proptest_fp_mersenne61_add_matches_percent_reference(a in 0..M61, b in 0..M61) {
            let specialized = (Fp::<M61>::new(a) + Fp::<M61>::new(b)).value();
            let reference = ref_canonical_add(a, b, M61);
            prop_assert_eq!(specialized, reference);
        }

        #[test]
        fn proptest_fp_mersenne61_sub_matches_percent_reference(a in 0..M61, b in 0..M61) {
            let specialized = (Fp::<M61>::new(a) - Fp::<M61>::new(b)).value();
            let reference = ref_canonical_sub(a, b, M61);
            prop_assert_eq!(specialized, reference);
        }

        #[test]
        fn proptest_fp_proth_mul_matches_montgomery(a in 0..PROTH, b in 0..PROTH) {
            let specialized = (Fp::<PROTH>::new(a) * Fp::<PROTH>::new(b)).value();
            let montgomery = ref_montgomery_mul(a, b, PROTH);
            prop_assert_eq!(specialized, montgomery);
        }

        #[test]
        fn proptest_fp_proth_add_matches_percent_reference(a in 0..PROTH, b in 0..PROTH) {
            let specialized = (Fp::<PROTH>::new(a) + Fp::<PROTH>::new(b)).value();
            let reference = ref_canonical_add(a, b, PROTH);
            prop_assert_eq!(specialized, reference);
        }

        #[test]
        fn proptest_fp_proth_sub_matches_percent_reference(a in 0..PROTH, b in 0..PROTH) {
            let specialized = (Fp::<PROTH>::new(a) - Fp::<PROTH>::new(b)).value();
            let reference = ref_canonical_sub(a, b, PROTH);
            prop_assert_eq!(specialized, reference);
        }

    }

    proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(50))]

        #[test]
        fn proptest_batch_mul_mersenne31_matches_loop(
            len in 1usize..100,
            seed in any::<u64>(),
        ) {
            const M31: u64 = (1u64 << 31) - 1;
            let mut a = Vec::with_capacity(len);
            let mut b = Vec::with_capacity(len);
            let mut state = seed | 1;
            for _ in 0..len {
                state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                let x = (state >> 1) % M31;
                state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                let y = (state >> 1) % M31;
                a.push(x as u32);
                b.push(y as u32);
            }
            let mut got = vec![0u32; len];
            batch_mul_mersenne31(&a, &b, &mut got);
            for i in 0..len {
                let expected = ((a[i] as u64 * b[i] as u64) % M31) as u32;
                prop_assert_eq!(got[i], expected, "i={}", i);
            }
        }

        #[test]
        fn proptest_batch_dot_mersenne31_matches_loop(
            len in 1usize..100,
            seed in any::<u64>(),
        ) {
            const M31: u64 = (1u64 << 31) - 1;
            let mut a = Vec::with_capacity(len);
            let mut b = Vec::with_capacity(len);
            let mut state = seed | 1;
            for _ in 0..len {
                state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                let x = (state >> 1) % M31;
                state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                let y = (state >> 1) % M31;
                a.push(x as u32);
                b.push(y as u32);
            }
            let got = batch_dot_mersenne31(&a, &b);
            let mut expected: u64 = 0;
            for i in 0..len {
                expected = (expected + (a[i] as u64 * b[i] as u64) % M31) % M31;
            }
            prop_assert_eq!(got as u64, expected);
        }
    }
}

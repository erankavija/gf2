//! Wide binary-field properties and carry-less product checks.

mod tests {
    use gf2_core::field::FiniteField;
    use gf2_core::gf2m::wide::clmul_wide_slice_portable;
    #[cfg(feature = "test-support")]
    use gf2_core::gf2m::ScalarDispatch;
    use gf2_core::gf2m::{Gf2mWide, Gf2mWideConfig, Poly11d};
    use proptest::prelude::*;

    include!("support/gf2m_wide_configs.rs");
    include!("support/reference_reduce_wide.rs");

    /// Four fully random words; configs mask the top word via `Gf2mWide::new`.
    fn any_4_words() -> impl Strategy<Value = [u64; 4]> {
        (any::<u64>(), any::<u64>(), any::<u64>(), any::<u64>())
            .prop_map(|(a, b, c, d)| [a, b, c, d])
    }

    // `ProptestConfig::with_cases(64)` keeps the suite within the fast-tier
    // budget (`@/inv/test-tier-budgets`).
    mod proptests {
        use super::*;

        proptest! {
            #![proptest_config(ProptestConfig::with_cases(64))]


            #[test]
            fn prop_add_commutative_m256(xs in any_4_words(), ys in any_4_words()) {
                let a = Gf2mWide::<4, Gf2m256TestConfig>::new(xs);
                let b = Gf2mWide::<4, Gf2m256TestConfig>::new(ys);
                prop_assert_eq!(a + b, b + a);
            }

            #[test]
            fn prop_add_zero_identity_m256(xs in any_4_words()) {
                let a = Gf2mWide::<4, Gf2m256TestConfig>::new(xs);
                let z = Gf2mWide::<4, Gf2m256TestConfig>::zero();
                prop_assert_eq!(a + z, a);
                prop_assert_eq!(z + a, a);
            }

            #[test]
            fn prop_self_inverse_char2_m256(xs in any_4_words()) {
                let a = Gf2mWide::<4, Gf2m256TestConfig>::new(xs);
                prop_assert!((a + a).is_zero());
            }

            #[test]
            fn prop_add_assign_matches_add_m256(xs in any_4_words(), ys in any_4_words()) {
                let a = Gf2mWide::<4, Gf2m256TestConfig>::new(xs);
                let b = Gf2mWide::<4, Gf2m256TestConfig>::new(ys);
                let mut acc = a;
                acc += b;
                prop_assert_eq!(acc, a + b);
            }

            #[test]
            fn prop_tail_masked_after_new_m256(xs in any_4_words()) {
                let a = Gf2mWide::<4, Gf2m256TestConfig>::new(xs);
                let top_mask: u64 = if 256 - 64 * 3 >= 64 {
                    u64::MAX
                } else {
                    (1u64 << (256 - 64 * 3)) - 1
                };
                prop_assert_eq!(a.words()[3] & !top_mask, 0);
            }


            #[test]
            fn prop_add_commutative_m250(xs in any_4_words(), ys in any_4_words()) {
                let a = Gf2mWide::<4, Gf2m250TestConfig>::new(xs);
                let b = Gf2mWide::<4, Gf2m250TestConfig>::new(ys);
                prop_assert_eq!(a + b, b + a);
            }

            #[test]
            fn prop_add_zero_identity_m250(xs in any_4_words()) {
                let a = Gf2mWide::<4, Gf2m250TestConfig>::new(xs);
                let z = Gf2mWide::<4, Gf2m250TestConfig>::zero();
                prop_assert_eq!(a + z, a);
            }

            #[test]
            fn prop_self_inverse_char2_m250(xs in any_4_words()) {
                let a = Gf2mWide::<4, Gf2m250TestConfig>::new(xs);
                prop_assert!((a + a).is_zero());
            }

            #[test]
            fn prop_add_assign_matches_add_m250(xs in any_4_words(), ys in any_4_words()) {
                let a = Gf2mWide::<4, Gf2m250TestConfig>::new(xs);
                let b = Gf2mWide::<4, Gf2m250TestConfig>::new(ys);
                let mut acc = a;
                acc += b;
                prop_assert_eq!(acc, a + b);
            }

            #[test]
            fn prop_tail_masked_after_new_m250(xs in any_4_words()) {
                let a = Gf2mWide::<4, Gf2m250TestConfig>::new(xs);
                let top_mask: u64 = (1u64 << (250 - 64 * 3)) - 1;
                prop_assert_eq!(a.words()[3] & !top_mask, 0);
            }

            #[test]
            fn prop_tail_masked_after_from_u64_m250(v in any::<u64>()) {
                let a = Gf2mWide::<4, Gf2m250TestConfig>::from_u64(v);
                let top_mask: u64 = (1u64 << (250 - 64 * 3)) - 1;
                prop_assert_eq!(a.words()[3] & !top_mask, 0);
            }

            #[test]
            fn prop_tail_masked_zero_one_from_u64_m250(v in any::<u64>()) {
                let z = Gf2mWide::<4, Gf2m250TestConfig>::zero();
                let o = Gf2mWide::<4, Gf2m250TestConfig>::one();
                let f = Gf2mWide::<4, Gf2m250TestConfig>::from_u64(v);
                let top_mask: u64 = (1u64 << (250 - 64 * 3)) - 1;
                prop_assert_eq!(z.words()[3] & !top_mask, 0);
                prop_assert_eq!(o.words()[3] & !top_mask, 0);
                prop_assert_eq!(f.words()[3] & !top_mask, 0);
            }


            #[test]
            fn prop_add_commutative_m63(x in any::<u64>(), y in any::<u64>()) {
                let a = Gf2mWide::<1, Gf2m63TestConfig>::new([x]);
                let b = Gf2mWide::<1, Gf2m63TestConfig>::new([y]);
                prop_assert_eq!(a + b, b + a);
                prop_assert!((a + a).is_zero());
            }

            #[test]
            fn prop_tail_masked_m63(x in any::<u64>()) {
                let a = Gf2mWide::<1, Gf2m63TestConfig>::new([x]);
                let top_mask: u64 = (1u64 << 63) - 1;
                prop_assert_eq!(a.words()[0] & !top_mask, 0);
            }

            #[test]
            fn prop_add_commutative_m64(x in any::<u64>(), y in any::<u64>()) {
                let a = Gf2mWide::<1, Gf2m64TestConfig>::new([x]);
                let b = Gf2mWide::<1, Gf2m64TestConfig>::new([y]);
                prop_assert_eq!(a + b, b + a);
                prop_assert!((a + a).is_zero());
            }

            #[test]
            fn prop_tail_masked_m64(x in any::<u64>()) {
                let a = Gf2mWide::<1, Gf2m64TestConfig>::new([x]);
                prop_assert_eq!(a.words()[0], x);
            }

            #[test]
            fn prop_add_commutative_m65(
                x0 in any::<u64>(), x1 in any::<u64>(),
                y0 in any::<u64>(), y1 in any::<u64>(),
            ) {
                let a = Gf2mWide::<2, Gf2m65TestConfig>::new([x0, x1]);
                let b = Gf2mWide::<2, Gf2m65TestConfig>::new([y0, y1]);
                prop_assert_eq!(a + b, b + a);
                prop_assert!((a + a).is_zero());
            }

            #[test]
            fn prop_tail_masked_m65(x0 in any::<u64>(), x1 in any::<u64>()) {
                let a = Gf2mWide::<2, Gf2m65TestConfig>::new([x0, x1]);
                prop_assert_eq!(a.words()[1] & !1u64, 0);
            }

            #[test]
            fn prop_add_assign_matches_add_m65(
                x0 in any::<u64>(), x1 in any::<u64>(),
                y0 in any::<u64>(), y1 in any::<u64>(),
            ) {
                let a = Gf2mWide::<2, Gf2m65TestConfig>::new([x0, x1]);
                let b = Gf2mWide::<2, Gf2m65TestConfig>::new([y0, y1]);
                let mut acc = a;
                acc += b;
                prop_assert_eq!(acc, a + b);
            }
        }
    }

    mod clmul_wide_tests {
        use gf2_core::gf2m::barrett::clmul;
        use gf2_core::gf2m::wide::clmul_wide;
        use proptest::prelude::*;

        proptest! {
            #![proptest_config(ProptestConfig::with_cases(128))]

            #[test]
            fn prop_clmul_wide_commutative_n2(
                a0 in any::<u64>(), a1 in any::<u64>(),
                b0 in any::<u64>(), b1 in any::<u64>(),
            ) {
                let a = [a0, a1];
                let b = [b0, b1];
                prop_assert_eq!(clmul_wide::<2, 4>(&a, &b), clmul_wide::<2, 4>(&b, &a));
            }

            #[test]
            fn prop_clmul_wide_commutative_n1(a in any::<u64>(), b in any::<u64>()) {
                prop_assert_eq!(clmul_wide::<1, 2>(&[a], &[b]), clmul_wide::<1, 2>(&[b], &[a]));
            }

            #[test]
            fn prop_clmul_wide_commutative_n4(
                a0 in any::<u64>(), a1 in any::<u64>(), a2 in any::<u64>(), a3 in any::<u64>(),
                b0 in any::<u64>(), b1 in any::<u64>(), b2 in any::<u64>(), b3 in any::<u64>(),
            ) {
                let a = [a0, a1, a2, a3];
                let b = [b0, b1, b2, b3];
                prop_assert_eq!(clmul_wide::<4, 8>(&a, &b), clmul_wide::<4, 8>(&b, &a));
            }
        }

        proptest! {
            #![proptest_config(ProptestConfig::with_cases(64))]

            /// Cross-check for N = 2 against a reference built directly on
            /// `barrett::clmul(u64, u64) -> u128`.
            ///
            /// For 128-bit operands `a = a1 * x^64 + a0` and
            /// `b = b1 * x^64 + b0`, the schoolbook product is:
            ///
            /// ```text
            /// a * b = (a0*b0) + (a0*b1 + a1*b0) * x^64 + (a1*b1) * x^128
            /// ```
            #[test]
            fn prop_clmul_wide_n2_matches_reference(
                a0 in any::<u64>(), a1 in any::<u64>(),
                b0 in any::<u64>(), b1 in any::<u64>(),
            ) {
                let a = [a0, a1];
                let b = [b0, b1];

                let p00: u128 = clmul(a0, b0);
                let p01: u128 = clmul(a0, b1);
                let p10: u128 = clmul(a1, b0);
                let p11: u128 = clmul(a1, b1);

                let mut ref_out = [0u64; 4];
                ref_out[0] ^= p00 as u64;
                ref_out[1] ^= (p00 >> 64) as u64;
                ref_out[1] ^= p01 as u64;
                ref_out[2] ^= (p01 >> 64) as u64;
                ref_out[1] ^= p10 as u64;
                ref_out[2] ^= (p10 >> 64) as u64;
                ref_out[2] ^= p11 as u64;
                ref_out[3] ^= (p11 >> 64) as u64;

                let got = clmul_wide::<2, 4>(&a, &b);
                prop_assert_eq!(got, ref_out,
                    "mismatch for a=[{:#x},{:#x}] b=[{:#x},{:#x}]",
                    a0, a1, b0, b1);
            }
        }
    }

    mod mul_proptests {
        use super::*;

        fn any_9_words_m571() -> impl Strategy<Value = [u64; 9]> {
            (
                any::<u64>(),
                any::<u64>(),
                any::<u64>(),
                any::<u64>(),
                any::<u64>(),
                any::<u64>(),
                any::<u64>(),
                any::<u64>(),
                any::<u64>(),
            )
                .prop_map(|(a, b, c, d, e, f, g, h, i)| {
                    [a, b, c, d, e, f, g, h, i & ((1u64 << 59) - 1)]
                })
        }

        /// In a `simd` build, fails on a host where the dispatch would take
        /// the portable lane the reference runs on.
        fn require_wide_kernel() {
            #[cfg(feature = "simd")]
            gf2_kernels_simd::contract::require_detected(
                "pclmulqdq+sse4.1",
                gf2_kernels_simd::gf2m_wide::detect(),
            );
        }

        proptest! {
            #![proptest_config(ProptestConfig::with_cases(32))]

            #[test]
            fn prop_mul_commutative_m256(xs in any_4_words(), ys in any_4_words()) {
                let a = Gf2mWide::<4, Gf2m256TestConfig>::new(xs);
                let b = Gf2mWide::<4, Gf2m256TestConfig>::new(ys);
                prop_assert_eq!(a * b, b * a);
            }

            #[test]
            fn prop_mul_identity_m256(xs in any_4_words()) {
                let a = Gf2mWide::<4, Gf2m256TestConfig>::new(xs);
                let one = Gf2mWide::<4, Gf2m256TestConfig>::one();
                prop_assert_eq!(a * one, a);
            }

            #[test]
            fn prop_mul_zero_m256(xs in any_4_words()) {
                let a = Gf2mWide::<4, Gf2m256TestConfig>::new(xs);
                let zero = Gf2mWide::<4, Gf2m256TestConfig>::zero();
                prop_assert!((a * zero).is_zero());
            }

            #[test]
            fn prop_mul_distributive_m256(
                xs in any_4_words(),
                ys in any_4_words(),
                zs in any_4_words(),
            ) {
                let a = Gf2mWide::<4, Gf2m256TestConfig>::new(xs);
                let b = Gf2mWide::<4, Gf2m256TestConfig>::new(ys);
                let c = Gf2mWide::<4, Gf2m256TestConfig>::new(zs);
                prop_assert_eq!(a * (b + c), (a * b) + (a * c));
            }

            #[test]
            fn prop_inverse_roundtrip_m256(xs in any_4_words()) {
                let a = Gf2mWide::<4, Gf2m256TestConfig>::new(xs);
                if !a.is_zero() {
                    let inv = a.inv().unwrap();
                    prop_assert!((a * inv).is_one(),
                        "inverse roundtrip failed for a={:?}", a);
                } else {
                    prop_assert!(a.inv().is_none());
                }
            }
        }

        /// Reference product: the portable schoolbook carry-less multiply reduced
        /// by the test-only shift-and-XOR reducer, sharing no kernel dispatch and
        /// no Barrett code with `Gf2mWide::mul_ref`.
        fn scalar_reference_mul(
            a: &Gf2mWide<4, Gf2m256TestConfig>,
            b: &Gf2mWide<4, Gf2m256TestConfig>,
        ) -> Gf2mWide<4, Gf2m256TestConfig> {
            let mut product = [0u64; 8];
            clmul_wide_slice_portable::<4>(a.words(), b.words(), &mut product);
            let reduced = reference_reduce_wide::<4, 8>(&product, &Gf2m256TestConfig::MODULUS, 256);
            Gf2mWide::<4, Gf2m256TestConfig>::from_words_unchecked(reduced)
        }

        fn scalar_reference_mul_m571(
            a: &Gf2mWide<9, Gf2m571TestConfig>,
            b: &Gf2mWide<9, Gf2m571TestConfig>,
        ) -> Gf2mWide<9, Gf2m571TestConfig> {
            let mut product = [0u64; 18];
            clmul_wide_slice_portable::<9>(a.words(), b.words(), &mut product);
            let reduced =
                reference_reduce_wide::<9, 18>(&product, &Gf2m571TestConfig::MODULUS, 571);
            Gf2mWide::<9, Gf2m571TestConfig>::from_words_unchecked(reduced)
        }

        proptest! {
            #![proptest_config(ProptestConfig::with_cases(100))]

            #[test]
            fn prop_simd_matches_scalar_reference_m256(
                xs in any_4_words(),
                ys in any_4_words(),
            ) {
                require_wide_kernel();
                let a = Gf2mWide::<4, Gf2m256TestConfig>::new(xs);
                let b = Gf2mWide::<4, Gf2m256TestConfig>::new(ys);
                let got = a * b;
                let expected = scalar_reference_mul(&a, &b);
                prop_assert_eq!(got, expected,
                    "SIMD/scalar disagreement for a={:?}, b={:?}", a, b);
            }

            /// The N = 9 counterpart: covers the initial product and Barrett's two
            /// internal products on whichever lane the dispatch selects.
            #[test]
            fn prop_simd_matches_scalar_reference_m571(
                xs in any_9_words_m571(),
                ys in any_9_words_m571(),
            ) {
                require_wide_kernel();
                let a = Gf2mWide::<9, Gf2m571TestConfig>::new(xs);
                let b = Gf2mWide::<9, Gf2m571TestConfig>::new(ys);
                let got = a * b;
                let expected = scalar_reference_mul_m571(&a, &b);
                prop_assert_eq!(got, expected,
                    "SIMD/scalar m571 disagreement for a={:?}, b={:?}", a, b);
            }
        }
    }

    /// Products at the degrees beside every word boundary the type supports
    /// equal the portable schoolbook reduced by shift-and-XOR, on the
    /// dispatched lanes and on the portable one of a [`ScalarDispatch`]
    /// configuration. Barrett reduction is
    /// exact for any modulus of degree `m`, so the moduli need not be
    /// irreducible.
    #[cfg(feature = "test-support")]
    #[test]
    fn test_mul_matches_reference_at_word_boundaries() {
        macro_rules! check {
            ($n:literal, $m:literal, $modulus:expr) => {{
                struct Cfg;
                impl Gf2mWideConfig<$n> for Cfg {
                    const M: usize = $m;
                    const MODULUS: [u64; $n] = $modulus;
                }
                let mut rng = gf2_core::rng::Lcg::new(0x9E37_79B9_7F4A_7C15u64 ^ ($m as u64));
                let mut word = || {
                    let state = rng.next_u64();
                    state ^ (state >> 29)
                };
                let mut operands = vec![
                    Gf2mWide::<$n, Cfg>::zero(),
                    Gf2mWide::<$n, Cfg>::one(),
                    Gf2mWide::<$n, Cfg>::new([u64::MAX; $n]),
                ];
                for _ in 0..24 {
                    operands.push(Gf2mWide::<$n, Cfg>::new(std::array::from_fn(|_| word())));
                }
                for forced in [false, true] {
                    for a in &operands {
                        for b in &operands {
                            let mut product = [0u64; 2 * $n];
                            clmul_wide_slice_portable::<$n>(a.words(), b.words(), &mut product);
                            let expected = reference_reduce_wide::<$n, { 2 * $n }>(
                                &product,
                                &Cfg::MODULUS,
                                $m,
                            );
                            let got = if forced {
                                let scalar = |x: &Gf2mWide<$n, Cfg>| {
                                    Gf2mWide::<$n, ScalarDispatch<Cfg>>::new(*x.words())
                                };
                                *(scalar(a) * scalar(b)).words()
                            } else {
                                *(a * b).words()
                            };
                            assert_eq!(got, expected, "m = {}, forced portable = {forced}", $m);
                        }
                    }
                }
            }};
        }
        check!(1, 1, [1]);
        check!(1, 2, [3]);
        check!(1, 8, Poly11d::MODULUS);
        check!(1, 63, [3]);
        check!(1, 64, [0x1b]);
        check!(2, 65, [(1 << 18) | 1, 0]);
        check!(2, 127, [3, 0]);
        check!(2, 128, [0x87, 0]);
        check!(3, 129, [0x21, 0, 0]);
        check!(3, 192, [0x87, 0, 0]);
        check!(4, 193, [0x8001, 0, 0, 0]);
        check!(4, 256, [0x425, 0, 0, 0]);
        check!(9, 571, [0x425, 0, 0, 0, 0, 0, 0, 0, 0]);
        check!(9, 576, [0x8001, 0, 0, 0, 0, 0, 0, 0, u64::MAX >> 1]);
        check!(
            16,
            1024,
            [0x80043, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
        );
    }
}

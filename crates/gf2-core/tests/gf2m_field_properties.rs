//! Runtime binary-field arithmetic and polynomial conversion properties.

mod tests {
    use gf2_core::field::resources::ResourcePolicy;
    use gf2_core::field::FiniteField;
    use gf2_core::gf2m::Gf2mField;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn prop_table_multiply_equals_schoolbook(a in 1u64..16, b in 1u64..16) {
            let field_with_tables = Gf2mField::new(4, 0b10011).with_resources(ResourcePolicy::Prepare);
            let field_no_tables = Gf2mField::new(4, 0b10011);

            let elem_a_t = field_with_tables.element(a);
            let elem_b_t = field_with_tables.element(b);
            let elem_a_n = field_no_tables.element(a);
            let elem_b_n = field_no_tables.element(b);

            prop_assert_eq!((&elem_a_t * &elem_b_t).value(), (&elem_a_n * &elem_b_n).value());
        }

        #[test]
        fn prop_division_inverse_of_multiplication(a in 1u64..16, b in 1u64..16) {
            let field = Gf2mField::new(4, 0b10011);
            let elem_a = field.element(a);
            let elem_b = field.element(b);

            let product = &elem_a * &elem_b;
            let quotient = &product / &elem_b;

            prop_assert_eq!(quotient, elem_a);
        }

        #[test]
        fn prop_inverse_roundtrip(a in 1u64..16) {
            let field = Gf2mField::new(4, 0b10011);
            let elem = field.element(a);

            let inv = elem.inv().unwrap();
            let inv_inv = inv.inv().unwrap();

            prop_assert_eq!(inv_inv, elem);
        }

        #[test]
        fn prop_multiplicative_inverse_property(a in 1u64..16) {
            let field = Gf2mField::new(4, 0b10011);
            let elem = field.element(a);
            let one = field.one();

            let inv = elem.inv().unwrap();
            let product = &elem * &inv;

            prop_assert_eq!(product, one);
        }

        #[test]
        fn prop_gf256_table_multiply_equals_schoolbook(a in 1u64..256, b in 1u64..256) {
            let field_with_tables = Gf2mField::gf256().with_resources(ResourcePolicy::Prepare);
            let field_no_tables = Gf2mField::gf256();

            let elem_a_t = field_with_tables.element(a);
            let elem_b_t = field_with_tables.element(b);
            let elem_a_n = field_no_tables.element(a);
            let elem_b_n = field_no_tables.element(b);

            prop_assert_eq!((&elem_a_t * &elem_b_t).value(), (&elem_a_n * &elem_b_n).value());
        }

        #[test]
        fn prop_distributive_law(a in 0u64..16, b in 0u64..16, c in 0u64..16) {
            let field = Gf2mField::new(4, 0b10011);
            let elem_a = field.element(a);
            let elem_b = field.element(b);
            let elem_c = field.element(c);

            let left = &elem_a * &(&elem_b + &elem_c);
            let right = &(&elem_a * &elem_b) + &(&elem_a * &elem_c);

            prop_assert_eq!(left, right);
        }

        #[test]
        fn prop_sub_equals_add(a in 0u64..16, b in 0u64..16) {
            let field = Gf2mField::new(4, 0b10011);
            let elem_a = field.element(a);
            let elem_b = field.element(b);

            prop_assert_eq!(&elem_a - &elem_b, &elem_a + &elem_b);
        }

        #[test]
        fn prop_neg_is_identity(a in 0u64..16) {
            let field = Gf2mField::new(4, 0b10011);
            let elem = field.element(a);

            prop_assert_eq!(-&elem, elem);
        }
    }
}

mod poly_tests {
    use gf2_core::gf2m::{Gf2mField, Gf2mPoly_};
    use gf2_core::BitVec;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn prop_poly_add_commutative(a in 1u64..8, b in 1u64..8, c in 1u64..8,
                                      d in 1u64..8, e in 1u64..8, f in 1u64..8) {
            let field = Gf2mField::new(4, 0b10011);
            let p1 = Gf2mPoly_::new(vec![field.element(a), field.element(b), field.element(c)]);
            let p2 = Gf2mPoly_::new(vec![field.element(d), field.element(e), field.element(f)]);

            prop_assert_eq!(&p1 + &p2, &p2 + &p1);
        }

        #[test]
        fn prop_poly_mul_commutative(a in 1u64..8, b in 1u64..8, c in 1u64..8, d in 1u64..8) {
            let field = Gf2mField::new(4, 0b10011);
            let p1 = Gf2mPoly_::new(vec![field.element(a), field.element(b)]);
            let p2 = Gf2mPoly_::new(vec![field.element(c), field.element(d)]);

            prop_assert_eq!(&p1 * &p2, &p2 * &p1);
        }

        #[test]
        fn prop_poly_div_rem_invariant(a in 1u64..8, b in 1u64..8, c in 1u64..8, d in 1u64..4) {
            let field = Gf2mField::new(4, 0b10011);
            let dividend = Gf2mPoly_::new(vec![field.element(a), field.element(b), field.element(c)]);
            let divisor = Gf2mPoly_::new(vec![field.element(d), field.element(1)]);

            let (q, r) = dividend.div_rem(&divisor);

            let check = &(&q * &divisor) + &r;
            prop_assert_eq!(check, dividend);

            if let Some(r_deg) = r.degree() {
                prop_assert!(r_deg < divisor.degree().unwrap());
            }
        }

        #[test]
        fn prop_poly_eval_add_distributive(a in 1u64..8, b in 1u64..8, x_val in 1u64..16) {
            let field = Gf2mField::new(4, 0b10011);
            let p1 = Gf2mPoly_::new(vec![field.element(a), field.element(1)]);
            let p2 = Gf2mPoly_::new(vec![field.element(b), field.element(1)]);
            let x = field.element(x_val);

            // `FieldPoly::eval` returns `x.zero_like()` on the zero polynomial,
            // so the cancellation-to-zero case needs no special handling.
            let left = (&p1 + &p2).eval(&x);
            let right = &p1.eval(&x) + &p2.eval(&x);

            prop_assert_eq!(left, right);
        }

        #[test]
        fn prop_poly_eval_mul_distributive(a in 1u64..8, b in 1u64..8, x_val in 1u64..16) {
            let field = Gf2mField::new(4, 0b10011);
            let p1 = Gf2mPoly_::new(vec![field.element(a), field.element(1)]);
            let p2 = Gf2mPoly_::new(vec![field.element(b), field.element(1)]);
            let x = field.element(x_val);

            let left = (&p1 * &p2).eval(&x);
            let right = &p1.eval(&x) * &p2.eval(&x);

            prop_assert_eq!(left, right);
        }

        #[test]
        fn prop_gcd_divides_both(a in 1u64..8, b in 1u64..8, c in 1u64..8, d in 1u64..8) {
            let field = Gf2mField::new(4, 0b10011);
            let p1 = Gf2mPoly_::new(vec![field.element(a), field.element(b), field.element(1)]);
            let p2 = Gf2mPoly_::new(vec![field.element(c), field.element(d), field.element(1)]);

            let gcd = p1.gcd(&p2);

            if !gcd.is_zero() && gcd.degree().is_some() {
                let (_, r1) = p1.div_rem(&gcd);
                let (_, r2) = p2.div_rem(&gcd);

                prop_assert!(r1.is_zero() || r1.degree() == Some(0) && r1.coeff(0).is_zero());
                prop_assert!(r2.is_zero() || r2.degree() == Some(0) && r2.coeff(0).is_zero());
            }
        }
    }

    mod reversed_conversion_proptests {
        use super::*;

        proptest! {
            #[test]
            fn prop_reversed_roundtrip(bytes in prop::collection::vec(any::<u8>(), 0..20)) {
                let field = Gf2mField::new(4, 0b10011);
                let bits = BitVec::from_bytes_le(&bytes);
                let len = bits.len();

                let poly = Gf2mPoly_::from_bitvec_reversed(&bits, &field);
                let roundtrip = poly.to_bitvec_reversed(len);

                prop_assert_eq!(bits.len(), roundtrip.len());
                for i in 0..len {
                    prop_assert_eq!(bits.get(i), roundtrip.get(i));
                }
            }

            #[test]
            fn prop_reversed_differs_from_standard_when_asymmetric(
                len in 2usize..20,
                seed in 0u64..256
            ) {
                let field = Gf2mField::new(4, 0b10011);

                let mut bits = BitVec::new();
                for i in 0..len {
                    bits.push_bit((i * seed as usize).is_multiple_of(3));
                }

                let is_palindrome = (0..len).all(|i| bits.get(i) == bits.get(len - 1 - i));
                if is_palindrome {
                    return Ok(());
                }

                let poly_std = Gf2mPoly_::from_bitvec(&bits, &field);
                let poly_rev = Gf2mPoly_::from_bitvec_reversed(&bits, &field);

                let differs = (0..=len).any(|i| {
                    poly_std.coeff(i).value() != poly_rev.coeff(i).value()
                });

                prop_assert!(differs, "Standard and reversed should differ for asymmetric patterns");
            }

            #[test]
            fn prop_reversed_preserves_degree_info(bytes in prop::collection::vec(any::<u8>(), 1..20)) {
                let field = Gf2mField::new(4, 0b10011);
                let bits = BitVec::from_bytes_le(&bytes);

                let lowest_set = (0..bits.len()).find(|&i| bits.get(i));

                let poly = Gf2mPoly_::from_bitvec_reversed(&bits, &field);

                if let Some(lowest) = lowest_set {
                    let expected_degree = bits.len() - 1 - lowest;
                    prop_assert_eq!(poly.degree(), Some(expected_degree));
                } else {
                    prop_assert!(poly.is_zero());
                }
            }

            #[test]
            fn prop_reversed_double_conversion_identity(
                deg in 0usize..20,
                seed in 1u64..256
            ) {
                let field = Gf2mField::new(4, 0b10011);

                let coeffs: Vec<_> = (0..=deg)
                    .map(|i| {
                        if (i as u64 * seed).is_multiple_of(3) {
                            field.one()
                        } else {
                            field.zero()
                        }
                    })
                    .collect();
                let poly1 = Gf2mPoly_::new(coeffs);

                let len = poly1.degree().map(|d| d + 1).unwrap_or(1);
                let bits = poly1.to_bitvec_reversed(len);
                let poly2 = Gf2mPoly_::from_bitvec_reversed(&bits, &field);

                prop_assert_eq!(poly1.degree(), poly2.degree());
                if let Some(d) = poly1.degree() {
                    for i in 0..=d {
                        prop_assert_eq!(poly1.coeff(i).value(), poly2.coeff(i).value());
                    }
                }
            }

            #[test]
            fn prop_reversed_bitvec_length_flexibility(
                bytes in prop::collection::vec(any::<u8>(), 1..10),
                extra_len in 0usize..10
            ) {
                let field = Gf2mField::new(4, 0b10011);
                let bits = BitVec::from_bytes_le(&bytes);

                let poly = Gf2mPoly_::from_bitvec_reversed(&bits, &field);
                let extended_len = bits.len() + extra_len;
                let extended_bits = poly.to_bitvec_reversed(extended_len);

                prop_assert_eq!(extended_bits.len(), extended_len);

                for i in 0..extra_len {
                    prop_assert!(!extended_bits.get(i),
                        "Extended bit {} should be zero", i);
                }

                for i in 0..bits.len() {
                    prop_assert_eq!(bits.get(i), extended_bits.get(extra_len + i),
                        "Original bit {} should be preserved", i);
                }
            }
        }
    }

    mod minimal_polynomial_proptests {
        use super::*;

        proptest! {
            #[test]
            fn minimal_polynomial_has_element_as_root(m in 2u32..=8, value in 0u64..256) {
                let field = match m {
                    2 => Gf2mField::new(2, 0b111),
                    3 => Gf2mField::new(3, 0b1011),
                    4 => Gf2mField::new(4, 0b10011),
                    5 => Gf2mField::new(5, 0b100101),
                    6 => Gf2mField::new(6, 0b1000011),
                    7 => Gf2mField::new(7, 0b10000011),
                    8 => Gf2mField::gf256(),
                    _ => return Ok(()),
                };

                let max_val = (1u64 << m) - 1;
                if value > max_val {
                    return Ok(());
                }

                let elem = field.element(value);
                let min_poly = elem.minimal_polynomial();
                let result = min_poly.eval(&elem);

                prop_assert!(result.is_zero(),
                    "Minimal polynomial must have element as root: m={}, value={}", m, value);
            }

            #[test]
            fn minimal_polynomial_degree_divides_m(m in 2u32..=8, value in 0u64..256) {
                let field = match m {
                    2 => Gf2mField::new(2, 0b111),
                    3 => Gf2mField::new(3, 0b1011),
                    4 => Gf2mField::new(4, 0b10011),
                    5 => Gf2mField::new(5, 0b100101),
                    6 => Gf2mField::new(6, 0b1000011),
                    7 => Gf2mField::new(7, 0b10000011),
                    8 => Gf2mField::gf256(),
                    _ => return Ok(()),
                };

                let max_val = (1u64 << m) - 1;
                if value > max_val {
                    return Ok(());
                }

                let elem = field.element(value);
                let min_poly = elem.minimal_polynomial();

                if let Some(deg) = min_poly.degree() {
                    prop_assert!(m % (deg as u32) == 0,
                        "Minimal polynomial degree {} must divide m={} for value={}",
                        deg, m, value);
                }
            }

            #[test]
            fn minimal_polynomial_is_monic(m in 2u32..=6, value in 0u64..64) {
                let field = match m {
                    2 => Gf2mField::new(2, 0b111),
                    3 => Gf2mField::new(3, 0b1011),
                    4 => Gf2mField::new(4, 0b10011),
                    5 => Gf2mField::new(5, 0b100101),
                    6 => Gf2mField::new(6, 0b1000011),
                    _ => return Ok(()),
                };

                let max_val = (1u64 << m) - 1;
                if value > max_val {
                    return Ok(());
                }

                let elem = field.element(value);
                let min_poly = elem.minimal_polynomial();

                if let Some(deg) = min_poly.degree() {
                    let leading = min_poly.coeff(deg);
                    prop_assert_eq!(leading.value(), 1,
                        "Minimal polynomial must be monic (leading coeff = 1)");
                }
            }

            #[test]
            fn prop_roundtrip_bitvec_poly_bitvec(bits in prop::collection::vec(any::<bool>(), 0..100)) {
                let mut bv = BitVec::new();
                for bit in &bits {
                    bv.push_bit(*bit);
                }
                let field = Gf2mField::gf256();

                let poly = Gf2mPoly_::from_bitvec(&bv, &field);
                let recovered = poly.to_bitvec(bv.len());

                prop_assert_eq!(bv.len(), recovered.len());
                for i in 0..bv.len() {
                    prop_assert_eq!(bv.get(i), recovered.get(i), "Bit {} mismatch", i);
                }
            }

            #[test]
            fn prop_to_bitvec_minimal_has_correct_length(coeffs in prop::collection::vec(0u64..16, 1..20)) {
                let field = Gf2mField::new(4, 0b10011);
                let elements: Vec<_> = coeffs.iter().map(|&c| field.element(c)).collect();
                let poly = Gf2mPoly_::new(elements);

                let bits = poly.to_bitvec_minimal();

                if let Some(deg) = poly.degree() {
                    prop_assert_eq!(bits.len(), deg + 1);
                } else {
                    prop_assert_eq!(bits.len(), 0);
                }
            }
        }
    }
}

mod generic_width_tests {
    use gf2_core::field::FiniteField;
    use gf2_core::gf2m::Gf2mField;

    #[test]
    fn test_mul_field_axioms_all_m_2_to_16() {
        use gf2_core::primitive_polys::PrimitivePolynomialDatabase;

        for m in 2..=16usize {
            let poly = PrimitivePolynomialDatabase::standard(m)
                .unwrap_or_else(|| panic!("no standard polynomial for m={m}"));
            let field = Gf2mField::new(m, poly);
            let order = 1u64 << m;
            let one = field.one();

            let elements: Vec<u64> = if m <= 8 {
                (0..order).collect()
            } else {
                let mut elems = vec![0, 1, 2, order - 1, order - 2];
                let mut rng = gf2_core::rng::Lcg::new(0xDEAD_BEEF_u64);
                for _ in 0..50 {
                    elems.push((rng.next_u64() >> 33) % order);
                }
                elems.sort_unstable();
                elems.dedup();
                elems
            };

            for &a_val in &elements {
                let a = field.element(a_val);
                assert_eq!(
                    (a.clone() * one.clone()).value(),
                    a_val,
                    "m={m}: {a_val} * 1 != {a_val}"
                );
                assert_eq!(
                    (one.clone() * a.clone()).value(),
                    a_val,
                    "m={m}: 1 * {a_val} != {a_val}"
                );
            }

            let zero = field.zero();
            for &a_val in &elements {
                let a = field.element(a_val);
                assert!(
                    (a.clone() * zero.clone()).is_zero(),
                    "m={m}: {a_val} * 0 != 0"
                );
            }

            let test_elems: Vec<u64> = if m <= 4 {
                (0..order).collect()
            } else if m <= 8 {
                let mut elems = vec![0, 1, 2, order - 1];
                let mut rng = gf2_core::rng::Lcg::new(0xCAFE_BABE_u64);
                for _ in 0..12 {
                    elems.push((rng.next_u64() >> 33) % order);
                }
                elems.sort_unstable();
                elems.dedup();
                elems
            } else {
                let mut elems = vec![0, 1, 2, order - 1];
                let mut rng = gf2_core::rng::Lcg::new(0xCAFE_BABE_u64);
                for _ in 0..20 {
                    elems.push((rng.next_u64() >> 33) % order);
                }
                elems.sort_unstable();
                elems.dedup();
                elems
            };

            for &a_val in &test_elems {
                for &b_val in &test_elems {
                    let a = field.element(a_val);
                    let b = field.element(b_val);

                    let ab = (a.clone() * b.clone()).value();
                    let ba = (b.clone() * a.clone()).value();
                    assert_eq!(ab, ba, "m={m}: {a_val}*{b_val} != {b_val}*{a_val}");

                    let c = one.clone();
                    let b_plus_c = b.clone() + c.clone();
                    let lhs = (a.clone() * b_plus_c).value();
                    let rhs = ((a.clone() * b.clone()) + (a.clone() * c)).value();
                    assert_eq!(
                        lhs, rhs,
                        "m={m}: {a_val}*({b_val}+1) != {a_val}*{b_val} + {a_val}*1"
                    );
                }
            }

            for &a_val in &elements {
                if a_val == 0 {
                    continue;
                }
                let a = field.element(a_val);
                let inv_a = a.inv().expect("nonzero element must have inverse");
                assert!((a * inv_a).is_one(), "m={m}: {a_val} * inv({a_val}) != 1");
            }
        }
    }
}

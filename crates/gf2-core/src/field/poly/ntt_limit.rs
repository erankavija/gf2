use super::{div_rem_auto_route, mul_fast, mul_fast_route, DivRemAutoRoute, MulFastRoute};
use crate::field::{FieldPoly, TwoAdicField};
use crate::gfp::Fp;
use std::sync::atomic::{AtomicBool, Ordering};

type F = Fp<769>;
const LIMIT: usize = 1 << F::TWO_ADICITY;
static USED_NTT: AtomicBool = AtomicBool::new(false);

// 769 - 1 = 3 · 256 and 7^128 = -1 mod 769.
impl TwoAdicField for F {
    const TWO_ADICITY: u32 = 8;

    fn two_adic_generator() -> Self {
        USED_NTT.store(true, Ordering::Relaxed);
        Self::new(7)
    }
}

fn ones(len: usize) -> FieldPoly<F> {
    FieldPoly::new(vec![F::new(1); len])
}

#[test]
fn direct_products_at_limit() {
    let a = ones(LIMIT - 1);
    let b = ones(2);
    let expected = &a * &b;
    assert_eq!(a.mul_ntt(&b), expected);
    assert_eq!(mul_fast(&a, &b), expected);
}

#[test]
#[should_panic(expected = "exceeds field two-adicity")]
fn direct_ntt_over_limit() {
    let _ = ones(LIMIT).mul_ntt(&ones(2));
}

#[test]
#[should_panic(expected = "exceeds field two-adicity")]
fn direct_fast_over_limit() {
    assert_eq!(mul_fast_route(LIMIT + 1), MulFastRoute::Ntt);
    let _ = mul_fast(&ones(LIMIT), &ones(2));
}

#[test]
#[should_panic(expected = "division by zero polynomial")]
fn automatic_division_by_zero() {
    let _ = ones(LIMIT + 1).div_rem_auto(&ones(0));
}

#[test]
fn inverse_series_across_limit() {
    // At precision 128 the correction for 1+x+x² gives a 257-term
    // product. For 1+x the first oversized product is f·g at precision 256.
    for (f, k) in [(ones(2), LIMIT), (ones(3), LIMIT), (ones(2), LIMIT + 1)] {
        let product = &f * &f.invert_series(k);
        assert_eq!(product.coeff(0), F::new(1));
        assert!((1..k).all(|i| product.coeff(i) == F::new(0)));
    }
}

#[test]
fn newton_quotient_product_over_limit() {
    // The reversed operands have length 129, though the dividend fits.
    let a = ones(LIMIT / 2 + 2);
    let b = ones(2);
    assert_eq!(a.div_rem_fast(&b), a.div_rem(&b));
}

#[test]
fn automatic_division_default_profile() {
    let n = super::DIV_REM_THRESHOLD.max(LIMIT + 1);
    let a = ones(n + 1);
    let b = ones(n);
    assert_eq!(div_rem_auto_route(a.len(), b.len()), DivRemAutoRoute::Fast);
    assert_eq!(a.div_rem_auto(&b), a.div_rem(&b));
}

#[cfg(feature = "tuning-profile")]
mod installed {
    use super::*;
    use crate::field::poly::{
        batch_evaluate_auto_route, batch_evaluate_subproduct_auto, BatchEvaluateRoute,
    };
    use crate::field::poly_interpolate::{
        interpolate_auto_two_adic, interpolate_fast_auto, interpolate_route, InterpolateRoute,
    };
    use crate::tuning;

    mod support {
        use crate as gf2_core;
        include!("../../../tests/support/core_tuning.rs");
    }

    fn check_remainder_product(profile: &str, expect_ntt: bool) {
        tuning::install(support::prepared_core_json(profile).unwrap()).unwrap();
        for n in [LIMIT, LIMIT + 1] {
            let a = ones(n);
            let b = FieldPoly::monomial(F::new(2), n - 1);
            assert_eq!(div_rem_auto_route(n, n), DivRemAutoRoute::Fast);
            // Quotient length one leaves only divisor · quotient eligible for an NTT.
            assert_eq!(a.div_rem_auto(&b), a.div_rem(&b));
            assert_eq!(
                USED_NTT.swap(false, Ordering::Relaxed),
                expect_ntt && n == LIMIT
            );
        }
    }

    fn tree_inputs() -> (FieldPoly<F>, Vec<F>) {
        let profile = r#"{"polynomial":{"div_rem_fast_min_len":1,"subproduct_min_len":1}}"#;
        tuning::install(support::prepared_core_json(profile).unwrap()).unwrap();
        let n = LIMIT + 1;
        assert_eq!(
            batch_evaluate_auto_route(n, n),
            BatchEvaluateRoute::SubproductTree
        );
        assert_eq!(div_rem_auto_route(n, n), DivRemAutoRoute::Fast);
        (ones(n), (0..n as u64).map(F::new).collect())
    }

    support::fresh_tuning_test!(
        automatic_division_partial_profile,
        {
            check_remainder_product(r#"{"polynomial":{"div_rem_fast_min_len":1}}"#, true);
        },
        automatic_division_ntt_disabled,
        {
            check_remainder_product(
                r#"{"polynomial":{"div_rem_fast_min_len":1,"karatsuba_max_out_len":257}}"#,
                false,
            );
        },
        remainder_tree_evaluation,
        {
            let (p, xs) = tree_inputs();
            let expected = p.eval_batch(&xs);
            assert_eq!(p.batch_evaluate_auto(&xs), expected);
            assert_eq!(batch_evaluate_subproduct_auto(&p, &xs), expected);
        },
        remainder_tree_interpolation,
        {
            let (p, xs) = tree_inputs();
            assert_eq!(
                interpolate_route(xs.len()),
                InterpolateRoute::SubproductTree
            );
            let points: Vec<_> = xs.into_iter().map(|x| (x, p.eval(&x))).collect();
            assert_eq!(interpolate_auto_two_adic(&points).unwrap(), p);
            assert_eq!(interpolate_fast_auto(&points).unwrap(), p);
        }
    );
}

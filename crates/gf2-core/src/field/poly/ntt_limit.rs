use super::{
    div_rem_auto_route, mul_two_adic, mul_two_adic_route, DivRemAutoRoute, MulTwoAdicRoute,
};
use crate::field::poly::batch_evaluate_subproduct_two_adic;
use crate::field::poly_interpolate::{
    interpolate_barycentric, interpolate_fast_two_adic, interpolate_two_adic,
};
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

// 17 - 1 = 2^4, so a transform at the limit spans the whole multiplicative
// group, and the 17 field elements are one more than the limit.
type G = Fp<17>;
const G_LIMIT: usize = 1 << G::TWO_ADICITY;
static USED_NTT_17: AtomicBool = AtomicBool::new(false);

// 3^8 = -1 mod 17.
impl TwoAdicField for G {
    const TWO_ADICITY: u32 = 4;

    fn two_adic_generator() -> Self {
        USED_NTT_17.store(true, Ordering::Relaxed);
        Self::new(3)
    }
}

// 7681 - 1 = 15 · 2^9, so the limit 512 holds the default ceiling and the
// first output lengths above it.
type H = Fp<7681>;
const H_LIMIT: usize = 1 << H::TWO_ADICITY;
static USED_NTT_7681: AtomicBool = AtomicBool::new(false);

// 7146 = 17^15 and 7146^256 = -1 mod 7681.
impl TwoAdicField for H {
    const TWO_ADICITY: u32 = 9;

    fn two_adic_generator() -> Self {
        USED_NTT_7681.store(true, Ordering::Relaxed);
        Self::new(7146)
    }
}

/// Reports and clears whether a transform over `Fp<P>` ran since the last call.
fn take_used<const P: u64>() -> bool {
    match P {
        769 => USED_NTT.swap(false, Ordering::Relaxed),
        17 => USED_NTT_17.swap(false, Ordering::Relaxed),
        7681 => USED_NTT_7681.swap(false, Ordering::Relaxed),
        _ => unreachable!("no observed transform for Fp<{P}>"),
    }
}

fn ones(len: usize) -> FieldPoly<F> {
    FieldPoly::new(vec![F::new(1); len])
}

/// Schoolbook arithmetic on residues in `[0, p)`, independent of `FieldPoly`.
mod oracle {
    pub fn trim(mut v: Vec<u64>) -> Vec<u64> {
        while v.last() == Some(&0) {
            v.pop();
        }
        v
    }

    pub fn mul(a: &[u64], b: &[u64], p: u64) -> Vec<u64> {
        if a.is_empty() || b.is_empty() {
            return Vec::new();
        }
        let mut out = vec![0; a.len() + b.len() - 1];
        for (i, x) in a.iter().enumerate() {
            for (j, y) in b.iter().enumerate() {
                out[i + j] = (out[i + j] + x * y) % p;
            }
        }
        trim(out)
    }

    fn inv(x: u64, p: u64) -> u64 {
        let (mut base, mut exp, mut acc) = (x % p, p - 2, 1);
        while exp > 0 {
            if exp & 1 == 1 {
                acc = acc * base % p;
            }
            base = base * base % p;
            exp >>= 1;
        }
        acc
    }

    pub fn div_rem(a: &[u64], b: &[u64], p: u64) -> (Vec<u64>, Vec<u64>) {
        let b = trim(b.to_vec());
        let mut r = trim(a.to_vec());
        if r.len() < b.len() {
            return (Vec::new(), r);
        }
        let lead_inv = inv(*b.last().unwrap(), p);
        let mut q = vec![0; r.len() - b.len() + 1];
        for shift in (0..q.len()).rev() {
            let c = r[shift + b.len() - 1] * lead_inv % p;
            q[shift] = c;
            for (i, bi) in b.iter().enumerate() {
                r[shift + i] = (r[shift + i] + p - c * bi % p) % p;
            }
        }
        (trim(q), trim(r))
    }

    pub fn eval(a: &[u64], x: u64, p: u64) -> u64 {
        a.iter().rev().fold(0, |acc, c| (acc * x + c) % p)
    }
}

fn poly<const P: u64>(coeffs: &[u64]) -> FieldPoly<Fp<P>> {
    FieldPoly::new(coeffs.iter().map(|&c| Fp::new(c)).collect())
}

fn raw<const P: u64>(p: &FieldPoly<Fp<P>>) -> Vec<u64> {
    p.iter().map(|c| c.value()).collect()
}

/// Deterministic coefficients with nonzero constant and leading terms.
fn coeffs<const P: u64>(len: usize, seed: u64) -> Vec<u64> {
    let mut rng = crate::rng::Lcg::new(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    let mut out: Vec<u64> = (0..len).map(|_| (rng.next_u64() >> 33) % P).collect();
    if let Some(first) = out.first_mut() {
        *first = (*first).max(1);
    }
    if let Some(last) = out.last_mut() {
        *last = (*last).max(1);
    }
    out
}

/// Lengths straddling one and two transform limits, and the default
/// `mul_two_adic` ceiling.
fn lengths(limit: usize) -> Vec<usize> {
    let mut lens = vec![1, 2, 3, limit / 2, limit / 2 + 1, limit - 1, limit];
    lens.extend([limit + 1, limit + 2, 2 * limit - 1, 2 * limit + 1]);
    lens.push(2 * super::NTT_THRESHOLD + 1);
    lens
}

/// Asserts `f · g ≡ 1 (mod x^k)` and `deg g < k`.
fn assert_series_inverse<const P: u64>(f: &[u64], g: &FieldPoly<Fp<P>>, k: usize) {
    assert!(g.len() <= k);
    let fg = oracle::mul(f, &raw(g), P);
    assert_eq!(fg.first(), Some(&1), "f·g ≢ 1 at k = {k}");
    assert!(fg.iter().take(k).skip(1).all(|&c| c == 0), "k = {k}");
}

/// Checks `invert_series`, `div_rem_fast` and `div_rem_auto` against the
/// schoolbook oracle at lengths around the field's transform limit.
fn check_newton<const P: u64>(limit: usize)
where
    Fp<P>: TwoAdicField,
{
    let lens = lengths(limit);
    for (seed, &k) in lens.iter().enumerate() {
        for flen in [1, 2, 3, k] {
            let f = coeffs::<P>(flen, seed as u64);
            assert_series_inverse(&f, &poly::<P>(&f).invert_series(k), k);
        }
    }
    for (seed, &n) in lens.iter().enumerate() {
        for &m in &lens {
            let a = coeffs::<P>(n, 2 * seed as u64);
            let b = coeffs::<P>(m, 2 * seed as u64 + 1);
            let expected = oracle::div_rem(&a, &b, P);
            let (pa, pb) = (poly::<P>(&a), poly::<P>(&b));
            for (q, r) in [pa.div_rem_fast(&pb), pa.div_rem_auto(&pb)] {
                assert_eq!((raw(&q), raw(&r)), expected, "{n} / {m}");
            }
        }
    }
}

/// Checks two-adic evaluation and interpolation against Horner and the
/// barycentric interpolator, with `n` points and a `2n`-term polynomial.
fn check_tree<const P: u64>(n: usize)
where
    Fp<P>: TwoAdicField,
{
    let xs: Vec<u64> = (0..n as u64).map(|i| (3 * i + 1) % P).collect();
    let points: Vec<Fp<P>> = xs.iter().map(|&x| Fp::new(x)).collect();
    let c = coeffs::<P>(2 * n, n as u64);
    let expected: Vec<u64> = xs.iter().map(|&x| oracle::eval(&c, x, P)).collect();
    let p = poly::<P>(&c);
    let values = |v: Vec<Fp<P>>| v.into_iter().map(|y| y.value()).collect::<Vec<_>>();
    assert_eq!(values(p.batch_evaluate_two_adic(&points)), expected);
    assert_eq!(
        values(batch_evaluate_subproduct_two_adic(&p, &points)),
        expected
    );

    let ys = coeffs::<P>(n, n as u64 + 1);
    let samples: Vec<(Fp<P>, Fp<P>)> = points
        .iter()
        .zip(&ys)
        .map(|(&x, &y)| (x, Fp::new(y)))
        .collect();
    let reference = interpolate_barycentric(&samples).unwrap();
    for l in [
        interpolate_two_adic(&samples).unwrap(),
        interpolate_fast_two_adic(&samples).unwrap(),
    ] {
        assert_eq!(l, reference);
        assert!(l.len() <= n);
        let at: Vec<u64> = xs.iter().map(|&x| oracle::eval(&raw(&l), x, P)).collect();
        assert_eq!(at, ys);
    }
}

#[test]
fn direct_products_at_limit() {
    let a = ones(LIMIT - 1);
    let b = ones(2);
    let expected = &a * &b;
    assert_eq!(a.mul_ntt(&b), expected);
    assert_eq!(mul_two_adic(&a, &b), expected);
}

#[test]
fn small_field_direct_products_up_to_limit() {
    for out_len in 1..=G_LIMIT {
        for lhs_len in 1..=out_len {
            let a = coeffs::<17>(lhs_len, out_len as u64);
            let b = coeffs::<17>(out_len + 1 - lhs_len, lhs_len as u64);
            let expected = oracle::mul(&a, &b, 17);
            let (pa, pb) = (poly::<17>(&a), poly::<17>(&b));
            assert_eq!(raw(&pa.mul_ntt(&pb)), expected);
            assert_eq!(raw(&mul_two_adic(&pa, &pb)), expected);
        }
    }
}

#[test]
#[should_panic(expected = "exceeds field two-adicity")]
fn direct_ntt_over_limit() {
    let _ = ones(LIMIT).mul_ntt(&ones(2));
}

#[test]
#[should_panic(expected = "exceeds field two-adicity")]
fn small_field_direct_ntt_over_limit() {
    let _ = poly::<17>(&[1; G_LIMIT]).mul_ntt(&poly::<17>(&[1, 1]));
}

/// Checks `mul_two_adic` against `mul` and the oracle at `out_len`, whose NTT arm
/// exceeds the field's transform limit.
fn check_fast_fallback<const P: u64>(out_len: usize)
where
    Fp<P>: TwoAdicField,
{
    assert_eq!(mul_two_adic_route(out_len), MulTwoAdicRoute::Ntt);
    assert!(out_len.next_power_of_two().trailing_zeros() > Fp::<P>::TWO_ADICITY);
    for lhs_len in [1, 2, out_len / 2] {
        let a = coeffs::<P>(lhs_len, out_len as u64);
        let b = coeffs::<P>(out_len + 1 - lhs_len, lhs_len as u64);
        let (pa, pb) = (poly::<P>(&a), poly::<P>(&b));
        let product = mul_two_adic(&pa, &pb);
        assert_eq!(raw(&product), oracle::mul(&a, &b, P));
        assert_eq!(product, pa.mul(&pb));
    }
}

#[test]
fn default_ceiling_takes_karatsuba_through_383() {
    assert_eq!(mul_two_adic_route(383), MulTwoAdicRoute::Karatsuba);
    assert_eq!(mul_two_adic_route(384), MulTwoAdicRoute::Ntt);
    const { assert!(H_LIMIT >= 384) };
    for out_len in [383, 384, 385] {
        for lhs_len in [1, out_len / 2] {
            let a = coeffs::<7681>(lhs_len, out_len as u64);
            let b = coeffs::<7681>(out_len + 1 - lhs_len, lhs_len as u64);
            take_used::<7681>();
            let product = mul_two_adic(&poly::<7681>(&a), &poly::<7681>(&b));
            assert_eq!(raw(&product), oracle::mul(&a, &b, 7681));
            assert_eq!(take_used::<7681>(), out_len > 383, "{out_len}");
        }
    }
}

#[test]
fn fast_products_past_limit_fall_back_to_mul() {
    check_fast_fallback::<769>(super::NTT_THRESHOLD.max(LIMIT) + 1);
    check_fast_fallback::<17>(super::NTT_THRESHOLD + 1);
}

#[test]
#[should_panic(expected = "division by zero polynomial")]
fn automatic_division_by_zero() {
    let _ = ones(LIMIT + 1).div_rem_auto(&ones(0));
}

#[test]
#[should_panic(expected = "division by zero polynomial")]
fn automatic_division_of_zero_by_zero() {
    let _ = ones(0).div_rem_auto(&ones(0));
}

#[test]
#[should_panic(expected = "division by zero polynomial")]
fn fast_division_by_zero() {
    let _ = ones(LIMIT + 1).div_rem_fast(&ones(0));
}

/// Newton products just past the GF(769) limit, which take the transform
/// arm when the `mul_two_adic` ceiling lies below 257.
fn check_newton_products_over_limit() {
    // At precision 128 the correction for 1+x+x² gives a 257-term
    // product. For 1+x the first oversized product is f·g at precision 256.
    for (f, k) in [(ones(2), LIMIT), (ones(3), LIMIT), (ones(2), LIMIT + 1)] {
        let product = &f * &f.invert_series(k);
        assert_eq!(product.coeff(0), F::new(1));
        assert!((1..k).all(|i| product.coeff(i) == F::new(0)));
    }
    // The reversed operands have length 129, though the dividend fits.
    let a = ones(LIMIT / 2 + 2);
    let b = ones(2);
    assert_eq!(a.div_rem_fast(&b), a.div_rem(&b));
}

#[test]
fn newton_products_over_limit() {
    check_newton_products_over_limit();
}

#[test]
fn automatic_division_default_profile() {
    let n = super::DIV_REM_THRESHOLD.max(LIMIT + 1);
    let a = ones(n + 1);
    let b = ones(n);
    assert_eq!(div_rem_auto_route(a.len(), b.len()), DivRemAutoRoute::Fast);
    assert_eq!(a.div_rem_auto(&b), a.div_rem(&b));
}

#[test]
fn newton_paths_match_oracle_across_limits() {
    check_newton::<17>(G_LIMIT);
    check_newton::<769>(LIMIT);
}

#[test]
fn evaluation_and_interpolation_match_oracle() {
    // Every element of GF(17) is a sample point.
    for n in [1, 2, G_LIMIT, G_LIMIT + 1] {
        check_tree::<17>(n);
    }
    for n in [LIMIT / 2 + 1, LIMIT + 1] {
        check_tree::<769>(n);
    }
}

#[cfg(feature = "tuning-profile")]
mod installed {
    use super::*;
    use crate::field::poly::{
        batch_evaluate_route, mul_route, BatchEvaluateRoute, MulRoute, DIV_REM_THRESHOLD,
        NTT_THRESHOLD, SUBPRODUCT_THRESHOLD,
    };
    use crate::field::poly_interpolate::{interpolate_route, InterpolateRoute};
    use crate::tuning::{self, CoreSelectors};

    mod support {
        use crate as gf2_core;
        include!("../../../tests/support/core_tuning.rs");
    }

    fn install(profile: &str) {
        tuning::install(support::prepared_core_json(profile).unwrap()).unwrap();
    }

    fn check_remainder_product(profile: &str, expect_ntt: bool) {
        install(profile);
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
        install(profile);
        let n = LIMIT + 1;
        assert_eq!(
            batch_evaluate_route(n, n),
            BatchEvaluateRoute::SubproductTree
        );
        assert_eq!(div_rem_auto_route(n, n), DivRemAutoRoute::Fast);
        (ones(n), (0..n as u64).map(F::new).collect())
    }

    /// Checks the observed `mul_two_adic` arm on each side of `ceiling` in GF(7681),
    /// and the fallback to `mul` in GF(17) when the NTT arm exceeds its limit.
    fn check_mul_two_adic_arms(ceiling: usize) {
        assert!(ceiling + 2 <= H_LIMIT);
        for out_len in [ceiling.max(1), ceiling + 1, ceiling + 2] {
            let (a, b) = (poly::<7681>(&[1]), poly::<7681>(&vec![1; out_len]));
            let expected = oracle::mul(&[1], &vec![1; out_len], 7681);
            take_used::<7681>();
            assert_eq!(raw(&mul_two_adic(&a, &b)), expected);
            let ntt = mul_two_adic_route(out_len) == MulTwoAdicRoute::Ntt;
            assert_eq!(ntt, out_len > ceiling);
            // A length-one transform is the identity and needs no root.
            assert_eq!(take_used::<7681>(), ntt && out_len > 1, "{out_len}");
        }
        let over = G_LIMIT.max(ceiling) + 1;
        let (a, b) = (poly::<17>(&[1]), poly::<17>(&vec![1; over]));
        take_used::<17>();
        assert_eq!(mul_two_adic_route(over), MulTwoAdicRoute::Ntt);
        assert_eq!(
            raw(&mul_two_adic(&a, &b)),
            oracle::mul(&[1], &vec![1; over], 17)
        );
        assert!(!take_used::<17>());
    }

    support::fresh_tuning_test!(
        automatic_division_partial_profile,
        {
            // The default ceiling exceeds the 256-term remainder product.
            check_remainder_product(r#"{"polynomial":{"div_rem_fast_min_len":1}}"#, false);
        },
        automatic_division_ntt_enabled,
        {
            check_remainder_product(
                r#"{"polynomial":{"div_rem_fast_min_len":1,"karatsuba_max_out_len":128}}"#,
                true,
            );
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
            assert_eq!(p.batch_evaluate_two_adic(&xs), expected);
            assert_eq!(batch_evaluate_subproduct_two_adic(&p, &xs), expected);
        },
        remainder_tree_interpolation,
        {
            let (p, xs) = tree_inputs();
            assert_eq!(
                interpolate_route(xs.len()),
                InterpolateRoute::SubproductTree
            );
            let points: Vec<_> = xs.into_iter().map(|x| (x, p.eval(&x))).collect();
            assert_eq!(interpolate_two_adic(&points).unwrap(), p);
            assert_eq!(interpolate_fast_two_adic(&points).unwrap(), p);
        },
        newton_products_over_limit_below_ceiling,
        {
            install(r#"{"polynomial":{"karatsuba_max_out_len":128}}"#);
            check_newton_products_over_limit();
            check_newton::<769>(LIMIT);
            assert!(take_used::<769>());
        },
        omitted_profile_routes,
        {
            assert_eq!(
                tuning::active().polynomial(),
                &CoreSelectors::CONSERVATIVE.polynomial
            );
            check_mul_two_adic_arms(NTT_THRESHOLD);
            // Newton products in GF(17) above the ceiling request a transform
            // beyond the limit and fall back.
            check_newton::<17>(G_LIMIT);
            assert!(!take_used::<17>());
            let k = NTT_THRESHOLD + 2;
            let inverse = poly::<7681>(&[1, 1]).invert_series(k);
            assert_series_inverse(&[1, 1], &inverse, k);
            assert!(take_used::<7681>());
            assert_eq!(
                div_rem_auto_route(DIV_REM_THRESHOLD - 1, DIV_REM_THRESHOLD),
                DivRemAutoRoute::Schoolbook
            );
            assert_eq!(
                batch_evaluate_route(SUBPRODUCT_THRESHOLD, SUBPRODUCT_THRESHOLD - 1),
                BatchEvaluateRoute::Horner
            );
        },
        partial_profile_routes,
        {
            install(r#"{"polynomial":{"karatsuba_max_out_len":0}}"#);
            let polynomial = tuning::active().polynomial().clone();
            let conservative = &CoreSelectors::CONSERVATIVE.polynomial;
            assert_eq!(polynomial.karatsuba_max_out_len(), 0);
            assert_eq!(
                polynomial.karatsuba_min_degree(),
                conservative.karatsuba_min_degree()
            );
            assert_eq!(
                polynomial.div_rem_fast_min_len(),
                conservative.div_rem_fast_min_len()
            );
            assert_eq!(
                polynomial.subproduct_min_len(),
                conservative.subproduct_min_len()
            );
            check_mul_two_adic_arms(0);
            // Every fitting Newton product in GF(17) now takes the transform.
            check_newton::<17>(G_LIMIT);
            assert!(take_used::<17>());
            check_tree::<17>(G_LIMIT + 1);
        },
        explicit_profile_routes,
        {
            install(
                r#"{"polynomial":{"karatsuba_min_degree":1,"karatsuba_max_out_len":0,
                "div_rem_fast_min_len":1,"subproduct_min_len":1}}"#,
            );
            assert_eq!(mul_route(0, 1), MulRoute::Schoolbook);
            assert_eq!(mul_route(1, 1), MulRoute::Karatsuba);
            assert_eq!(div_rem_auto_route(0, 1), DivRemAutoRoute::Schoolbook);
            assert_eq!(div_rem_auto_route(1, 1), DivRemAutoRoute::Fast);
            assert_eq!(
                batch_evaluate_route(1, 1),
                BatchEvaluateRoute::SubproductTree
            );
            assert_eq!(batch_evaluate_route(1, 0), BatchEvaluateRoute::Horner);
            assert_eq!(interpolate_route(1), InterpolateRoute::Barycentric);
            assert_eq!(interpolate_route(2), InterpolateRoute::SubproductTree);
            check_mul_two_adic_arms(0);
            check_newton::<17>(G_LIMIT);
            assert!(take_used::<17>());
            check_newton::<769>(LIMIT);
            assert!(take_used::<769>());
            for n in [1, 2, G_LIMIT, G_LIMIT + 1] {
                check_tree::<17>(n);
            }
            check_tree::<769>(LIMIT + 1);
            assert!(take_used::<769>());
            // Only the two-adic tree transforms: the generic tree and the
            // barycentric form never do.
            let points: Vec<_> = (0..17).map(|i| (F::new(i), F::new(3 * i + 1))).collect();
            let reference = interpolate_barycentric(&points).unwrap();
            take_used::<769>();
            assert_eq!(interpolate_two_adic(&points).unwrap(), reference);
            assert!(
                take_used::<769>(),
                "interpolate_two_adic took another route"
            );
            // Empty inputs stay on their total paths.
            assert!(poly::<17>(&[1, 2]).batch_evaluate_two_adic(&[]).is_empty());
            assert_eq!(interpolate_two_adic::<G>(&[]).unwrap(), poly::<17>(&[]));
            assert_eq!(
                poly::<17>(&[]).div_rem_auto(&poly::<17>(&[1, 1])),
                (poly::<17>(&[]), poly::<17>(&[]))
            );
        },
        explicit_profile_without_transforms,
        {
            install(
                r#"{"polynomial":{"karatsuba_min_degree":32,
                "karatsuba_max_out_len":18446744073709551615,
                "div_rem_fast_min_len":1,"subproduct_min_len":1}}"#,
            );
            assert_eq!(mul_route(31, 32), MulRoute::Schoolbook);
            assert_eq!(mul_two_adic_route(usize::MAX), MulTwoAdicRoute::Karatsuba);
            take_used::<17>();
            take_used::<769>();
            check_newton::<17>(G_LIMIT);
            check_newton::<769>(LIMIT);
            check_tree::<17>(G_LIMIT + 1);
            check_tree::<769>(LIMIT + 1);
            assert!(!take_used::<17>());
            assert!(!take_used::<769>());
        }
    );
}

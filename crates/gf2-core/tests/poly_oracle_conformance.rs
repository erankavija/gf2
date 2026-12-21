//! Every public polynomial product, division and evaluation entry point
//! against the integer oracle of `support/poly_oracle.rs` on the shared
//! inventory of `support/poly_cases.rs`.
//!
//! Each failure message carries the automatic-route reporters for the case.
//! The tests record routes and assert none, so a change of automatic route
//! leaves them valid.

#[path = "support/poly_cases.rs"]
mod cases;

use cases::oracle;
use cases::{
    DivisionCase, EvaluationCase, FieldSpec, InterpolationCase, ProductCase, ProductListCase,
    SeriesCase,
};
use gf2_core::field::matrix::FieldMatrix;
use gf2_core::field::poly::{
    batch_evaluate_auto_route, batch_evaluate_route, batch_evaluate_subproduct,
    batch_evaluate_subproduct_auto, build_subproduct_tree, div_rem_auto_route, mul_fast,
    mul_fast_route, mul_route,
};
use gf2_core::field::poly_interpolate::{
    interpolate, interpolate_auto, interpolate_auto_two_adic, interpolate_fast,
    interpolate_fast_auto, interpolate_route, InterpolationError,
};
use gf2_core::field::two_adic::{BABYBEAR_P, KOALABEAR_P};
use gf2_core::field::{ntt_inplace, FieldPoly, FiniteField, TwoAdicField};
use gf2_core::gfp::Fp;
use std::ops::RangeInclusive;
use std::panic::{catch_unwind, AssertUnwindSafe};

/// A prime field the oracle models.
trait OracleField: FiniteField {
    const NAME: &'static str;
    /// The case parameters. The transform limit of a [`TwoAdicField`] is
    /// `TWO_ADICITY`; a field of small two-adicity joins the structured
    /// cases through this value.
    const SPEC: FieldSpec;
    fn lift(v: u64) -> Self;
    fn residue(&self) -> u64;
}

macro_rules! oracle_field {
    ($name:literal, $p:expr, $limit:expr) => {
        impl OracleField for Fp<{ $p }> {
            const NAME: &'static str = $name;
            const SPEC: FieldSpec = FieldSpec {
                p: $p,
                transform_log2: $limit,
            };
            fn lift(v: u64) -> Self {
                Fp::new(v)
            }
            fn residue(&self) -> u64 {
                self.value()
            }
        }
    };
}

oracle_field!(
    "Fp<65537>",
    65537,
    Some(<Fp<65537> as TwoAdicField>::TWO_ADICITY)
);
oracle_field!(
    "BabyBear",
    BABYBEAR_P,
    Some(<Fp<{ BABYBEAR_P }> as TwoAdicField>::TWO_ADICITY)
);
oracle_field!(
    "KoalaBear",
    KOALABEAR_P,
    Some(<Fp<{ KOALABEAR_P }> as TwoAdicField>::TWO_ADICITY)
);
oracle_field!("Fp<65521>", 65521, None);

fn poly<F: OracleField>(v: &[u64]) -> FieldPoly<F> {
    FieldPoly::new(v.iter().map(|&c| F::lift(c)).collect())
}

fn residues<F: OracleField>(f: &FieldPoly<F>) -> Vec<u64> {
    f.iter().map(OracleField::residue).collect()
}

fn values<F: OracleField>(v: &[F]) -> Vec<u64> {
    v.iter().map(OracleField::residue).collect()
}

fn lift_all<F: OracleField>(v: &[u64]) -> Vec<F> {
    v.iter().map(|&c| F::lift(c)).collect()
}

fn panics(f: impl FnOnce()) -> bool {
    catch_unwind(AssertUnwindSafe(f)).is_err()
}

/// The automatic-route reporters for operand lengths `lhs` and `rhs`.
fn routes(lhs: usize, rhs: usize) -> String {
    let nonzero = lhs > 0 && rhs > 0;
    let mul = if nonzero {
        format!("{:?}", mul_route(lhs - 1, rhs - 1))
    } else {
        "-".into()
    };
    let out = if nonzero { lhs + rhs - 1 } else { 0 };
    format!(
        "mul_route={mul} mul_fast_route={:?} div_rem_auto_route={:?} \
         batch_evaluate_route={:?} batch_evaluate_auto_route={:?} interpolate_route={:?}",
        mul_fast_route(out),
        div_rem_auto_route(lhs, rhs),
        batch_evaluate_route(lhs, rhs),
        batch_evaluate_auto_route(lhs, rhs),
        interpolate_route(rhs),
    )
}

fn context<F: OracleField>(case: &str, lhs: usize, rhs: usize) -> String {
    format!(
        "{} {case} [lengths {lhs}, {rhs}; {}]",
        F::NAME,
        routes(lhs, rhs)
    )
}

/// The padded transform exponent of a product of output length `out`.
fn transform_log2(out: usize) -> u32 {
    out.next_power_of_two().trailing_zeros()
}

fn exceeds_limit<F: TwoAdicField>(out: usize) -> bool {
    transform_log2(out) > F::TWO_ADICITY
}

fn products_generic<F: OracleField>(cases: &[ProductCase]) {
    let p = F::SPEC.p;
    for c in cases {
        let ctx = context::<F>(&c.name, c.a.len(), c.b.len());
        let want = oracle::mul(p, &c.a, &c.b);
        let (a, b) = (poly::<F>(&c.a), poly::<F>(&c.b));
        assert_eq!(residues(&a.mul(&b)), want, "mul: {ctx}");
        assert_eq!(residues(&(&a * &b)), want, "&a * &b: {ctx}");
        assert_eq!(residues(&(a.clone() * &b)), want, "a * &b: {ctx}");
        assert_eq!(residues(&(&a * b.clone())), want, "&a * b: {ctx}");
        assert_eq!(residues(&(a.clone() * b.clone())), want, "a * b: {ctx}");
        let pair = [a.clone(), b.clone()];
        assert_eq!(residues(&FieldPoly::product(&pair)), want, "product: {ctx}");
        assert_eq!(
            residues(&FieldPoly::batch_mul(&pair)),
            want,
            "batch_mul: {ctx}"
        );
        assert_eq!(
            residues(&FieldPoly::batch_mul_with_field(&F::lift(0), &pair)),
            want,
            "batch_mul_with_field: {ctx}"
        );
        for s in [0, 1, p - 1, c.a.len() as u64 + 2] {
            let want = oracle::mul(p, &c.a, &oracle::trim(vec![s]));
            assert_eq!(
                residues(&a.mul_scalar(&F::lift(s))),
                want,
                "mul_scalar {s}: {ctx}"
            );
            let mut scaled = a.clone();
            scaled.scale(&F::lift(s));
            assert_eq!(residues(&scaled), want, "scale {s}: {ctx}");
        }
    }
}

fn products_two_adic<F: OracleField + TwoAdicField>(cases: &[ProductCase]) {
    let p = F::SPEC.p;
    for c in cases {
        let ctx = context::<F>(&c.name, c.a.len(), c.b.len());
        let want = oracle::mul(p, &c.a, &c.b);
        let (a, b) = (poly::<F>(&c.a), poly::<F>(&c.b));
        let past_limit = exceeds_limit::<F>(c.out_len());
        if past_limit {
            assert!(panics(|| drop(a.mul_ntt(&b))), "mul_ntt past limit: {ctx}");
        } else {
            assert_eq!(residues(&a.mul_ntt(&b)), want, "mul_ntt: {ctx}");
        }
        // `mul_fast` documents a panic when its NTT arm exceeds the limit;
        // any result it returns is checked.
        match catch_unwind(AssertUnwindSafe(|| mul_fast(&a, &b))) {
            Ok(got) => assert_eq!(residues(&got), want, "mul_fast: {ctx}"),
            Err(_) => assert!(past_limit, "mul_fast panicked within limit: {ctx}"),
        }
        // A transform shorter than the product folds it cyclically.
        if !c.a.is_empty() && !c.b.is_empty() {
            let n = c.a.len().max(c.b.len()).next_power_of_two();
            if transform_log2(n) <= F::TWO_ADICITY {
                assert_eq!(
                    values(&ntt_cyclic::<F>(&c.a, &c.b, n)),
                    oracle::cyclic_mul(p, &c.a, &c.b, n),
                    "ntt_inplace cyclic length {n}: {ctx}"
                );
            }
        }
    }
}

/// `a · b mod (x^n − 1)` through forward transforms, a pointwise product,
/// the inverse transform and the `n^{-1}` scale.
fn ntt_cyclic<F: OracleField + TwoAdicField>(a: &[u64], b: &[u64], n: usize) -> Vec<F> {
    let pad = |v: &[u64]| {
        let mut w = lift_all::<F>(v);
        w.resize(n, F::lift(0));
        w
    };
    let (mut x, mut y) = (pad(a), pad(b));
    ntt_inplace(&mut x, false);
    ntt_inplace(&mut y, false);
    for (u, v) in x.iter_mut().zip(&y) {
        *u = u.clone() * v.clone();
    }
    ntt_inplace(&mut x, true);
    let n_inv = F::lift(oracle::inv(F::SPEC.p, n as u64));
    let mut out: Vec<F> = x.into_iter().map(|u| u * n_inv.clone()).collect();
    while out.last().is_some_and(|u| u.residue() == 0) {
        out.pop();
    }
    out
}

fn product_lists<F: OracleField>(cases: &[ProductListCase], roots: &[Vec<u64>]) {
    let p = F::SPEC.p;
    for c in cases {
        let ctx = format!("{} {}", F::NAME, c.name);
        let want = c
            .factors
            .iter()
            .fold(vec![1], |acc, f| oracle::mul(p, &acc, f));
        let factors: Vec<FieldPoly<F>> = c.factors.iter().map(|f| poly(f)).collect();
        assert_eq!(
            residues(&FieldPoly::product(&factors)),
            want,
            "product: {ctx}"
        );
        assert_eq!(
            residues(&FieldPoly::batch_mul(&factors)),
            want,
            "batch_mul: {ctx}"
        );
        assert_eq!(
            residues(&FieldPoly::batch_mul_with_field(&F::lift(0), &factors)),
            want,
            "batch_mul_with_field: {ctx}"
        );
    }
    assert_eq!(
        residues(&FieldPoly::<F>::batch_mul_with_field(&F::lift(0), &[])),
        vec![1],
        "{} batch_mul_with_field of no factors",
        F::NAME
    );
    for r in roots {
        let ctx = format!("{} {} roots", F::NAME, r.len());
        let want = oracle::from_roots(p, r);
        let points = lift_all::<F>(r);
        assert_eq!(
            residues(&FieldPoly::from_roots(&points)),
            want,
            "from_roots: {ctx}"
        );
        let tree = build_subproduct_tree(&points);
        assert_eq!(tree[0].len(), r.len(), "subproduct leaves: {ctx}");
        for (leaf, &x) in tree[0].iter().zip(r) {
            assert_eq!(
                residues(leaf),
                oracle::from_roots(p, &[x]),
                "subproduct leaf: {ctx}"
            );
        }
        let root = tree.last().unwrap();
        assert_eq!(root.len(), 1, "subproduct root count: {ctx}");
        assert_eq!(residues(&root[0]), want, "subproduct root: {ctx}");
    }
}

fn divisions_generic<F: OracleField>(cases: &[DivisionCase]) {
    let p = F::SPEC.p;
    for c in cases {
        let ctx = context::<F>(&c.name, c.dividend.len(), c.divisor.len());
        let want = oracle::div_rem(p, &c.dividend, &c.divisor);
        let (a, b) = (poly::<F>(&c.dividend), poly::<F>(&c.divisor));
        let (q, r) = a.div_rem(&b);
        assert_eq!((residues(&q), residues(&r)), want, "div_rem: {ctx}");
    }
}

fn divisions_two_adic<F: OracleField + TwoAdicField>(cases: &[DivisionCase]) {
    let p = F::SPEC.p;
    for c in cases {
        let ctx = context::<F>(&c.name, c.dividend.len(), c.divisor.len());
        let want = oracle::div_rem(p, &c.dividend, &c.divisor);
        let (a, b) = (poly::<F>(&c.dividend), poly::<F>(&c.divisor));
        let (q, r) = a.div_rem_fast(&b);
        assert_eq!((residues(&q), residues(&r)), want, "div_rem_fast: {ctx}");
        let (q, r) = a.div_rem_auto(&b);
        assert_eq!((residues(&q), residues(&r)), want, "div_rem_auto: {ctx}");
    }
}

fn division_by_zero<F: OracleField>(two_adic: impl Fn(&FieldPoly<F>, &FieldPoly<F>) -> bool) {
    let zero = poly::<F>(&[]);
    for dividend in [vec![], vec![3], vec![1, 2, 3]] {
        let a = poly::<F>(&dividend);
        let ctx = format!("{} {dividend:?} / 0", F::NAME);
        assert!(panics(|| drop(a.div_rem(&zero))), "div_rem: {ctx}");
        assert!(two_adic(&a, &zero), "two-adic division: {ctx}");
    }
}

fn evaluations_generic<F: OracleField>(cases: &[EvaluationCase]) {
    let p = F::SPEC.p;
    let mut rng = cases::Rng(p);
    for c in cases {
        let ctx = context::<F>(&c.name, c.poly.len(), c.points.len());
        let want: Vec<u64> = c
            .points
            .iter()
            .map(|&x| oracle::horner(p, &c.poly, x))
            .collect();
        let f = poly::<F>(&c.poly);
        let points = lift_all::<F>(&c.points);
        let single: Vec<u64> = points.iter().map(|x| f.eval(x).residue()).collect();
        assert_eq!(single, want, "eval: {ctx}");
        assert_eq!(values(&f.eval_batch(&points)), want, "eval_batch: {ctx}");
        assert_eq!(
            values(&f.batch_evaluate(&points)),
            want,
            "batch_evaluate: {ctx}"
        );
        if !points.is_empty() {
            assert_eq!(
                values(&batch_evaluate_subproduct(&f, &points)),
                want,
                "batch_evaluate_subproduct: {ctx}"
            );
        }
        if c.poly.len() <= 64 {
            let m = rng.matrix(p, 3);
            let mut a = FieldMatrix::new(3, 3, F::lift(0));
            for (i, row) in m.iter().enumerate() {
                for (j, &v) in row.iter().enumerate() {
                    a.set(i, j, F::lift(v));
                }
            }
            let got = f.eval_at_matrix(&a);
            let got: Vec<Vec<u64>> = (0..3)
                .map(|i| (0..3).map(|j| got.get(i, j).residue()).collect())
                .collect();
            assert_eq!(
                got,
                oracle::horner_matrix(p, &c.poly, &m),
                "eval_at_matrix: {ctx}"
            );
        }
    }
}

fn evaluations_two_adic<F: OracleField + TwoAdicField>(cases: &[EvaluationCase]) {
    let p = F::SPEC.p;
    for c in cases {
        let ctx = context::<F>(&c.name, c.poly.len(), c.points.len());
        let want: Vec<u64> = c
            .points
            .iter()
            .map(|&x| oracle::horner(p, &c.poly, x))
            .collect();
        let f = poly::<F>(&c.poly);
        let points = lift_all::<F>(&c.points);
        assert_eq!(
            values(&f.batch_evaluate_auto(&points)),
            want,
            "batch_evaluate_auto: {ctx}"
        );
        if !points.is_empty() {
            assert_eq!(
                values(&batch_evaluate_subproduct_auto(&f, &points)),
                want,
                "batch_evaluate_subproduct_auto: {ctx}"
            );
        }
    }
}

type Interpolator<F> = fn(&[(F, F)]) -> Result<FieldPoly<F>, InterpolationError>;

fn interpolations<F: OracleField>(
    cases: &[InterpolationCase],
    entries: &[(&str, Interpolator<F>)],
) {
    let p = F::SPEC.p;
    for c in cases {
        let ctx = context::<F>(&c.name, c.poly.len(), c.xs.len());
        let pairs: Vec<(F, F)> =
            c.xs.iter()
                .map(|&x| (F::lift(x), F::lift(oracle::horner(p, &c.poly, x))))
                .collect();
        for (name, entry) in entries {
            let got = entry(&pairs).unwrap_or_else(|e| panic!("{name}: {e}: {ctx}"));
            assert_eq!(residues(&got), c.poly, "{name}: {ctx}");
        }
        if pairs.len() >= 2 {
            let mut repeated = pairs.clone();
            repeated[1].0 = repeated[0].0.clone();
            for (name, entry) in entries {
                assert_eq!(
                    entry(&repeated),
                    Err(InterpolationError::DuplicatePoint {
                        index_a: 0,
                        index_b: 1
                    }),
                    "{name} with a repeated point: {ctx}"
                );
            }
        }
    }
}

fn series<F: OracleField + TwoAdicField>(cases: &[SeriesCase]) {
    let p = F::SPEC.p;
    for c in cases {
        let ctx = context::<F>(&c.name, c.f.len(), c.k);
        let g = residues(&poly::<F>(&c.f).invert_series(c.k));
        assert!(g.len() <= c.k, "invert_series length {}: {ctx}", g.len());
        let want = if c.k == 0 { vec![] } else { vec![1] };
        assert_eq!(
            oracle::truncate(&oracle::mul(p, &c.f, &g), c.k),
            want,
            "invert_series: {ctx}"
        );
    }
}

/// Both sides of each transform padding boundary `2^k`, `k` in `range`,
/// through every product entry point, one case at a time.
fn padding_boundaries<F: OracleField + TwoAdicField>(range: RangeInclusive<u32>) {
    for k in cases::padding_exponents(F::SPEC, range) {
        for out in [1usize << k, (1 << k) + 1] {
            let case = cases::padding_product(F::SPEC, out);
            products_generic::<F>(std::slice::from_ref(&case));
            products_two_adic::<F>(std::slice::from_ref(&case));
        }
    }
}

macro_rules! generic_suite {
    ($module:ident, $field:ty) => {
        mod $module {
            use super::*;
            type F = $field;

            #[test]
            fn products() {
                products_generic::<F>(&cases::products(F::SPEC));
                product_lists::<F>(&cases::product_lists(F::SPEC), &cases::root_lists(F::SPEC));
            }

            #[test]
            fn divisions() {
                divisions_generic::<F>(&cases::divisions(F::SPEC));
                division_by_zero::<F>(|_, _| true);
            }

            #[test]
            fn evaluations() {
                evaluations_generic::<F>(&cases::evaluations(F::SPEC));
            }

            #[test]
            fn interpolations() {
                super::interpolations::<F>(
                    &cases::interpolations(F::SPEC),
                    &[
                        ("interpolate", interpolate),
                        ("interpolate_fast", interpolate_fast),
                        ("interpolate_auto", interpolate_auto),
                    ],
                );
            }
        }
    };
}

macro_rules! two_adic_suite {
    ($module:ident, $field:ty) => {
        mod $module {
            use super::*;
            type F = $field;

            #[test]
            fn products() {
                products_two_adic::<F>(&cases::products(F::SPEC));
            }

            #[test]
            fn padding_boundaries() {
                super::padding_boundaries::<F>(
                    cases::PADDING_MIN_LOG2..=cases::PADDING_FAST_MAX_LOG2,
                );
            }

            #[test]
            fn divisions() {
                divisions_two_adic::<F>(&cases::divisions(F::SPEC));
                division_by_zero::<F>(|a, b| {
                    panics(|| drop(a.div_rem_fast(b))) && panics(|| drop(a.div_rem_auto(b)))
                });
            }

            #[test]
            fn evaluations() {
                evaluations_two_adic::<F>(&cases::evaluations(F::SPEC));
            }

            #[test]
            fn interpolations() {
                super::interpolations::<F>(
                    &cases::interpolations(F::SPEC),
                    &[
                        ("interpolate_fast_auto", interpolate_fast_auto),
                        ("interpolate_auto_two_adic", interpolate_auto_two_adic),
                    ],
                );
            }

            #[test]
            fn series() {
                super::series::<F>(&cases::series(F::SPEC));
            }
        }
    };
}

generic_suite!(fp65537, Fp<65537>);
generic_suite!(babybear, Fp<{ BABYBEAR_P }>);
generic_suite!(koalabear, Fp<{ KOALABEAR_P }>);
generic_suite!(fp65521, Fp<65521>);
two_adic_suite!(fp65537_two_adic, Fp<65537>);
two_adic_suite!(babybear_two_adic, Fp<{ BABYBEAR_P }>);
two_adic_suite!(koalabear_two_adic, Fp<{ KOALABEAR_P }>);

/// Cases at the largest supported transform of `Fp<65537>` and one length
/// past it.
mod fp65537_structured {
    use super::*;
    type F = Fp<65537>;

    #[test]
    fn spec_has_structured_cases() {
        assert_eq!(F::SPEC.structured_limit(), Some(1 << F::TWO_ADICITY));
    }

    #[test]
    fn products() {
        let cases = cases::structured_products(F::SPEC);
        products_generic::<F>(&cases);
        products_two_adic::<F>(&cases);
    }

    #[test]
    fn divisions() {
        let cases = cases::structured_divisions(F::SPEC);
        divisions_generic::<F>(&cases);
        divisions_two_adic::<F>(&cases);
    }

    #[test]
    fn evaluations() {
        let cases = cases::structured_evaluations(F::SPEC);
        evaluations_generic::<F>(&cases);
        evaluations_two_adic::<F>(&cases);
    }

    #[test]
    fn series() {
        super::series::<F>(&cases::structured_series(F::SPEC));
    }

    #[test]
    fn transform_past_limit_panics() {
        let n = 2 << F::TWO_ADICITY;
        assert!(panics(|| ntt_inplace(&mut vec![F::lift(1); n], false)));
        assert!(panics(|| ntt_inplace(&mut vec![F::lift(1); n], true)));
        assert!(panics(|| {
            let _ = F::two_adic_root_of_unity(F::TWO_ADICITY + 1);
        }));
    }
}

/// The BabyBear padding boundaries above the fast tier, below its limit
/// `2^27`.
#[test]
#[ignore = "slow: BabyBear transform padding boundaries from 2^20 to 2^26"]
fn babybear_padding_boundaries_below_field_limit() {
    type F = Fp<{ BABYBEAR_P }>;
    padding_boundaries::<F>(cases::PADDING_FAST_MAX_LOG2 + 1..=F::TWO_ADICITY - 1);
}

/// The BabyBear padding boundary at its limit `2^27`.
#[test]
#[ignore = "slow: BabyBear transform padding boundary at 2^27"]
fn babybear_padding_boundary_at_field_limit() {
    type F = Fp<{ BABYBEAR_P }>;
    padding_boundaries::<F>(F::TWO_ADICITY..=F::TWO_ADICITY);
}

/// The KoalaBear padding boundaries above the fast tier, up to `2^24`.
#[test]
#[ignore = "slow: KoalaBear transform padding boundaries up to 2^24"]
fn koalabear_padding_boundaries_up_to_field_limit() {
    padding_boundaries::<Fp<{ KOALABEAR_P }>>(cases::PADDING_FAST_MAX_LOG2 + 1..=u32::MAX);
}

//! Shared conformance suite of the minimal polynomial over the four extension
//! carriers `QuadraticExt`, `CubicExt`, `ConstQuotient` and `QuotientElement`.
//!
//! Every carrier runs [`conformance`]: at each order in `{0, 1, 63, 64, 65}`
//! `minpoly` returns the generic route's polynomial for random, scalar,
//! companion and zero matrices, a diagonal matrix with two eigenvalues, a
//! direct sum with a repeated block and the comparison grid's degree-8
//! construction. The annihilation check rejects the proper divisor a first
//! sequence offers early, and certifies the degree-8 construction only after
//! the chains of several generators span the space. The fields include bases
//! whose own packed hook declines (`Fp<65537>`, a 62-bit prime) and nested
//! towers.

#![deny(unsafe_code)]

use std::panic::{catch_unwind, AssertUnwindSafe};

use gf2_core::field::charpoly::minpoly_route;
use gf2_core::field::matrix::{gemm, FieldMatrix};
use gf2_core::field::vec::FieldVec;
use gf2_core::field::{ConstField, FieldPoly, FiniteField};
use gf2_core::gfp::Fp;
use gf2_core::gfpn::{
    ConstQuotient, ConstQuotientConfig, CubicExt, ExtConfig, QuotientElement, QuotientField,
};

mod common;
use common::{Fq2Large, Fq2Small, Fq4Large, Fq6Small};

#[path = "support/carrier_families.rs"]
mod carriers;
use carriers::{
    companion, const_quotient, coordinate, diagonal, direct_sum, nonzero, random, repeated_blocks,
    runtime_element, runtime_field, Gf243, Gf49Tower, ORDERS, P62,
};

/// The companion matrix of $x^r + x + 1$, or of $x + 1$ at `r = 1`.
fn trinomial_companion<F: FiniteField>(r: usize, zero: &F) -> FieldMatrix<F> {
    let one = zero.one_like();
    let mut out = FieldMatrix::new(r, r, zero.clone());
    for j in 1..r {
        out.set(j, j - 1, one.clone());
    }
    out.set(0, r - 1, -one.clone());
    if r > 1 {
        out.set(1, r - 1, -one);
    }
    out
}

/// The comparison grid's degree-8 regime at any order: repeated companion
/// blocks of $f = x^8 + x + 1$, a trinomial companion block for the
/// remainder, conjugated by a random invertible matrix.
fn degree8<F: FiniteField>(n: usize, zero: &F, element: &impl Fn(u64) -> F) -> FieldMatrix<F> {
    let mut blocks = vec![trinomial_companion(8, zero); n / 8];
    if !n.is_multiple_of(8) {
        blocks.push(trinomial_companion(n % 8, zero));
    }
    let d = direct_sum(n, zero, &blocks);
    let (s, s_inv) = (61..)
        .find_map(|salt| {
            let s = random(n, salt, zero, element);
            s.inv().map(|inv| (s, inv))
        })
        .expect("a random matrix is eventually invertible");
    gemm(&gemm(&s, &d), &s_inv)
}

fn families<F: FiniteField>(
    n: usize,
    zero: &F,
    element: &impl Fn(u64) -> F,
) -> Vec<(&'static str, FieldMatrix<F>)> {
    let (c, c2) = (nonzero(17, element), nonzero(19, element));
    vec![
        ("random", random(n, 7, zero, element)),
        ("scalar", diagonal(n, zero, |_| c.clone())),
        (
            "two eigenvalues",
            diagonal(n, zero, |i| if i == n / 2 { c2.clone() } else { c.clone() }),
        ),
        ("companion", companion(n, zero, element)),
        ("zero", FieldMatrix::new(n, n, zero.clone())),
        ("repeated blocks", repeated_blocks(n, 5, zero, element)),
        ("degree 8", degree8(n, zero, element)),
    ]
}

/// A first sequence from `e_0` on `diag(c, …, c, c + 1, c, …)` settles on
/// `x − c`, a proper divisor of the minimal polynomial; the sequence offers
/// it early, the annihilation check rejects it, and the sequence runs on.
fn rejects_early_divisor<F: FiniteField>(n: usize, zero: &F, element: &impl Fn(u64) -> F) {
    let one = zero.one_like();
    let c = nonzero(17, element);
    let c2 = c.clone() + &one;
    let a = diagonal(n, zero, |i| if i == n / 2 { c2.clone() } else { c.clone() });
    let divisor = FieldPoly::new(vec![-c.clone(), one.clone()]);
    let mut u = FieldVec::zeros_from(n, zero);
    u.set(0, one.clone());
    let v = FieldVec::from(vec![one.clone(); n]);
    let (offered, certified) = a.minpoly_krylov_offer(&u, &v);
    assert_eq!(offered.as_ref(), Some(&divisor), "order {n}: early offer");
    assert!(!certified, "order {n}: the divisor is rejected");
    assert_eq!(a.minpoly_annihilation_check(&divisor), None, "order {n}");
    let minpoly = a.minpoly();
    assert_eq!(
        minpoly,
        &divisor * &FieldPoly::new(vec![-c2, one]),
        "order {n}"
    );
    assert_eq!(minpoly, a.minpoly_generic_route(), "order {n}");
}

/// The degree-8 construction's minimal polynomial `f` is certified on the
/// chains of at least `n / 8` generators: one chain spans at most `deg f`
/// dimensions.
fn certifies_on_several_generators<F: FiniteField>(
    n: usize,
    zero: &F,
    element: &impl Fn(u64) -> F,
) {
    let a = degree8(n, zero, element);
    let f = a.minpoly();
    assert_eq!(f.degree(), Some(8), "order {n}");
    let generators = a
        .minpoly_annihilation_check(&f)
        .expect("the minimal polynomial annihilates A");
    assert!(generators >= n / 8, "order {n}: {generators} generators");
}

/// The shared contract every carrier runs over `orders`. `const_empty` is
/// `false` for a runtime-context carrier, whose order-0 `minpoly` panics on
/// both routes.
fn conformance<F: FiniteField>(
    zero: F,
    element: impl Fn(u64) -> F,
    orders: &[usize],
    const_empty: bool,
) {
    for &n in orders {
        if n == 0 && !const_empty {
            let a = FieldMatrix::new(0, 0, zero.clone());
            assert!(catch_unwind(AssertUnwindSafe(|| a.minpoly())).is_err());
            assert!(catch_unwind(AssertUnwindSafe(|| a.minpoly_generic_route())).is_err());
            continue;
        }
        for (family, a) in families(n, &zero, &element) {
            let expected: FieldPoly<F> = a.minpoly_generic_route();
            assert_eq!(a.minpoly(), expected, "order {n}, {family}");
        }
        if n >= 2 {
            rejects_early_divisor(n, &zero, &element);
        }
        if n == 64 {
            certifies_on_several_generators(n, &zero, &element);
            // Eight copies of the companion block of x^8 + x + 1.
            let one = zero.one_like();
            let mut f = vec![zero.clone(); 9];
            f[0] = one.clone();
            f[1] = one.clone();
            f[8] = one;
            let a = degree8(n, &zero, &element);
            assert_eq!(a.minpoly(), FieldPoly::new(f), "order 64, degree 8");
        }
    }
}

/// $\mathbb{F}_{7^3} = \mathbb{F}_7[t]/(t^3 - 3)$; 3 is a non-cube mod 7.
struct Fp7Cube3;
impl ExtConfig for Fp7Cube3 {
    type BaseField = Fp<7>;
    const NON_RESIDUE: Fp<7> = Fp::new(3);
}
type Gf343Tower = CubicExt<Fp7Cube3>;

/// $x^3 + 6x^2 + 4$ over $\mathbb{F}_7$, the comparison grid's presentation.
struct Gf343;
impl ConstQuotientConfig<3> for Gf343 {
    type BaseField = Fp<7>;
    const MODULUS: [Fp<7>; 3] = [Fp::new(4), Fp::new(0), Fp::new(6)];
}

/// $x^4 + x + 2$ over $\mathbb{F}_{p_{62}}$, the comparison grid's
/// presentation, whose order exceeds `u128`.
struct P62Quartic;
impl ConstQuotientConfig<4> for P62Quartic {
    type BaseField = Fp<P62>;
    const MODULUS: [Fp<P62>; 4] = [Fp::new(2), Fp::new(1), Fp::new(0), Fp::new(0)];
}

#[test]
fn quadratic_ext_matches_generic() {
    conformance(
        Gf49Tower::zero(),
        |s| Gf49Tower::new(coordinate(s), coordinate(s + 1)),
        &ORDERS,
        true,
    );
}

#[test]
fn quadratic_ext_over_declining_base_matches_generic() {
    conformance(
        Fq2Large::zero(),
        |s| Fq2Large::new(coordinate(s), coordinate(s + 1)),
        &ORDERS,
        true,
    );
}

#[test]
fn cubic_ext_matches_generic() {
    conformance(
        Gf343Tower::zero(),
        |s| Gf343Tower::new(coordinate(s), coordinate(s + 1), coordinate(s + 2)),
        &ORDERS,
        true,
    );
}

#[test]
fn quartic_tower_matches_generic() {
    let fq2 = |s: u64| Fq2Large::new(coordinate(s), coordinate(s + 1));
    conformance(
        Fq4Large::zero(),
        |s| Fq4Large::new(fq2(s), fq2(s + 2)),
        &[0, 1, 65],
        true,
    );
}

#[test]
fn sextic_tower_matches_generic() {
    let fq2 = |s: u64| Fq2Small::new(coordinate(s), coordinate(s + 1));
    conformance(
        Fq6Small::zero(),
        |s| Fq6Small::new(fq2(s), fq2(s + 2), fq2(s + 4)),
        &[0, 1, 65],
        true,
    );
}

#[test]
fn const_quotient_grid_fields_match_generic() {
    conformance(
        ConstQuotient::<5, Gf243>::zero(),
        const_quotient(coordinate::<3>),
        &ORDERS,
        true,
    );
    conformance(
        ConstQuotient::<3, Gf343>::zero(),
        const_quotient(coordinate::<7>),
        &ORDERS,
        true,
    );
}

#[test]
fn const_quotient_over_declining_base_matches_generic() {
    conformance(
        ConstQuotient::<4, P62Quartic>::zero(),
        const_quotient(coordinate::<P62>),
        &ORDERS,
        true,
    );
}

fn quotient_element_conformance(orders: &[usize]) {
    let field = runtime_field(vec![Fp::<5>::new(1), Fp::new(1), Fp::new(0), Fp::new(1)]);
    conformance(
        field.element(vec![]).unwrap(),
        runtime_element(&field, 3),
        orders,
        false,
    );
}

#[test]
fn quotient_element_matches_generic_below_word() {
    quotient_element_conformance(&ORDERS[..3]);
}

#[test]
fn quotient_element_matches_generic_past_word() {
    quotient_element_conformance(&ORDERS[3..]);
}

#[test]
fn quotient_element_over_runtime_base_matches_generic() {
    let base = runtime_field(vec![Fp::<5>::new(2), Fp::new(0), Fp::new(1)]);
    let base_zero = base.element(vec![]).unwrap();
    let modulus = vec![
        base.element(vec![Fp::new(1), Fp::new(1)]).unwrap(),
        base.element(vec![Fp::new(0), Fp::new(1)]).unwrap(),
        base.element(vec![Fp::new(1)]).unwrap(),
    ];
    let field = QuotientField::new(base_zero, FieldPoly::new(modulus)).unwrap();
    let inner = runtime_element(&base, 2);
    conformance(
        field.element(vec![]).unwrap(),
        |s| field.element(vec![inner(s), inner(s + 2)]).unwrap(),
        &[0, 1, 33],
        false,
    );
}

/// The conservative early-stop window is the smallest `δ` with
/// `h δ ≥ ⌊log₂ n⌋ + 2` for the cardinality hint `h`, and `h = 1` without one.
#[test]
fn early_stop_window_derives_from_the_hint() {
    assert_eq!(
        minpoly_route::<ConstQuotient<5, Gf243>>(256).early_stop_window,
        2
    );
    assert_eq!(
        minpoly_route::<ConstQuotient<3, Gf343>>(256).early_stop_window,
        2
    );
    assert_eq!(
        minpoly_route::<ConstQuotient<4, P62Quartic>>(256).early_stop_window,
        1
    );
    assert_eq!(
        minpoly_route::<QuotientElement<Fp<5>>>(256).early_stop_window,
        10
    );
}

/// `cardinality_log2_hint` is exact past `u128`: $p_{62}^4$ has
/// $\lfloor \log_2 p_{62}^4 \rfloor = 247$.
#[test]
fn const_quotient_hint_is_exact_past_u128() {
    assert_eq!(
        <ConstQuotient<4, P62Quartic> as FiniteField>::cardinality_log2_hint(),
        Some(247)
    );
    assert_eq!(
        <ConstQuotient<5, Gf243> as FiniteField>::cardinality_log2_hint(),
        Some(7)
    );
    assert_eq!(
        <ConstQuotient<3, Gf343> as FiniteField>::cardinality_log2_hint(),
        Some(8)
    );
}

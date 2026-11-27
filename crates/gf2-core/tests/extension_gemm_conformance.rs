//! Shared conformance suite of the extension-field panel product
//! ([`gf2_core::field::panel_gemm`]): for every carrier the panel route of
//! `gemm` returns the generic per-cell route's result coefficient for
//! coefficient, at every shape with `m`, `k`, `n` in `{0, 1, 63, 64, 65}`.

#![deny(unsafe_code)]

use gf2_core::field::matrix::{gemm, gemm_with_panel_threshold, FieldMatrix};
use gf2_core::field::panel_gemm::{
    base_product_count, last_panel_observation, panel_gemm, panel_route, reset_panel_observation,
    PanelCarrier, PanelRoute, PanelThreshold, PanelWorkspace,
};
use gf2_core::field::{ConstField, FieldPoly, FiniteField};
use gf2_core::gfp::Fp;
use gf2_core::gfpn::{
    ConstQuotient, ConstQuotientConfig, ExtConfig, QuadraticExt, QuotientElement, QuotientField,
};
#[allow(unused_imports)]
use gf2_core::{gfp, gfpn};

mod common;
use common::{Fq3Fp31Beta11, Fq4Large, Fq6Small};

#[path = "support/quotient_fields.rs"]
#[allow(dead_code)]
mod test_fields;
use test_fields::{Gf81QuotientConfig, Gf9};

const SHAPES: [usize; 5] = [0, 1, 63, 64, 65];

/// $p_{62} = 2^{62} - 57$, a Montgomery-form base of `Fp`.
const P62: u64 = 4_611_686_018_427_387_847;

/// SplitMix64 step: the deterministic coordinate source of the suite.
fn mix(state: u64) -> u64 {
    let mut z = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// A prime-field coordinate: every fifth one is `p - 1`, the rest uniform.
fn coordinate<const P: u64>(seed: u64) -> Fp<P> {
    if seed % 5 == 0 {
        Fp::new(P - 1)
    } else {
        Fp::new(mix(seed) % P)
    }
}

fn matrix<F: FiniteField>(
    rows: usize,
    cols: usize,
    salt: u64,
    zero: &F,
    element: &impl Fn(u64) -> F,
) -> FieldMatrix<F> {
    let mut out = FieldMatrix::new(rows, cols, zero.clone());
    for r in 0..rows {
        for c in 0..cols {
            out.set(r, c, element(mix(salt ^ ((r * cols + c) as u64) << 8)));
        }
    }
    out
}

/// The shared contract: the forced panel route equals the forced generic
/// route at every shape, and a non-empty product runs
/// [`base_product_count`]`(d)` base products.
fn conformance<F: PanelCarrier>(zero: F, element: impl Fn(u64) -> F, empty_inner_ok: bool) {
    let d = zero.relative_degree();
    for m in SHAPES {
        for k in SHAPES {
            for n in SHAPES {
                if k == 0 && m > 0 && n > 0 && !empty_inner_ok {
                    continue;
                }
                let a = matrix(m, k, 1, &zero, &element);
                let b = matrix(k, n, 2, &zero, &element);
                let generic = gemm_with_panel_threshold(&a, &b, PanelThreshold::Generic);
                reset_panel_observation();
                let panels = gemm_with_panel_threshold(&a, &b, PanelThreshold::MinVolume(0));
                assert_eq!(panels, generic, "shape {m}×{k}×{n}");
                let expected = (m > 0 && k > 0 && n > 0).then_some(PanelRoute::Panels {
                    relative_degree: d,
                    base_products: base_product_count(d),
                });
                assert_eq!(last_panel_observation(), expected, "shape {m}×{k}×{n}");
            }
        }
    }
    reset_panel_observation();
    let a = matrix(64, 64, 3, &zero, &element);
    let b = matrix(64, 64, 4, &zero, &element);
    assert_eq!(
        gemm_with_panel_threshold(&a, &b, PanelThreshold::Generic),
        gemm_with_panel_threshold(&a, &b, PanelThreshold::Structural)
    );
    assert_eq!(
        last_panel_observation().is_some(),
        panel_route(&zero, 64, 64, 64, PanelThreshold::Structural) != PanelRoute::Generic
    );
}

struct Fp7Beta3;
impl ExtConfig for Fp7Beta3 {
    type BaseField = Fp<7>;
    const NON_RESIDUE: Fp<7> = Fp::new(3);
}
type Gf49Tower = QuadraticExt<Fp7Beta3>;

/// $x^2 + 6x + 3$ over $\mathbb{F}_7$, the comparison grid's presentation.
struct Gf49A;
impl ConstQuotientConfig<2> for Gf49A {
    type BaseField = Fp<7>;
    const MODULUS: [Fp<7>; 2] = [Fp::new(3), Fp::new(6)];
}

/// $x^2 + x + 3$ over $\mathbb{F}_7$: a second irreducible modulus of degree 2.
struct Gf49B;
impl ConstQuotientConfig<2> for Gf49B {
    type BaseField = Fp<7>;
    const MODULUS: [Fp<7>; 2] = [Fp::new(3), Fp::new(1)];
}

/// $x^2 + x + 2$ over $\mathbb{F}_{p_{62}}$.
struct P62Sq;
impl ConstQuotientConfig<2> for P62Sq {
    type BaseField = Fp<P62>;
    const MODULUS: [Fp<P62>; 2] = [Fp::new(2), Fp::new(1)];
}

/// $x^5 + 2x + 1$ over $\mathbb{F}_3$, exercising the recursive Karatsuba.
struct Gf243;
impl ConstQuotientConfig<5> for Gf243 {
    type BaseField = Fp<3>;
    const MODULUS: [Fp<3>; 5] = [Fp::new(1), Fp::new(2), Fp::new(0), Fp::new(0), Fp::new(0)];
}

/// $x + 4$ over $\mathbb{F}_7$: relative degree 1.
struct Gf7Linear;
impl ConstQuotientConfig<1> for Gf7Linear {
    type BaseField = Fp<7>;
    const MODULUS: [Fp<7>; 1] = [Fp::new(4)];
}

fn const_quotient<const R: usize, C: ConstQuotientConfig<R>>(
    coordinate: impl Fn(u64) -> C::BaseField,
) -> impl Fn(u64) -> ConstQuotient<R, C> {
    move |seed| ConstQuotient::new(std::array::from_fn(|i| coordinate(seed + i as u64)))
}

#[test]
fn quadratic_tower_matches_generic() {
    conformance(
        Gf49Tower::zero(),
        |s| Gf49Tower::new(coordinate(s), coordinate(s + 1)),
        true,
    );
}

#[test]
fn cubic_tower_matches_generic() {
    conformance(
        Fq3Fp31Beta11::zero(),
        |s| Fq3Fp31Beta11::new(coordinate(s), coordinate(s + 1), coordinate(s + 2)),
        true,
    );
}

#[test]
fn nested_towers_match_generic() {
    let fq2 = |s: u64| common::Fq2Large::new(coordinate(s), coordinate(s + 1));
    conformance(
        Fq4Large::zero(),
        |s| Fq4Large::new(fq2(s), fq2(s + 2)),
        true,
    );
    let fq2 = |s: u64| common::Fq2Small::new(coordinate(s), coordinate(s + 1));
    conformance(
        Fq6Small::zero(),
        |s| Fq6Small::new(fq2(s), fq2(s + 2), fq2(s + 4)),
        true,
    );
}

#[test]
fn const_quotients_of_one_degree_match_generic() {
    conformance(
        ConstQuotient::<2, Gf49A>::zero(),
        const_quotient(coordinate::<7>),
        true,
    );
    conformance(
        ConstQuotient::<2, Gf49B>::zero(),
        const_quotient(coordinate::<7>),
        true,
    );
}

#[test]
fn montgomery_prime_base_matches_generic() {
    conformance(
        ConstQuotient::<2, P62Sq>::zero(),
        const_quotient(coordinate::<P62>),
        true,
    );
}

#[test]
fn recursive_karatsuba_degree_matches_generic() {
    conformance(
        ConstQuotient::<5, Gf243>::zero(),
        const_quotient(coordinate::<3>),
        true,
    );
}

#[test]
fn quotient_over_extension_base_matches_generic() {
    let gf9 = |s: u64| Gf9::new(coordinate(s), coordinate(s + 1));
    conformance(
        ConstQuotient::<2, Gf81QuotientConfig>::zero(),
        const_quotient(gf9),
        true,
    );
}

#[test]
fn relative_degree_one_delegates_to_base() {
    conformance(
        ConstQuotient::<1, Gf7Linear>::zero(),
        const_quotient(coordinate::<7>),
        true,
    );
    let field = runtime_field(vec![Fp::<7>::new(4), Fp::new(1)]);
    conformance(
        field.element(vec![Fp::new(0)]).unwrap(),
        runtime_element(&field, 1),
        false,
    );
}

fn runtime_field<const P: u64>(modulus: Vec<Fp<P>>) -> QuotientField<Fp<P>> {
    QuotientField::new(Fp::<P>::zero(), FieldPoly::new(modulus)).unwrap()
}

fn runtime_element<const P: u64>(
    field: &QuotientField<Fp<P>>,
    degree: usize,
) -> impl Fn(u64) -> QuotientElement<Fp<P>> + '_ {
    move |seed| {
        field
            .element((0..degree).map(|i| coordinate(seed + i as u64)).collect())
            .unwrap()
    }
}

#[test]
fn runtime_quotient_matches_generic() {
    let field = runtime_field(vec![Fp::<5>::new(1), Fp::new(1), Fp::new(0), Fp::new(1)]);
    conformance(
        field.element(vec![]).unwrap(),
        runtime_element(&field, 3),
        false,
    );
}

#[test]
fn runtime_quotient_over_runtime_base_matches_generic() {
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
        false,
    );
}

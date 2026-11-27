//! Shared conformance suite of the prepacked matrix-vector product and the
//! characteristic polynomial over the four extension carriers `QuadraticExt`,
//! `CubicExt`, `ConstQuotient` and `QuotientElement`.
//!
//! Every carrier runs [`conformance`]: at each order in `{0, 1, 63, 64, 65}`
//! the carrier's `try_prepack_matvec` accepts and agrees with
//! `FieldMatrix::matvec`, its `try_make_basis_reducer` accepts and agrees
//! with sequential elimination, its `try_make_chain_poly_arith` accepts and
//! agrees with `FieldPoly` arithmetic, and `charpoly` returns the generic route's
//! coefficients for random, scalar, companion, nilpotent and zero matrices
//! and for a direct sum with a repeated block. The fields include bases whose
//! own packed hook declines (`Fp<65537>`, a 62-bit prime) and nested towers.

#![deny(unsafe_code)]

use std::panic::{catch_unwind, AssertUnwindSafe};

use gf2_core::field::charpoly::{charpoly_route, CharpolyRoute};
use gf2_core::field::matrix::FieldMatrix;
use gf2_core::field::panel_gemm::PanelCarrier;
use gf2_core::field::vec::FieldVec;
use gf2_core::field::{ConstField, FieldPoly, FiniteField};
use gf2_core::gfp::Fp;
use gf2_core::gfpn::{
    ConstQuotient, ConstQuotientConfig, ExtConfig, QuadraticExt, QuotientElement, QuotientField,
};

mod common;
use common::{Fq2Large, Fq2Small, Fq3Fp31Beta11, Fq4Large, Fq6Small};

const ORDERS: [usize; 5] = [0, 1, 63, 64, 65];

/// $p_{62} = 2^{62} - 57$, whose `Fp` packed hook declines.
const P62: u64 = 4_611_686_018_427_387_847;

/// SplitMix64 step: the deterministic coordinate source of the suite.
fn mix(state: u64) -> u64 {
    let mut z = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// A prime-field coordinate: `p - 1` for every seed divisible by 5, uniform
/// otherwise.
fn coordinate<const P: u64>(seed: u64) -> Fp<P> {
    if seed.is_multiple_of(5) {
        Fp::new(P - 1)
    } else {
        Fp::new(mix(seed) % P)
    }
}

fn random<F: FiniteField>(
    n: usize,
    salt: u64,
    zero: &F,
    element: &impl Fn(u64) -> F,
) -> FieldMatrix<F> {
    let mut out = FieldMatrix::new(n, n, zero.clone());
    for r in 0..n {
        for c in 0..n {
            out.set(r, c, element(mix(salt ^ ((r * n + c) as u64) << 8) >> 1));
        }
    }
    out
}

fn nonzero<F: FiniteField>(salt: u64, element: &impl Fn(u64) -> F) -> F {
    (0..)
        .map(|i| element(mix(salt + i) >> 1))
        .find(|e| !e.is_zero())
        .expect("the coordinate source yields a nonzero element")
}

fn scalar<F: FiniteField>(n: usize, zero: &F, element: &impl Fn(u64) -> F) -> FieldMatrix<F> {
    let c = nonzero(17, element);
    let mut out = FieldMatrix::new(n, n, zero.clone());
    for i in 0..n {
        out.set(i, i, c.clone());
    }
    out
}

/// The companion matrix of a random monic polynomial of degree `n`.
fn companion<F: FiniteField>(n: usize, zero: &F, element: &impl Fn(u64) -> F) -> FieldMatrix<F> {
    let mut out = FieldMatrix::new(n, n, zero.clone());
    let one = zero.one_like();
    for i in 1..n {
        out.set(i, i - 1, one.clone());
    }
    for i in 0..n {
        out.set(i, n - 1, -element(mix(31 + i as u64) >> 1));
    }
    out
}

/// A random strictly upper-triangular matrix.
fn nilpotent<F: FiniteField>(n: usize, zero: &F, element: &impl Fn(u64) -> F) -> FieldMatrix<F> {
    let mut out = random(n, 41, zero, element);
    for r in 0..n {
        for c in 0..=r {
            out.set(r, c, zero.clone());
        }
    }
    out
}

/// Copies of one random block of order `max(1, n / 3)` down the diagonal,
/// with a random remainder block filling the order.
fn repeated_blocks<F: FiniteField>(
    n: usize,
    zero: &F,
    element: &impl Fn(u64) -> F,
) -> FieldMatrix<F> {
    let size = (n / 3).max(1);
    let block = random(size, 53, zero, element);
    let copies = n / size;
    let rest = random(n - copies * size, 59, zero, element);
    let mut out = FieldMatrix::new(n, n, zero.clone());
    for copy in 0..copies {
        let o = copy * size;
        for r in 0..size {
            for c in 0..size {
                out.set(o + r, o + c, block.get(r, c).clone());
            }
        }
    }
    let o = copies * size;
    for r in 0..rest.rows() {
        for c in 0..rest.cols() {
            out.set(o + r, o + c, rest.get(r, c).clone());
        }
    }
    out
}

fn families<F: FiniteField>(
    n: usize,
    zero: &F,
    element: &impl Fn(u64) -> F,
) -> Vec<(&'static str, FieldMatrix<F>)> {
    vec![
        ("random", random(n, 7, zero, element)),
        ("scalar", scalar(n, zero, element)),
        ("companion", companion(n, zero, element)),
        ("nilpotent", nilpotent(n, zero, element)),
        ("zero", FieldMatrix::new(n, n, zero.clone())),
        ("repeated blocks", repeated_blocks(n, zero, element)),
    ]
}

/// The packed product agrees with `FieldMatrix::matvec` on every non-empty
/// shape with dimensions in [`ORDERS`].
fn prepacked_matvec_matches<F: PanelCarrier>(zero: &F, element: &impl Fn(u64) -> F) {
    for m in ORDERS.into_iter().filter(|&m| m > 0) {
        for k in ORDERS.into_iter().filter(|&k| k > 0) {
            let data: Vec<F> = (0..m * k)
                .map(|i| element(mix((i as u64) << 4 | 3) >> 1))
                .collect();
            let mut a = FieldMatrix::new(m, k, zero.clone());
            for (i, e) in data.iter().enumerate() {
                a.set(i / k, i % k, e.clone());
            }
            let x = FieldVec::from(
                (0..k)
                    .map(|i| element(mix(i as u64 ^ 0x55) >> 1))
                    .collect::<Vec<_>>(),
            );
            let packed = F::try_prepack_matvec(&data, m, k)
                .unwrap_or_else(|| panic!("shape {m}×{k}: the carrier declines to prepack"));
            let mut y = vec![zero.clone(); m];
            packed.matvec(x.as_slice(), &mut y);
            assert_eq!(y.as_slice(), a.matvec(&x).as_slice(), "shape {m}×{k}");
            // Reuse of the packed form, with all coordinates `p - 1` in `x`.
            let x = FieldVec::from(vec![-zero.one_like(); k]);
            packed.matvec(x.as_slice(), &mut y);
            assert_eq!(
                y.as_slice(),
                a.matvec(&x).as_slice(),
                "shape {m}×{k}, reuse"
            );
        }
    }
}

/// Sequential elimination of `v` against `basis`, whose column `j` is zero
/// at the pivot rows of the columns before it.
fn reference_reduce<F: FiniteField>(
    v: &[F],
    basis: &[Vec<F>],
    pivots: &[usize],
) -> (Vec<F>, Vec<F>) {
    let zero = v[0].zero_like();
    let mut residual = v.to_vec();
    let mut coeffs = vec![zero.clone(); basis.len()];
    for (j, col) in basis.iter().enumerate() {
        let r = pivots[j];
        if residual[r].is_zero() {
            continue;
        }
        let factor = residual[r].clone() * col[r].inv().unwrap();
        for (slot, c) in residual.iter_mut().zip(col) {
            *slot = slot.clone() - factor.clone() * c.clone();
        }
        coeffs[j] = factor;
    }
    (residual, coeffs)
}

/// The packed reducer agrees with [`reference_reduce`] while its basis grows
/// to full rank, on vectors outside and inside the running span.
fn basis_reducer_matches<F: PanelCarrier>(zero: &F, element: &impl Fn(u64) -> F) {
    for n in ORDERS.into_iter().filter(|&n| n > 0) {
        let mut reducer = F::try_make_basis_reducer(n)
            .unwrap_or_else(|| panic!("order {n}: the carrier declines the basis reducer"));
        let mut basis: Vec<Vec<F>> = Vec::new();
        let mut pivots: Vec<usize> = Vec::new();
        let mut step = 0u64;
        while basis.len() < n {
            step += 1;
            let v: Vec<F> = if step.is_multiple_of(4) && basis.len() >= 2 {
                // In the span: the reduction leaves a zero residual.
                let (a, b) = (nonzero(step, element), nonzero(step + 7, element));
                (0..n)
                    .map(|r| a.clone() * basis[0][r].clone() + b.clone() * basis[1][r].clone())
                    .collect()
            } else if step.is_multiple_of(3) {
                // Sparse: a few nonzero rows, some at existing pivots.
                (0..n)
                    .map(|r| {
                        if r % 7 == (step as usize) % 7 {
                            element(mix(step << 20 | r as u64) >> 1)
                        } else {
                            zero.clone()
                        }
                    })
                    .collect()
            } else {
                (0..n)
                    .map(|r| element(mix(step << 20 | r as u64) >> 1))
                    .collect()
            };
            let (residual, coeffs) = reducer.reduce(&v, &pivots);
            let expected = reference_reduce(&v, &basis, &pivots);
            assert_eq!(
                (&residual, &coeffs),
                (&expected.0, &expected.1),
                "order {n}, step {step}"
            );
            if let Some(pivot) = residual.iter().position(|c| !c.is_zero()) {
                reducer.push_col_with_pivot_row(&residual, pivot);
                basis.push(residual);
                pivots.push(pivot);
                assert_eq!(reducer.len(), basis.len());
            }
        }
        let v: Vec<F> = (0..n)
            .map(|r| element(mix(r as u64 ^ 0xabc) >> 1))
            .collect();
        let (residual, _) = reducer.reduce(&v, &pivots);
        assert!(
            residual.iter().all(FiniteField::is_zero),
            "order {n}: full rank"
        );
    }
}

/// The packed chain polynomials agree with the `FieldPoly` recurrence
/// `next = x · chain[last] − Σ α_j chain[j]` over a chain of `n` steps. The
/// first steps subtract nothing, so the chain starts as monomials; later
/// steps mix zero and nonzero `α_j`, including at `j = 0` and `j = last`.
fn chain_poly_arith_matches<F: PanelCarrier>(zero: &F, element: &impl Fn(u64) -> F) {
    assert!(F::chain_poly_arith_available());
    for n in ORDERS.into_iter().filter(|&n| n > 0) {
        let mut arith = F::try_make_chain_poly_arith(n)
            .unwrap_or_else(|| panic!("order {n}: the carrier declines chain-poly arithmetic"));
        let one = FieldPoly::one_like(zero);
        let mut reference: Vec<FieldPoly<F>> = vec![one];
        arith.push_one();
        for step in 1..=n {
            let mut buf = arith.alloc_buf(step);
            arith.shift_x_last_into(&mut buf);
            let mut shifted = vec![zero.clone()];
            shifted.extend(reference[step - 1].iter().cloned());
            let mut expected = FieldPoly::from_coeffs_trimmed(shifted);
            if step > 2 {
                for (j, chain) in reference.iter().enumerate() {
                    let seed = (step * 131 + j) as u64;
                    if seed.is_multiple_of(3) {
                        continue;
                    }
                    let alpha = element(mix(seed) >> 1);
                    arith.sub_scaled_into(&mut buf, &alpha, j);
                    expected = &expected - &chain.mul_scalar(&alpha);
                }
            }
            assert_eq!(
                arith.finish_buf(&buf, zero),
                expected,
                "order {n}, step {step}"
            );
            if step < n {
                arith.push_buf(&buf);
                reference.push(expected);
                assert_eq!(arith.len(), reference.len());
            }
        }
    }
}

/// Several open buffers keep their own polynomials, as the `FieldPoly`
/// recurrence does: two buffers per step record interleaved `α_j`, a buffer
/// started three steps in is finished after later pushes, and a buffer
/// started at chain length 1 is pushed at chain length 2, before any `α_j`
/// leaves the chain monomial.
fn interleaved_chain_buffers_match<F: PanelCarrier>(zero: &F, element: &impl Fn(u64) -> F) {
    let shifted = |p: &FieldPoly<F>| {
        let mut coeffs = vec![zero.clone()];
        coeffs.extend(p.iter().cloned());
        FieldPoly::from_coeffs_trimmed(coeffs)
    };
    for n in ORDERS.into_iter().filter(|&n| n > 0) {
        let mut arith = F::try_make_chain_poly_arith(n)
            .unwrap_or_else(|| panic!("order {n}: the carrier declines chain-poly arithmetic"));
        let mut reference: Vec<FieldPoly<F>> = vec![FieldPoly::one_like(zero)];
        arith.push_one();
        let mut early = arith.alloc_buf(1);
        arith.shift_x_last_into(&mut early);
        let early_expected = shifted(&reference[0]);
        let mut held: Option<(Vec<u8>, FieldPoly<F>)> = None;
        for step in 1..=n {
            let mut a = arith.alloc_buf(step);
            arith.shift_x_last_into(&mut a);
            let mut b = arith.alloc_buf(step);
            arith.shift_x_last_into(&mut b);
            let mut expected_a = shifted(&reference[step - 1]);
            let mut expected_b = expected_a.clone();
            if step > 2 {
                for (j, chain) in reference.iter().enumerate() {
                    let seed = (step * 131 + j) as u64;
                    let alpha_a = element(mix(seed) >> 1);
                    let alpha_b = element(mix(seed ^ 0xff) >> 1);
                    arith.sub_scaled_into(&mut a, &alpha_a, j);
                    arith.sub_scaled_into(&mut b, &alpha_b, j);
                    expected_a = &expected_a - &chain.mul_scalar(&alpha_a);
                    expected_b = &expected_b - &chain.mul_scalar(&alpha_b);
                }
            }
            assert_eq!(
                arith.finish_buf(&a, zero),
                expected_a,
                "order {n}, step {step}, a"
            );
            assert_eq!(
                arith.finish_buf(&b, zero),
                expected_b,
                "order {n}, step {step}, b"
            );
            if let Some((buf, expected)) = &held {
                assert_eq!(
                    arith.finish_buf(buf, zero),
                    *expected,
                    "order {n}, step {step}, held"
                );
            }
            if step == 3 {
                held = Some((b, expected_b));
            }
            if step < n {
                if step == 2 {
                    arith.push_buf(&early);
                    reference.push(early_expected.clone());
                } else {
                    arith.push_buf(&a);
                    reference.push(expected_a);
                }
            }
        }
    }
}

/// The shared contract every carrier runs over `orders`. `const_empty` is
/// `false` for a runtime-context carrier, whose order-0 `charpoly` panics on
/// both routes.
fn conformance<F: PanelCarrier>(
    zero: F,
    element: impl Fn(u64) -> F,
    orders: &[usize],
    const_empty: bool,
) {
    prepacked_matvec_matches(&zero, &element);
    basis_reducer_matches(&zero, &element);
    chain_poly_arith_matches(&zero, &element);
    interleaved_chain_buffers_match(&zero, &element);
    for &n in orders {
        assert_eq!(charpoly_route(n), CharpolyRoute::Cubic, "order {n}");
        if n == 0 && !const_empty {
            let a = FieldMatrix::new(0, 0, zero.clone());
            assert!(catch_unwind(AssertUnwindSafe(|| a.charpoly())).is_err());
            assert!(catch_unwind(AssertUnwindSafe(|| a.charpoly_cubic_generic_route())).is_err());
            continue;
        }
        for (family, a) in families(n, &zero, &element) {
            let expected: FieldPoly<F> = a.charpoly_cubic_generic_route();
            assert_eq!(expected.degree(), Some(n), "order {n}, {family}");
            assert_eq!(a.charpoly(), expected, "order {n}, {family}");
        }
    }
}

struct Fp7Beta3;
impl ExtConfig for Fp7Beta3 {
    type BaseField = Fp<7>;
    const NON_RESIDUE: Fp<7> = Fp::new(3);
}
type Gf49Tower = QuadraticExt<Fp7Beta3>;

/// $x^2 + 6x + 3$ over $\mathbb{F}_7$, the comparison grid's presentation.
struct Gf49;
impl ConstQuotientConfig<2> for Gf49 {
    type BaseField = Fp<7>;
    const MODULUS: [Fp<7>; 2] = [Fp::new(3), Fp::new(6)];
}

/// $x^5 + 2x + 1$ over $\mathbb{F}_3$, the comparison grid's presentation.
struct Gf243;
impl ConstQuotientConfig<5> for Gf243 {
    type BaseField = Fp<3>;
    const MODULUS: [Fp<3>; 5] = [Fp::new(1), Fp::new(2), Fp::new(0), Fp::new(0), Fp::new(0)];
}

/// $x^2 + x + 2$ over $\mathbb{F}_{p_{62}}$, the comparison grid's
/// presentation.
struct P62Sq;
impl ConstQuotientConfig<2> for P62Sq {
    type BaseField = Fp<P62>;
    const MODULUS: [Fp<P62>; 2] = [Fp::new(2), Fp::new(1)];
}

fn const_quotient<const R: usize, C: ConstQuotientConfig<R>>(
    coordinate: impl Fn(u64) -> C::BaseField,
) -> impl Fn(u64) -> ConstQuotient<R, C> {
    move |seed| ConstQuotient::new(std::array::from_fn(|i| coordinate(seed + i as u64)))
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
        Fq3Fp31Beta11::zero(),
        |s| Fq3Fp31Beta11::new(coordinate(s), coordinate(s + 1), coordinate(s + 2)),
        &ORDERS,
        true,
    );
}

#[test]
fn nested_towers_match_generic() {
    let fq2 = |s: u64| Fq2Large::new(coordinate(s), coordinate(s + 1));
    conformance(
        Fq4Large::zero(),
        |s| Fq4Large::new(fq2(s), fq2(s + 2)),
        &[0, 1, 65],
        true,
    );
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
        ConstQuotient::<2, Gf49>::zero(),
        const_quotient(coordinate::<7>),
        &ORDERS,
        true,
    );
}

#[test]
fn const_quotient_over_declining_base_matches_generic() {
    conformance(
        ConstQuotient::<2, P62Sq>::zero(),
        const_quotient(coordinate::<P62>),
        &ORDERS,
        true,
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
fn quotient_element_matches_generic() {
    let field = runtime_field(vec![Fp::<5>::new(1), Fp::new(1), Fp::new(0), Fp::new(1)]);
    conformance(
        field.element(vec![]).unwrap(),
        runtime_element(&field, 3),
        &ORDERS,
        false,
    );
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
        &[0, 1, 65],
        false,
    );
}

/// $\mathbb{F}_5[t]/(t^2 + 2)$ and $\mathbb{F}_5[t]/(t^2 + 3)$, two runtime
/// fields of one base and degree.
fn two_runtime_fields() -> (QuotientField<Fp<5>>, QuotientField<Fp<5>>) {
    (
        runtime_field(vec![Fp::new(2), Fp::new(0), Fp::new(1)]),
        runtime_field(vec![Fp::new(3), Fp::new(0), Fp::new(1)]),
    )
}

fn t(field: &QuotientField<Fp<5>>) -> QuotientElement<Fp<5>> {
    field.element(vec![Fp::new(0), Fp::new(1)]).unwrap()
}

#[test]
#[should_panic(expected = "one algebraic field")]
fn prepacked_matvec_rejects_another_runtime_field() {
    let (f, g) = two_runtime_fields();
    let packed = QuotientElement::try_prepack_matvec(&[t(&f)], 1, 1).unwrap();
    let mut y = vec![g.element(vec![]).unwrap()];
    packed.matvec(&[t(&g)], &mut y);
}

#[test]
#[should_panic(expected = "one algebraic field")]
fn basis_reducer_rejects_another_runtime_field_on_reduce() {
    let (f, g) = two_runtime_fields();
    let mut reducer = QuotientElement::try_make_basis_reducer(1).unwrap();
    reducer.push_col_with_pivot_row(&[t(&f)], 0);
    let _ = reducer.reduce(&[t(&g)], &[0]);
}

#[test]
#[should_panic(expected = "one algebraic field")]
fn basis_reducer_rejects_another_runtime_field_on_push() {
    let (f, g) = two_runtime_fields();
    let mut reducer = QuotientElement::try_make_basis_reducer(2).unwrap();
    let zero = f.element(vec![]).unwrap();
    reducer.push_col_with_pivot_row(&[t(&f), zero], 0);
    reducer.push_col_with_pivot_row(&[g.element(vec![]).unwrap(), t(&g)], 1);
}

#[test]
#[should_panic(expected = "one algebraic field")]
fn chain_poly_arith_rejects_another_runtime_field() {
    let (f, g) = two_runtime_fields();
    let mut arith = QuotientElement::try_make_chain_poly_arith(2).unwrap();
    arith.push_one();
    let mut buf = arith.alloc_buf(1);
    arith.shift_x_last_into(&mut buf);
    arith.sub_scaled_into(&mut buf, &t(&f), 0);
    arith.sub_scaled_into(&mut buf, &t(&g), 0);
}

/// Order of the later-entry mismatch cases, whose positions are 1 and the
/// last.
const MIXED_ORDER: usize = 3;

/// `[1_f, t_f, …]` with `t_g` at `position`.
fn mixed_vector(position: usize) -> Vec<QuotientElement<Fp<5>>> {
    let (f, g) = two_runtime_fields();
    (0..MIXED_ORDER)
        .map(|i| match i {
            _ if i == position => t(&g),
            0 => f.element(vec![Fp::new(1)]).unwrap(),
            _ => t(&f),
        })
        .collect()
}

fn matvec_with_mixed_entry(position: usize) {
    let (f, _) = two_runtime_fields();
    let a = vec![t(&f); MIXED_ORDER];
    let packed = QuotientElement::try_prepack_matvec(&a, 1, MIXED_ORDER).unwrap();
    let mut y = vec![f.element(vec![]).unwrap()];
    packed.matvec(&mixed_vector(position), &mut y);
}

fn reducer_push_with_mixed_entry(position: usize) {
    let mut reducer = QuotientElement::try_make_basis_reducer(MIXED_ORDER).unwrap();
    reducer.push_col_with_pivot_row(&mixed_vector(position), 0);
}

fn reducer_reduce_with_mixed_entry(position: usize) {
    let mut reducer = QuotientElement::try_make_basis_reducer(MIXED_ORDER).unwrap();
    reducer.push_col_with_pivot_row(&mixed_vector(MIXED_ORDER), 0);
    let _ = reducer.reduce(&mixed_vector(position), &[0]);
}

fn chain_polys_with_mixed_alpha(position: usize) {
    let (f, g) = two_runtime_fields();
    let mut arith = QuotientElement::try_make_chain_poly_arith(MIXED_ORDER + 1).unwrap();
    arith.push_one();
    for _ in 1..MIXED_ORDER {
        let mut buf = arith.alloc_buf(1);
        arith.shift_x_last_into(&mut buf);
        arith.push_buf(&buf);
    }
    let mut buf = arith.alloc_buf(MIXED_ORDER);
    arith.shift_x_last_into(&mut buf);
    arith.sub_scaled_into(&mut buf, &t(&f), 0);
    arith.sub_scaled_into(&mut buf, &t(&g), position);
}

#[test]
#[should_panic(expected = "one algebraic field")]
fn prepacked_matvec_rejects_another_runtime_field_in_second_entry() {
    matvec_with_mixed_entry(1);
}

#[test]
#[should_panic(expected = "one algebraic field")]
fn prepacked_matvec_rejects_another_runtime_field_in_last_entry() {
    matvec_with_mixed_entry(MIXED_ORDER - 1);
}

#[test]
#[should_panic(expected = "one algebraic field")]
fn basis_reducer_push_rejects_another_runtime_field_in_second_entry() {
    reducer_push_with_mixed_entry(1);
}

#[test]
#[should_panic(expected = "one algebraic field")]
fn basis_reducer_push_rejects_another_runtime_field_in_last_entry() {
    reducer_push_with_mixed_entry(MIXED_ORDER - 1);
}

#[test]
#[should_panic(expected = "one algebraic field")]
fn basis_reducer_reduce_rejects_another_runtime_field_in_second_entry() {
    reducer_reduce_with_mixed_entry(1);
}

#[test]
#[should_panic(expected = "one algebraic field")]
fn basis_reducer_reduce_rejects_another_runtime_field_in_last_entry() {
    reducer_reduce_with_mixed_entry(MIXED_ORDER - 1);
}

#[test]
#[should_panic(expected = "one algebraic field")]
fn chain_poly_arith_rejects_another_runtime_field_in_second_alpha() {
    chain_polys_with_mixed_alpha(1);
}

#[test]
#[should_panic(expected = "one algebraic field")]
fn chain_poly_arith_rejects_another_runtime_field_in_last_alpha() {
    chain_polys_with_mixed_alpha(MIXED_ORDER - 1);
}

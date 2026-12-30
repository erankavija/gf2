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
//! and for a direct sum with a repeated block. The fields include a base whose
//! own packed hook declines (a 62-bit prime) and nested towers.

use std::panic::{catch_unwind, AssertUnwindSafe};

use gf2_core::field::matrix::FieldMatrix;
use gf2_core::field::panel_gemm::PanelCarrier;
use gf2_core::field::vec::FieldVec;
use gf2_core::field::{ConstField, FieldPoly, FiniteField};
use gf2_core::gfp::Fp;
use gf2_core::gfpn::{ConstQuotient, ConstQuotientConfig, QuotientElement, QuotientField};

use gf2_core::reference::{charpoly_cubic_generic, Routes};

#[path = "support/tower_fields.rs"]
mod tower_fields;
use tower_fields::{Fq2Large, Fq2Small, Fq3Fp31Beta11, Fq4Large, Fq6Small};

#[path = "support/carrier_families.rs"]
mod carriers;
use carriers::{
    companion, const_quotient, coordinate, mix, nonzero, random, repeated_blocks, runtime_element,
    runtime_field, scalar, Gf243, Gf49Tower, ORDERS, P62,
};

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
        (
            "repeated blocks",
            repeated_blocks(n, (n / 3).max(1), zero, element),
        ),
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

mod word_basis {
    use super::reference_reduce;
    use gf2_core::field::matrix::BasisReducer;
    use gf2_core::field::resources::ResourcePolicy;
    use gf2_core::field::FiniteField;
    use gf2_core::gf2m::{Gf2mElement, Gf2mField};
    use gf2_core::reference::Routes;

    fn fields() -> (Gf2mField, Gf2mField) {
        (Gf2mField::new(4, 0x13), Gf2mField::new(4, 0x19))
    }

    fn reducer() -> Box<dyn BasisReducer<Gf2mElement>> {
        Gf2mElement::try_make_basis_reducer(Routes::AUTOMATIC, 3).unwrap()
    }

    #[test]
    #[should_panic(expected = "different fields")]
    fn rejects_foreign_vector_entry() {
        let (f, g) = fields();
        let mut basis = reducer();
        basis.push_col(&[f.one(), f.zero(), f.one()]);
        basis.reduce(&[f.one(), f.zero(), g.element(5)], &[0]);
    }

    #[test]
    #[should_panic(expected = "different fields")]
    fn rejects_foreign_zero_without_columns() {
        let (f, g) = fields();
        reducer().reduce(&[f.one(), f.zero(), g.zero()], &[]);
    }

    #[test]
    #[should_panic(expected = "different fields")]
    fn rejects_foreign_cached_pivot_inverse() {
        let (f, g) = fields();
        let mut basis = reducer();
        // A nonzero residual uses the inverse before any column update.
        basis.push_col_with_pivot_row(&[g.zero(), g.element(3), g.one()], 1);
        basis.reduce(&[f.zero(), f.element(5), f.zero()], &[1]);
    }

    #[test]
    #[should_panic(expected = "different fields")]
    fn rejects_foreign_uncached_pivot() {
        let (f, g) = fields();
        let mut basis = reducer();
        basis.push_col(&[g.zero(), g.element(3), g.one()]);
        basis.reduce(&[f.zero(), f.element(5), f.zero()], &[1]);
    }

    #[test]
    #[should_panic(expected = "different fields")]
    fn rejects_foreign_column_entry() {
        let (f, g) = fields();
        let mut basis = reducer();
        basis.push_col_with_pivot_row(&[f.one(), f.zero(), g.element(5)], 0);
        basis.reduce(&[f.one(), f.zero(), f.one()], &[0]);
    }

    #[test]
    #[should_panic(expected = "different fields")]
    fn rejects_foreign_leading_zero_under_a_stricter_policy() {
        let (f, g) = fields();
        let mut basis = reducer();
        let foreign = g.with_resources(ResourcePolicy::Prohibit).zero();
        basis.push_col(&[foreign, f.one(), f.zero()]);
        basis.reduce(&[f.one(), f.zero(), f.one()], &[1]);
    }

    #[test]
    fn equal_fields_match_scalar_reduction() {
        let f = Gf2mField::new(4, 0x13);
        for policy in [ResourcePolicy::Ordinary, ResourcePolicy::Prohibit] {
            let g = Gf2mField::new(4, 0x13).with_resources(policy);
            assert!(!f.one().shares_handle(&g.one()));
            let cols = [
                vec![f.element(3), g.one(), f.zero()],
                vec![g.zero(), f.element(2), g.element(4)],
            ];
            let pivots = [0, 1];
            for cached in [false, true] {
                let mut basis = reducer();
                for (col, row) in cols.iter().zip(pivots) {
                    if cached {
                        basis.push_col_with_pivot_row(col, row);
                    } else {
                        basis.push_col(col);
                    }
                }
                for v in [
                    [f.element(5), g.one(), f.element(7)],
                    [f.zero(), f.one(), g.zero()],
                    [f.zero(), f.zero(), f.zero()],
                ] {
                    let result = basis.reduce(&v, &pivots);
                    assert_eq!(result, reference_reduce(&v, &cols, &pivots));
                    for x in result.0.iter().chain(&result.1) {
                        assert_eq!(x.resource_policy(), policy);
                    }
                }
            }
        }
    }
}

/// The packed reducer agrees with [`reference_reduce`] while its basis grows
/// to full rank, on vectors outside and inside the running span.
fn basis_reducer_matches<F: PanelCarrier>(routes: Routes, zero: &F, element: &impl Fn(u64) -> F) {
    for n in ORDERS.into_iter().filter(|&n| n > 0) {
        let mut reducer = F::try_make_basis_reducer(routes, n)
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

/// A designated pivot need not be the first nonzero row.
fn basis_with_later_pivot<F: PanelCarrier>(routes: Routes, zero: &F, element: &impl Fn(u64) -> F) {
    let one = zero.one_like();
    let col = vec![one.clone(), nonzero(12, element)];
    let v = vec![zero.clone(), one];
    let mut reducer = F::try_make_basis_reducer(routes, 2).unwrap();
    reducer.push_col_with_pivot_row(&col, 1);
    assert_eq!(reducer.reduce(&v, &[1]), reference_reduce(&v, &[col], &[1]));
}

/// The packed chain polynomials agree with the `FieldPoly` recurrence
/// `next = x · chain[last] − Σ α_j chain[j]` over a chain of `n` steps. The
/// first steps subtract nothing, so the chain starts as monomials; later
/// steps mix zero and nonzero `α_j`, including at `j = 0` and `j = last`.
fn chain_poly_arith_matches<F: PanelCarrier>(
    routes: Routes,
    zero: &F,
    element: &impl Fn(u64) -> F,
) {
    assert!(F::chain_poly_arith_available());
    for n in ORDERS.into_iter().filter(|&n| n > 0) {
        let mut arith = F::try_make_chain_poly_arith(routes, n)
            .unwrap_or_else(|| panic!("order {n}: the carrier declines chain-poly arithmetic"));
        let one = FieldPoly::one_like(zero);
        let mut reference: Vec<FieldPoly<F>> = vec![one];
        arith.push_one();
        for step in 1..=n {
            let mut buf = arith.alloc_buf(step);
            arith.shift_x_last_into(&mut buf);
            let mut shifted = vec![zero.clone()];
            shifted.extend(reference[step - 1].iter().cloned());
            let mut expected = FieldPoly::new(shifted);
            if step > 2 {
                for (j, chain) in reference.iter().enumerate() {
                    let seed = (step * 131 + j) as u64;
                    if seed.is_multiple_of(3) {
                        continue;
                    }
                    let alpha = element(mix(seed) >> 1);
                    arith.sub_scaled_into(&mut buf, &alpha, j);
                    expected = &expected - &chain.mul_scalar(&alpha);
                    if j == 0 {
                        arith.sub_scaled_into(&mut buf, &alpha, j);
                        expected = &expected - &chain.mul_scalar(&alpha);
                    }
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
fn interleaved_chain_buffers_match<F: PanelCarrier>(
    routes: Routes,
    zero: &F,
    element: &impl Fn(u64) -> F,
) {
    let shifted = |p: &FieldPoly<F>| {
        let mut coeffs = vec![zero.clone()];
        coeffs.extend(p.iter().cloned());
        FieldPoly::new(coeffs)
    };
    for n in ORDERS.into_iter().filter(|&n| n > 0) {
        let mut arith = F::try_make_chain_poly_arith(routes, n)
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

#[test]
fn many_open_chain_buffers_match_field_polys() {
    const BUFFER_COUNT: usize = 17;
    let zero = Fq2Large::zero();
    let one = FieldPoly::one_like(&zero);
    let x = FieldPoly::new(vec![zero, Fq2Large::one()]);
    let mut arith =
        Fq2Large::try_make_chain_poly_arith(Routes::AUTOMATIC, BUFFER_COUNT + 2).unwrap();
    arith.push_one();
    let mut buffers: Vec<_> = (0..BUFFER_COUNT)
        .map(|_| {
            let mut buf = arith.alloc_buf(2);
            arith.shift_x_last_into(&mut buf);
            buf
        })
        .collect();
    let mut expected = vec![x.clone(); BUFFER_COUNT];
    let order = (0..BUFFER_COUNT).map(|i| (5 * i) % BUFFER_COUNT);
    for i in order.clone() {
        let alpha = Fq2Large::new(Fp::new((i + 1) as u64), Fp::one());
        arith.sub_scaled_into(&mut buffers[i], &alpha, 0);
        expected[i] = &expected[i] - &one.mul_scalar(&alpha);
    }
    arith.push_buf(&buffers[0]);
    for (i, (buf, poly)) in buffers.iter().zip(&expected).enumerate() {
        assert_eq!(arith.finish_buf(buf, &zero), *poly, "initial buffer {i}");
    }

    let pushed = expected[0].clone();
    // The push activated buffer 0. Buffer 1 is still parked when restarted.
    for i in [0, 1] {
        arith.shift_x_last_into(&mut buffers[i]);
        expected[i] = &x * &pushed;
        assert_eq!(
            arith.finish_buf(&buffers[i], &zero),
            expected[i],
            "restarted buffer {i}"
        );
    }
    for i in order {
        let alpha = Fq2Large::new(Fp::new((i + 1) as u64), Fp::zero());
        arith.sub_scaled_into(&mut buffers[i], &alpha, 1);
        expected[i] = &expected[i] - &pushed.mul_scalar(&alpha);
    }
    for (i, (buf, poly)) in buffers.iter().zip(&expected).enumerate() {
        arith.push_buf(buf);
        assert_eq!(arith.finish_buf(buf, &zero), *poly, "final buffer {i}");
    }
    assert_eq!(arith.len(), BUFFER_COUNT + 2);
}

#[test]
#[should_panic(expected = "ChainPolyArith: buffer was not started by shift_x_last_into")]
fn chain_poly_arith_rejects_released_active_buffer() {
    let mut arith = Fq2Large::try_make_chain_poly_arith(Routes::AUTOMATIC, 2).unwrap();
    arith.push_one();
    let mut buf = arith.alloc_buf(1);
    arith.shift_x_last_into(&mut buf);
    let released = buf.clone();
    arith.shift_x_last_into(&mut buf);
    let _ = arith.finish_buf(&released, &Fq2Large::zero());
}

#[test]
#[should_panic(expected = "ChainPolyArith: buffer was not started by shift_x_last_into")]
fn chain_poly_arith_rejects_released_parked_buffer() {
    let mut arith = Fq2Large::try_make_chain_poly_arith(Routes::AUTOMATIC, 2).unwrap();
    arith.push_one();
    let mut buf = arith.alloc_buf(1);
    let mut other = arith.alloc_buf(1);
    arith.shift_x_last_into(&mut buf);
    arith.shift_x_last_into(&mut other);
    let mut released = buf.clone();
    arith.shift_x_last_into(&mut buf);
    arith.sub_scaled_into(&mut released, &Fq2Large::one(), 0);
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
    conformance_with(Routes::AUTOMATIC, zero, element, orders, const_empty);
}

fn conformance_with<F: PanelCarrier>(
    routes: Routes,
    zero: F,
    element: impl Fn(u64) -> F,
    orders: &[usize],
    const_empty: bool,
) {
    prepacked_matvec_matches(&zero, &element);
    basis_reducer_matches(routes, &zero, &element);
    basis_with_later_pivot(routes, &zero, &element);
    chain_poly_arith_matches(routes, &zero, &element);
    interleaved_chain_buffers_match(routes, &zero, &element);
    for &n in orders {
        if n == 0 && !const_empty {
            let a = FieldMatrix::new(0, 0, zero.clone());
            assert!(catch_unwind(AssertUnwindSafe(|| a.charpoly())).is_err());
            assert!(catch_unwind(AssertUnwindSafe(|| charpoly_cubic_generic(
                Routes::AUTOMATIC,
                &a
            )))
            .is_err());
            continue;
        }
        for (family, a) in families(n, &zero, &element) {
            let expected: FieldPoly<F> = charpoly_cubic_generic(Routes::AUTOMATIC, &a);
            assert_eq!(expected.degree(), Some(n), "order {n}, {family}");
            assert_eq!(routes.on(&a).charpoly(), expected, "order {n}, {family}");
        }
    }
}

/// $x^2 + 6x + 3$ over $\mathbb{F}_7$, the comparison grid's presentation.
struct Gf49;
impl ConstQuotientConfig<2> for Gf49 {
    type BaseField = Fp<7>;
    const MODULUS: [Fp<7>; 2] = [Fp::new(3), Fp::new(6)];
}

/// $x^2 + 17$ over $\mathbb{F}_{65521}$, the comparison grid's
/// presentation; its base takes the packed medium-prime dot product.
struct Gf65521Sq;
impl ConstQuotientConfig<2> for Gf65521Sq {
    type BaseField = Fp<65521>;
    const MODULUS: [Fp<65521>; 2] = [Fp::new(17), Fp::new(0)];
}

/// $x^2 + x + 2$ over $\mathbb{F}_{p_{62}}$, the comparison grid's
/// presentation.
struct P62Sq;
impl ConstQuotientConfig<2> for P62Sq {
    type BaseField = Fp<P62>;
    const MODULUS: [Fp<P62>; 2] = [Fp::new(2), Fp::new(1)];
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
    conformance(
        ConstQuotient::<2, Gf65521Sq>::zero(),
        const_quotient(coordinate::<65521>),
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
    let mut reducer = QuotientElement::try_make_basis_reducer(Routes::AUTOMATIC, 1).unwrap();
    reducer.push_col_with_pivot_row(&[t(&f)], 0);
    let _ = reducer.reduce(&[t(&g)], &[0]);
}

#[test]
#[should_panic(expected = "one algebraic field")]
fn basis_reducer_rejects_another_runtime_field_on_push() {
    let (f, g) = two_runtime_fields();
    let mut reducer = QuotientElement::try_make_basis_reducer(Routes::AUTOMATIC, 2).unwrap();
    let zero = f.element(vec![]).unwrap();
    reducer.push_col_with_pivot_row(&[t(&f), zero], 0);
    reducer.push_col_with_pivot_row(&[g.element(vec![]).unwrap(), t(&g)], 1);
}

#[test]
#[should_panic(expected = "one algebraic field")]
fn chain_poly_arith_rejects_another_runtime_field() {
    let (f, g) = two_runtime_fields();
    let mut arith = QuotientElement::try_make_chain_poly_arith(Routes::AUTOMATIC, 2).unwrap();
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
    let mut reducer =
        QuotientElement::try_make_basis_reducer(Routes::AUTOMATIC, MIXED_ORDER).unwrap();
    reducer.push_col_with_pivot_row(&mixed_vector(position), 0);
}

fn reducer_reduce_with_mixed_entry(position: usize) {
    let mut reducer =
        QuotientElement::try_make_basis_reducer(Routes::AUTOMATIC, MIXED_ORDER).unwrap();
    reducer.push_col_with_pivot_row(&mixed_vector(MIXED_ORDER), 0);
    let _ = reducer.reduce(&mixed_vector(position), &[0]);
}

fn chain_polys_with_mixed_alpha(position: usize) {
    let (f, g) = two_runtime_fields();
    let mut arith =
        QuotientElement::try_make_chain_poly_arith(Routes::AUTOMATIC, MIXED_ORDER + 1).unwrap();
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

#[test]
fn cache_decline_matches_generic() {
    conformance_with(
        Routes::AUTOMATIC.with_table_budget(Some(1)),
        ConstQuotient::<5, Gf243>::zero(),
        const_quotient(coordinate::<3>),
        &[8],
        true,
    );
}

/// Ten binary coordinates occupy six-bit lanes. Sixty-four additions of one
/// would carry into the next coordinate without a chunk reduction.
#[test]
fn chain_and_basis_reduce_before_a_lane_carries() {
    let mut modulus = vec![Fp::<2>::zero(); 11];
    for i in [0, 3, 10] {
        modulus[i] = Fp::one();
    }
    let field = runtime_field(modulus);
    let zero = field.element(vec![]).unwrap();
    let one = zero.one_like();
    let n = 65;
    let mut basis = QuotientElement::try_make_basis_reducer(Routes::AUTOMATIC, n).unwrap();
    let mut v = vec![one.clone(); n];
    v[n - 1] = zero.clone();
    for pivot in 0..n - 1 {
        let mut col = vec![zero.clone(); n];
        col[pivot] = one.clone();
        col[n - 1] = one.clone();
        basis.push_col_with_pivot_row(&col, pivot);
    }
    let (residual, coefficients) = basis.reduce(&v, &(0..n - 1).collect::<Vec<_>>());
    assert_eq!(coefficients, v[..n - 1]);
    assert_eq!(residual, vec![zero.clone(); n]);

    // Store 1 followed by 64 copies of x + 1.
    let mut chain = QuotientElement::try_make_chain_poly_arith(Routes::AUTOMATIC, n).unwrap();
    chain.push_one();
    let mut held = chain.alloc_buf(1);
    chain.shift_x_last_into(&mut held);
    chain.sub_scaled_into(&mut held, &one, 0);
    for _ in 1..n {
        chain.push_buf(&held);
    }
    let mut sum = chain.alloc_buf(n);
    chain.shift_x_last_into(&mut sum);
    for j in 0..n {
        chain.sub_scaled_into(&mut sum, &one, j);
    }
    assert_eq!(
        chain.finish_buf(&sum, &zero),
        FieldPoly::new(vec![one.clone(), one.clone(), one])
    );
}

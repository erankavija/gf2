use super::*;
use crate::field::poly_interpolate::{
    formal_derivative, interpolate, interpolate_barycentric, interpolate_fast,
};
use crate::field::resources::{
    take_table_observations,
    ResourcePolicy::{Ordinary, Prepare, Prohibit},
    TableKind,
};
use crate::field::{factor, factor_with_seed, matrix::FieldMatrix, prove_irreducible, FieldError};
use crate::gf2m::{Gf2mElement, Gf2mField};

type Poly = FieldPoly<Gf2mElement>;

fn primed() -> Gf2mField {
    let prepared = Gf2mField::gf256().with_resources(Prepare);
    prepared.one().prepare_resources();
    take_table_observations();
    let _ = prepared.element(3) * prepared.element(5);
    assert!(take_table_observations()[TableKind::BinaryLogs].local > 0);
    prepared
}

#[track_caller]
fn check(value: &Gf2mElement, winner: &Gf2mElement) {
    assert!(std::ptr::eq(value.field_id_cell(), winner.field_id_cell()));
}

#[track_caller]
fn check_poly(poly: &Poly, winner: &Gf2mElement) {
    assert_eq!(take_table_observations(), Default::default());
    for c in poly.iter() {
        check(c, winner);
    }
}

#[test]
fn arithmetic_resolves_both_operands_before_products_and_division() {
    let field = primed();
    for policy in [Ordinary, Prohibit] {
        let winner = field.clone().with_resources(policy).element(5);
        let x = field.element(3);
        let a = Poly::new(vec![x.clone(), x.clone(), x.clone(), x.clone()]);
        let b = Poly::new(vec![x.clone(), winner.clone()]);
        for (lhs, rhs) in [(&a, &b), (&b, &a)] {
            let product = lhs * rhs;
            check_poly(&product, &winner);
            let sum = lhs + rhs;
            check_poly(&sum, &winner);
            check_poly(&(lhs - rhs), &winner);
            let (q, r) = lhs.div_rem(rhs);
            check_poly(&q, &winner);
            check_poly(&r, &winner);
            assert_eq!(&q * rhs + r, *lhs);
            check_poly(&lhs.gcd(rhs), &winner);
            check_poly(&lhs.lcm(rhs), &winner);
        }
        check_poly(&(-&b), &winner);
        check_poly(&b.mul_scalar(&x), &winner);
        let mut scaled = b.clone();
        scaled.scale(&x);
        check_poly(&scaled, &winner);
        check_poly(&a.mul_scalar(&winner), &winner);
        check_poly(
            &formal_derivative(&Poly::new(vec![
                x.clone(),
                x.clone(),
                x.clone(),
                winner.clone(),
            ])),
            &winner,
        );
        let polys = [a.clone(), a.clone(), b.clone()];
        check_poly(&Poly::batch_mul(&polys), &winner);
        check_poly(&Poly::batch_gcd(&polys), &winner);
        check_poly(&Poly::batch_mul(&polys[2..]), &winner);
        check(b.try_coeff(0).unwrap(), &x);
    }
}

#[test]
fn evaluation_resolves_points_and_coefficients_together() {
    let field = primed();
    let winner = field.clone().with_resources(Prohibit).element(5);
    let x = field.element(3);
    for (p, q) in [(&winner, &x), (&x, &winner)] {
        let poly = Poly::new(vec![x.clone(), x.clone(), x.clone(), p.clone()]);
        let points = [field.one(), x.clone(), q.clone()];
        check(&poly.eval(q), &winner);
        for values in [
            poly.eval_batch(&points),
            batch_evaluate_subproduct(&poly, &points),
        ] {
            for (v, point) in values.iter().zip(&points) {
                check(v, &winner);
                assert_eq!(*v, poly.eval(&point.rebind_like(&winner)));
            }
        }
        let mut matrix = FieldMatrix::new(2, 2, x.clone());
        matrix.set(1, 1, q.clone());
        let result = poly.eval_at_matrix(&matrix);
        for v in result.as_data_slice() {
            check(v, &winner);
        }
        assert_eq!(take_table_observations(), Default::default());
    }
    let points = [field.one(), x, winner.clone()];
    for node in build_subproduct_tree(&points).iter().flatten() {
        check_poly(node, &winner);
    }
    check_poly(&Poly::from_roots(&points), &winner);
}

#[test]
fn interpolation_resolves_abscissas_and_ordinates_before_weights() {
    let field = primed();
    let winner = field.clone().with_resources(Prohibit).element(5);
    let x = field.element(3);
    for last in [(x.clone(), winner.clone()), (winner.clone(), x.clone())] {
        let points = [(field.zero(), field.one()), (field.one(), x.clone()), last];
        for poly in [
            interpolate_barycentric(&points).unwrap(),
            interpolate_fast(&points).unwrap(),
        ] {
            check_poly(&poly, &winner);
            for (point, y) in &points {
                assert_eq!(poly.eval(point), *y);
            }
        }
    }
}

#[test]
fn automatic_interpolation_resolves_every_small_point_count() {
    let field = primed();
    let winner = field.clone().with_resources(Prohibit).element(5);
    for n in [2, 3, 15, 16] {
        let uniform: Vec<_> = (1..=n)
            .map(|i| (field.element(i), field.element(3 * i)))
            .collect();
        let expected = interpolate(&uniform).unwrap();
        assert!(take_table_observations()[TableKind::BinaryLogs].local > 0);
        for place in 0..2 * uniform.len() {
            let mut points = uniform.clone();
            let (x, y) = &mut points[place / 2];
            let v = if place % 2 == 0 { x } else { y };
            *v = v.rebind_like(&winner);
            let poly = interpolate(&points).unwrap();
            check_poly(&poly, &winner);
            assert_eq!(poly, expected);
        }
    }
}

#[test]
fn factorization_resolves_every_coefficient_before_arithmetic() {
    let field = primed();
    let e = |v| field.element(v);
    // Two roots, one repeated, and an irreducible quadratic under a unit.
    let quadratic = (1..256)
        .map(|c| Poly::new(vec![e(c), e(1), e(1)]))
        .find(|q| prove_irreducible(q, &e(1)).is_ok())
        .unwrap();
    let roots = Poly::from_roots(&[e(2), e(2), e(7)]);
    let f = (&roots * &quadratic).mul_scalar(&e(9));
    take_table_observations();
    let expected = factor(&f).unwrap();
    assert!(take_table_observations()[TableKind::BinaryLogs].local > 0);
    assert_eq!(expected.unit, e(9));
    assert_eq!(expected.factors.len(), 3);

    for policy in [Ordinary, Prohibit] {
        let winner = field.clone().with_resources(policy).element(5);
        for place in 0..f.len() {
            let mixed = Poly::new(
                f.iter()
                    .enumerate()
                    .map(|(i, c)| match i == place {
                        true => c.rebind_like(&winner),
                        false => c.clone(),
                    })
                    .collect(),
            );
            for seed in [None, Some(0), Some(7)] {
                let result = match seed {
                    None => factor(&mixed),
                    Some(seed) => factor_with_seed(&mixed, seed),
                }
                .unwrap();
                let counts = take_table_observations();
                assert_eq!(counts[TableKind::BinaryLogs], Default::default());
                if policy == Prohibit {
                    assert_eq!(counts, Default::default());
                }
                assert_eq!(result, expected);
                check(&result.unit, &winner);
                for term in &result.factors {
                    for c in term.polynomial.iter() {
                        check(c, &winner);
                    }
                }
            }
        }
    }

    let foreign = Gf2mField::new(8, crate::gf2m::POLY_11B)
        .with_resources(Prohibit)
        .one();
    for coefficients in [[foreign.clone(), e(1)], [e(1), foreign]] {
        assert!(matches!(
            factor(&Poly::new(coefficients.to_vec())),
            Err(FieldError::IdentityMismatch { .. })
        ));
    }
}

#[test]
fn rabin_resolves_witness_and_modulus_before_frobenius() {
    let field = primed();
    let winner = field.clone().with_resources(Prohibit).one();
    let x = field.one();
    for (p, q) in [(&winner, &x), (&x, &winner)] {
        let poly = Poly::new(vec![x.clone(), x.clone(), p.clone()]);
        assert!(prove_irreducible(&poly, q).is_err());
        assert_eq!(take_table_observations(), Default::default());
    }
}

#[test]
fn mixed_ties_use_the_first_winner_even_under_forced_scalar_dispatch() {
    for scalar in [false, true] {
        let field = primed().with_scalar_dispatch(scalar);
        let prohibited = || field.clone().with_resources(Prohibit).element(5);
        let (p, q) = (prohibited(), prohibited());
        let ordinary = field.clone().with_resources(Ordinary);
        let a = Poly::new(vec![field.one(), p.clone()]);
        let b = Poly::new(vec![ordinary.element(3), q.clone()]);
        take_table_observations();
        check_poly(&(&a * &b), &p);
        check_poly(&(&b * &a), &q);
        check_poly(&Poly::batch_gcd(&[b.clone(), a.clone()]), &q);
        let mut sum = a;
        sum += &b;
        assert_eq!(sum, Poly::constant(field.element(2)));
        check_poly(&sum, &p);
    }
}

#[test]
fn unused_foreign_entries_keep_their_context() {
    let foreign = Gf2mField::new(8, crate::gf2m::POLY_11B)
        .with_resources(Prohibit)
        .one();
    let x = primed().one();
    let linear = Poly::new(vec![foreign.clone(), x.clone()]);
    check(formal_derivative(&linear).leading_coeff().unwrap(), &x);
    check(
        Poly::batch_mul_with_field(&foreign, &[Poly::constant(x.clone())])
            .leading_coeff()
            .unwrap(),
        &x,
    );
    assert!(matches!(
        prove_irreducible(&linear, &x),
        Err(FieldError::IdentityMismatch { .. })
    ));
}

#[test]
fn a_product_of_one_polynomial_resolves_like_the_product_tree() {
    let field = primed();
    let own: Vec<_> = (1..=4).map(|v| field.element(v)).collect();
    let foreign = Gf2mField::new(8, 0x11b).with_resources(Prohibit).element(7);
    let general = |p: &Poly| Poly::product_tree(Poly::resolved_batch(from_ref(p)).collect());
    let agrees = |p: &Poly| {
        let (got, expected) = (Poly::batch_mul(from_ref(p)), general(p));
        assert_eq!(got.len(), expected.len());
        for (g, e) in got.iter().zip(expected.iter()) {
            check(g, e);
            assert_eq!(g, e);
        }
        got
    };
    for policy in [Ordinary, Prohibit] {
        let winner = field.clone().with_resources(policy).element(5);
        for place in 0..own.len() {
            let mut stricter = own.clone();
            stricter[place] = stricter[place].rebind_like(&winner);
            for c in agrees(&Poly::new(stricter.clone())).iter() {
                check(c, &winner);
            }
            let mut mixed = own.clone();
            mixed[place] = foreign.clone();
            let got = agrees(&Poly::new(mixed));
            check(got.try_coeff(place).unwrap(), &foreign);
            for other in (0..own.len()).filter(|&other| other != place) {
                let mut both = stricter.clone();
                both[other] = foreign.clone();
                let got = agrees(&Poly::new(both));
                check(got.try_coeff(other).unwrap(), &foreign);
            }
        }
    }
}

#[test]
#[should_panic(expected = "different fields")]
fn foreign_coefficients_are_never_relabelled() {
    let f = primed();
    let foreign = Gf2mField::new(8, crate::gf2m::POLY_11B)
        .with_resources(Prohibit)
        .one();
    let _ = Poly::new(vec![f.one(), foreign]) * Poly::constant(f.one());
}

#[test]
fn constant_matrix_evaluation_only_uses_the_zero_sample() {
    let x = primed().one();
    let y = x.field().with_resources(Prohibit).one();
    let mut m = FieldMatrix::new(2, 2, x.clone());
    m.set(1, 1, y.clone());
    let p = Poly::constant(x.clone());
    for poly in [&p, &Poly::zero_like(&x)] {
        for entry in poly.eval_at_matrix(&m).as_data_slice() {
            check(entry, &x);
        }
    }
    m.set(0, 0, y.clone());
    let result = p.eval_at_matrix(&m);
    assert_eq!(result.get(0, 0), x);
    assert!(result.get(0, 1).is_zero());
    for entry in result.as_data_slice() {
        check(entry, &y);
    }
    assert_eq!(take_table_observations(), Default::default());
}

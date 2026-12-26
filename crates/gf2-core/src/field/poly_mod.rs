//! Modular arithmetic shared by Rabin testing and polynomial factorization.
//! The caller resolves the [resource policy](super::resources::ResourcePolicy)
//! over the modulus, the values and the witness first.

use super::{FieldIdentity, FieldPoly, FiniteField, FiniteFieldExt};

pub(super) fn is_one<F: FiniteField>(polynomial: &FieldPoly<F>) -> bool {
    polynomial.degree() == Some(0) && polynomial.leading_coeff().is_some_and(FiniteField::is_one)
}

pub(super) fn q_frobenius<F: FieldIdentity>(
    value: &FieldPoly<F>,
    modulus: &FieldPoly<F>,
    witness: &F,
    base_degree: usize,
    characteristic: u64,
) -> FieldPoly<F> {
    debug_assert!(base_degree > 0);
    let step = |v: &FieldPoly<F>| {
        if characteristic == 2 {
            binary_square_mod(v, modulus)
        } else {
            pow_mod(v, characteristic, modulus, witness)
        }
    };
    (1..base_degree).fold(step(value), |v, _| step(&v))
}

/// In characteristic two cross terms cancel, leaving only even powers.
pub(super) fn binary_square_mod<F: FieldIdentity>(
    value: &FieldPoly<F>,
    modulus: &FieldPoly<F>,
) -> FieldPoly<F> {
    if !modulus.leading_coeff().is_some_and(FiniteField::is_one) {
        return mul_mod(value, value, modulus);
    }
    let Some(lead) = value.leading_coeff() else {
        return value.clone();
    };
    let mut square = vec![lead.zero_like(); 2 * value.len() - 1];
    for (slot, c) in square.iter_mut().step_by(2).zip(value.iter()) {
        *slot = c.square();
    }

    // For a monic modulus each popped coefficient cancels its own
    // leading term. Add its multiple of the remaining terms in place.
    let degree = modulus.len() - 1;
    let mut scratch = lead.zero_like();
    while square.len() > degree {
        let factor = square.pop().unwrap();
        if !factor.is_zero() {
            let shift = square.len() - degree;
            for (slot, c) in square[shift..].iter_mut().zip(modulus.iter()) {
                slot.mul_add_assign(&factor, c, &mut scratch);
            }
        }
    }
    FieldPoly::new(square)
}

pub(super) fn pow_mod<F: FieldIdentity>(
    value: &FieldPoly<F>,
    exponent: u64,
    modulus: &FieldPoly<F>,
    witness: &F,
) -> FieldPoly<F> {
    let mut result = FieldPoly::one_like(witness);
    let (_, mut power) = value.div_rem_resolved(modulus);
    let mut exponent = exponent;

    while exponent != 0 {
        if exponent & 1 == 1 {
            result = mul_mod(&result, &power, modulus);
        }
        exponent >>= 1;
        if exponent != 0 {
            power = mul_mod(&power, &power, modulus);
        }
    }
    result
}

pub(super) fn mul_mod<F: FieldIdentity>(
    left: &FieldPoly<F>,
    right: &FieldPoly<F>,
    modulus: &FieldPoly<F>,
) -> FieldPoly<F> {
    let product = left.mul_resolved(right);
    let (_, remainder) = product.div_rem_resolved(modulus);
    remainder
}

/// Intersect the modulus with x^(q^d) − x at a caller-selected Frobenius step.
pub(super) fn frobenius_gcd<F: FiniteField>(
    modulus: &FieldPoly<F>,
    residue: &FieldPoly<F>,
    x: &FieldPoly<F>,
) -> FieldPoly<F> {
    FieldPoly::gcd_resolved(modulus.clone(), residue.add_resolved(x, true))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gf2m::{DvbT2Degree16, Gf256, Gf2mWide, Poly11d};
    use crate::gfp::Fp;

    #[test]
    fn binary_frobenius_reduces_in_the_square_buffer() {
        let one = Fp::<2>::new(1);
        let value = FieldPoly::monomial(one, 3);
        let modulus = FieldPoly::x_pow_minus_one(&one, 4);
        let (residue, counts) =
            thread_allocations::count(|| q_frobenius(&value, &modulus, &one, 1, 2));
        assert_eq!(residue, FieldPoly::monomial(one, 2));
        assert!(counts.allocations + counts.reallocations <= 1, "{counts:?}");
    }

    #[test]
    fn binary_square_matches_general_product_across_degrees() {
        fn check<F: FieldIdentity>(a: F) {
            for n in [1, 63, 64, 65, 512] {
                let value = FieldPoly::new((0..n).map(|i| a.pow(i)).collect());
                let modulus = &value + &FieldPoly::monomial(a.one_like(), value.len());
                assert_eq!(
                    binary_square_mod(&value, &modulus),
                    mul_mod(&value, &value, &modulus)
                );
            }
        }
        check(Gf256::<Poly11d>::new(7));
        check(Gf2mWide::<1, DvbT2Degree16>::from_u64(7));
    }

    #[test]
    fn frobenius_agrees_with_general_modular_arithmetic() {
        fn check<F: FieldIdentity>(a: F) {
            let one = a.one_like();
            let zero = a.zero_like();
            let modulus = FieldPoly::new(vec![a.clone(), one.clone(), zero.clone(), one.clone()]);
            let values = [
                FieldPoly::zero_like(&a),
                FieldPoly::constant(a.clone()),
                FieldPoly::monomial(one.clone(), 1),
                FieldPoly::new(vec![a.clone(), zero, one]),
                modulus.clone(),
                &modulus + &FieldPoly::constant(a.clone()),
            ];
            for m in [&modulus, &modulus.mul_scalar(&a)] {
                for value in &values {
                    let p = a.characteristic();
                    let d = a.extension_degree();
                    let expected = (0..d).fold(value.clone(), |v, _| pow_mod(&v, p, m, &a));
                    assert_eq!(q_frobenius(value, m, &a, d, p), expected);
                }
            }
        }
        check(Gf256::<Poly11d>::new(7));
        check(Fp::<7>::new(3));
    }
}

//! Modular arithmetic shared by Rabin testing and polynomial factorization.

use super::{FieldIdentity, FieldPoly, FiniteField};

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
    let mut result = value.clone();
    for _ in 0..base_degree {
        result = pow_mod(&result, characteristic, modulus, witness);
    }
    result
}

pub(super) fn pow_mod<F: FieldIdentity>(
    value: &FieldPoly<F>,
    exponent: u64,
    modulus: &FieldPoly<F>,
    witness: &F,
) -> FieldPoly<F> {
    let mut result = FieldPoly::one_like(witness);
    let (_, mut power) = value.div_rem(modulus);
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
    let product = left * right;
    let (_, remainder) = product.div_rem(modulus);
    remainder
}

/// Advance x^(q^d) once and intersect x^(q^(d+1)) - x with the modulus.
pub(super) fn degree_step<F: FieldIdentity>(
    residue: &mut FieldPoly<F>,
    modulus: &FieldPoly<F>,
    x: &FieldPoly<F>,
    witness: &F,
    base_degree: usize,
    characteristic: u64,
) -> FieldPoly<F> {
    *residue = q_frobenius(residue, modulus, witness, base_degree, characteristic);
    FieldPoly::gcd(modulus, &(&*residue - x))
}

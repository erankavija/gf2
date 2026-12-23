//! Modular arithmetic shared by Rabin testing and polynomial factorization.
//! The caller resolves the [resource policy](super::resources::ResourcePolicy)
//! over the modulus, the values and the witness first.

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

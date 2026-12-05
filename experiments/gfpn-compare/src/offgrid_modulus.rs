use gf2_core::field::{
    prove_irreducible, select_modulus, FieldError, FieldIdentity, FieldPoly, FiniteField,
    ModulusSelectionError, RuntimePrime,
};
use gf2_core::gfp::Fp;

pub(crate) fn select(base: RuntimePrime, degree: usize) -> Result<Vec<u64>, ModulusSelectionError> {
    if base.characteristic() == 2 {
        let polynomial = select_modulus(&Fp::<2>::new(0), degree)?;
        return Ok(polynomial
            .iter()
            .map(|coefficient| coefficient.value())
            .collect());
    }
    let polynomial = select_modulus(&base, degree)?;
    Ok(polynomial
        .iter()
        .map(|coefficient| coefficient.value())
        .collect())
}

// For the 2-by-3 tower, x^2 = y and y^3 = alpha. Choose the first
// positive alpha for which the composed power-basis modulus is irreducible.
pub(crate) fn tower(base: RuntimePrime) -> Result<Option<Vec<u64>>, FieldError> {
    let p = base.characteristic();
    if p % 6 != 1 {
        return Ok(None);
    }
    for alpha in 1..p {
        let polynomial = FieldPoly::monomial(base.one_like(), 6)
            - FieldPoly::constant(base.from_prime_coords(&[alpha])?);
        match prove_irreducible(&polynomial, &base) {
            Ok(_) => return Ok(Some(polynomial.iter().map(|c| c.value()).collect())),
            Err(FieldError::ReducibleModulus { .. }) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(None)
}

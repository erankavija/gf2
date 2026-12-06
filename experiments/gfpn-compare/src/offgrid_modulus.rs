use gf2_core::field::{prove_irreducible_over_prime, FieldError};

// For the 2-by-3 tower, x^2 = y and y^3 = alpha. Choose the first
// positive alpha for which the composed power-basis modulus is irreducible.
pub(crate) fn tower(p: u64) -> Result<Option<Vec<u64>>, FieldError> {
    if p % 6 != 1 {
        return Ok(None);
    }
    for alpha in 1..p {
        let coefficients = [p - alpha, 0, 0, 0, 0, 0, 1];
        match prove_irreducible_over_prime(p, &coefficients) {
            Ok(_) => return Ok(Some(coefficients.to_vec())),
            Err(FieldError::ReducibleModulus { .. }) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(None)
}

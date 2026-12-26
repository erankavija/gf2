//! Complete univariate factorization over finite fields.

use core::cmp::Ordering;
use core::num::NonZeroUsize;

use super::poly_mod::{binary_square_mod, frobenius_gcd, is_one, mul_mod, pow_mod, q_frobenius};
use super::{
    convert_element, formal_derivative, FieldError, FieldId, FieldIdentity, FieldPoly, FiniteField,
    FiniteFieldExt,
};
use crate::rng::splitmix64;

/// A distinct irreducible divisor and its exponent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PolynomialFactor<F: FiniteField> {
    /// Monic polynomial of positive degree.
    pub polynomial: FieldPoly<F>,
    /// Number of occurrences in the factorization.
    pub multiplicity: NonZeroUsize,
}

/// The product of a unit and powers of distinct monic irreducibles.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PolynomialFactorization<F: FiniteField> {
    /// Leading coefficient of the input.
    pub unit: F,
    /// Factors in increasing degree, breaking ties lexicographically by
    /// ascending-power coefficients in [`FieldIdentity::write_prime_coords`]
    /// order. Empty for a constant.
    pub factors: Vec<PolynomialFactor<F>>,
}

/// Factors a nonzero polynomial over its coefficient field using seed zero.
///
/// See [factoring a binary BCH generator](../../../gf2_coding/bch/spec/type.BinaryBchCode.html#factoring-the-generator)
/// for an application. Coefficients must represent a valid finite field,
/// including a prime characteristic and irreducible moduli. Runtime
/// coefficients of differing policies resolve before any arithmetic, and
/// every returned element carries the resolved handle (see
/// [`ResourcePolicy`](super::resources::ResourcePolicy)).
///
/// # Errors
///
/// Returns [`FieldError::IdentityMismatch`] for mixed coefficient fields.
/// Propagates coordinate conversion and size errors.
///
/// # Panics
///
/// Panics for the zero polynomial, which has no finite factorization.
///
/// # Complexity
///
/// For degree `n > 0` over GF(p^s), square-free, distinct-degree and
/// equal-degree decomposition together take expected `O(s log(p) n³)` field
/// operations with quadratic modular reduction. This assumes independent
/// uniform draws. Random splitting has no worst-case retry bound.
pub fn factor<F: FieldIdentity>(
    f: &FieldPoly<F>,
) -> Result<PolynomialFactorization<F>, FieldError> {
    factor_with_seed(f, 0)
}

/// Like [`factor`], with a call-local seed for equal-degree splitting.
///
/// SplitMix64 draws depend only on the seed and the canonical input.
/// The output order is independent of seed and worker count. Each successful
/// split is exact. Retries have no fixed bound or partial result.
///
/// # Errors
///
/// Returns the same field identity, coordinate and size errors as [`factor`].
///
/// # Panics
///
/// Panics if `f` is zero.
///
/// # Complexity
///
/// As for [`factor`], expected `O(s log(p) n³)` field operations over GF(p^s)
/// for positive degree `n`, assuming independent uniform draws.
pub fn factor_with_seed<F: FieldIdentity>(
    f: &FieldPoly<F>,
    seed: u64,
) -> Result<PolynomialFactorization<F>, FieldError> {
    let lead = f
        .leading_coeff()
        .expect("cannot factor the zero polynomial");
    f.with_scalar(lead, |f, unit| factor_resolved(f, unit.clone(), seed))
}

/// Factors `f` with leading coefficient `unit`, both under one policy.
fn factor_resolved<F: FieldIdentity>(
    f: &FieldPoly<F>,
    unit: F,
    seed: u64,
) -> Result<PolynomialFactorization<F>, FieldError> {
    let mut factors = Vec::new();
    if f.len() == 1 {
        return Ok(PolynomialFactorization { unit, factors });
    }
    let id = unit.field_id();
    let degree = f.len() - 1;
    // The largest modular product has fewer than 2n coefficients.
    if degree
        .checked_mul(2)
        .and_then(|n| core::alloc::Layout::array::<F>(n).ok())
        .is_none()
        || core::alloc::Layout::array::<u64>(id.degree()).is_err()
    {
        return Err(FieldError::UnsupportedSize {
            degree: id.degree(),
            characteristic: id.characteristic(),
        });
    }

    let coefficients = f
        .iter()
        .map(|c| convert_element(c, &unit))
        .collect::<Result<Vec<_>, _>>()?;
    let mut monic = FieldPoly::new(coefficients);
    if !unit.is_one() {
        monic.scale(&unit.inv().expect("nonzero leading coefficient"));
    }
    let mut splitter = Splitter {
        witness: &unit,
        id,
        state: seed,
    };
    for (component, multiplicity) in square_free(monic, &splitter.id) {
        for (block, d) in distinct_degree(component, &unit, &splitter.id) {
            splitter.equal_degree(block, d, multiplicity, &mut factors)?;
        }
    }
    // Square-free components are pairwise coprime. Each irreducible occurs
    // in exactly one block and receives its full multiplicity there.
    factors.sort_unstable_by(|a, b| canonical_cmp(&a.polynomial, &b.polynomial));
    Ok(PolynomialFactorization { unit, factors })
}

fn canonical_cmp<F: FieldIdentity>(a: &FieldPoly<F>, b: &FieldPoly<F>) -> Ordering {
    a.len().cmp(&b.len()).then_with(|| {
        let (mut left, mut right) = (Vec::new(), Vec::new());
        for (x, y) in a.iter().zip(b.iter()) {
            x.write_prime_coords(&mut left);
            y.write_prime_coords(&mut right);
            let order = left.cmp(&right);
            if !order.is_eq() {
                return order;
            }
        }
        Ordering::Equal
    })
}

fn exact_quotient<F: FiniteField>(a: &FieldPoly<F>, b: &FieldPoly<F>) -> FieldPoly<F> {
    let (quotient, remainder) = a.div_rem_resolved(b);
    debug_assert!(remainder.is_zero());
    quotient
}

fn square_free<F: FieldIdentity>(
    mut a: FieldPoly<F>,
    id: &FieldId,
) -> Vec<(FieldPoly<F>, NonZeroUsize)> {
    let mut components = Vec::new();
    let mut scale = 1;
    loop {
        if a.len() == 2 {
            components.push((a, NonZeroUsize::new(scale).unwrap()));
            break;
        }
        let mut c = FieldPoly::gcd_resolved(a.clone(), formal_derivative(&a));
        let mut w = exact_quotient(&a, &c);
        let mut i = 1;
        while !is_one(&w) {
            let y = FieldPoly::gcd_resolved(w.clone(), c.clone());
            let z = exact_quotient(&w, &y);
            if !is_one(&z) {
                components.push((z, NonZeroUsize::new(i * scale).unwrap()));
            }
            c = exact_quotient(&c, &y);
            w = y;
            i += 1;
        }
        if is_one(&c) {
            break;
        }

        // c is a nonconstant p-th power, so p fits and the accumulated
        // multiplicity is bounded by the original degree. Invert Frobenius
        // on coefficients as well as dividing the exponents by p.
        let p = id.characteristic();
        let stride = usize::try_from(p).expect("p <= degree of the residual");
        scale *= stride;
        a = FieldPoly::new(
            c.iter()
                .step_by(stride)
                .map(|coefficient| (1..id.degree()).fold(coefficient.clone(), |v, _| v.pow(p)))
                .collect(),
        );
    }
    components.sort_unstable_by_key(|(_, m)| *m);
    components
}

fn distinct_degree<F: FieldIdentity>(
    mut b: FieldPoly<F>,
    witness: &F,
    id: &FieldId,
) -> Vec<(FieldPoly<F>, usize)> {
    let mut blocks = Vec::new();
    let x = FieldPoly::monomial(witness.one_like(), 1);
    let mut residue = x.clone();
    let mut d = 1;
    while d <= (b.len() - 1) / 2 {
        residue = q_frobenius(&residue, &b, witness, id.degree(), id.characteristic());
        let g = frobenius_gcd(&b, &residue, &x);
        if !is_one(&g) {
            b = exact_quotient(&b, &g);
            blocks.push((g, d));
            if is_one(&b) {
                return blocks;
            }
            residue = residue.div_rem_resolved(&b).1;
        }
        d += 1;
    }
    let degree = b.len() - 1;
    blocks.push((b, degree));
    blocks
}

struct Splitter<'a, F> {
    witness: &'a F,
    id: FieldId,
    state: u64,
}

impl<F: FieldIdentity> Splitter<'_, F> {
    fn equal_degree(
        &mut self,
        block: FieldPoly<F>,
        d: usize,
        multiplicity: NonZeroUsize,
        factors: &mut Vec<PolynomialFactor<F>>,
    ) -> Result<(), FieldError> {
        let mut stack = vec![block];
        while let Some(b) = stack.pop() {
            if b.len() - 1 == d {
                factors.push(PolynomialFactor {
                    polynomial: b,
                    multiplicity,
                });
                continue;
            }
            loop {
                let a = self.random_residue(b.len() - 1)?;
                let Some(mut left) = self.try_split(&b, d, &a) else {
                    continue;
                };
                let mut right = exact_quotient(&b, &left);
                if canonical_cmp(&left, &right).is_gt() {
                    core::mem::swap(&mut left, &mut right);
                }
                stack.push(right);
                stack.push(left);
                break;
            }
        }
        Ok(())
    }

    fn random_residue(&mut self, n: usize) -> Result<FieldPoly<F>, FieldError> {
        let p = self.id.characteristic();
        let threshold = p.wrapping_neg() % p;
        let mut coords = vec![0; self.id.degree()];
        let mut coefficients = Vec::with_capacity(n);
        for _ in 0..n {
            for c in &mut coords {
                // Discard the incomplete residue cycle of length 2^64 mod p.
                loop {
                    let word = splitmix64(&mut self.state);
                    if word >= threshold {
                        *c = word % p;
                        break;
                    }
                }
            }
            coefficients.push(self.witness.from_prime_coords(&coords)?);
        }
        Ok(FieldPoly::new(coefficients))
    }

    fn try_split(&self, b: &FieldPoly<F>, d: usize, a: &FieldPoly<F>) -> Option<FieldPoly<F>> {
        let g = FieldPoly::gcd_resolved(b.clone(), a.clone());
        if !is_one(&g) {
            return (g != *b).then_some(g);
        }

        let p = self.id.characteristic();
        // Sum the absolute trace in characteristic two. In odd characteristic
        // the product has exponent ((p-1)/2) * (1+p+...+p^(sd-1)).
        let mut v = if p == 2 {
            a.clone()
        } else {
            pow_mod(a, (p - 1) / 2, b, self.witness)
        };
        let mut h = v.clone();
        for i in 0..d {
            for j in 0..self.id.degree() {
                if i == 0 && j == 0 {
                    continue;
                }
                if p == 2 {
                    v = binary_square_mod(&v, b);
                    h = h.add_resolved(&v, false);
                } else {
                    v = pow_mod(&v, p, b, self.witness);
                    h = mul_mod(&h, &v, b);
                }
            }
        }
        if p != 2 {
            h = h.add_resolved(&FieldPoly::one_like(self.witness), true);
        }
        let g = FieldPoly::gcd_resolved(b.clone(), h);
        (!is_one(&g) && g != *b).then_some(g)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gfp::Fp;

    #[test]
    fn odd_extension_uses_all_prime_coordinates() {
        use crate::gfpn::quotient::Gf9;

        let u = Gf9::new(Fp::new(0), Fp::new(1));
        let roots = [u, u.one_like(), u + u.one_like()];
        let product = FieldPoly::from_roots(&roots);
        let cube = &(&product * &product) * &product;
        let result = factor(&cube).unwrap();
        assert_eq!(result.factors.len(), roots.len());
        for root in roots {
            let linear = FieldPoly::from_roots(&[root]);
            assert!(result
                .factors
                .iter()
                .any(|term| term.polynomial == linear && term.multiplicity.get() == 3));
        }
    }

    #[test]
    fn trivial_splits_retry_and_zero_divisors_split_directly() {
        let one = Fp::<5>::new(1);
        let splitter = Splitter {
            witness: &one,
            id: one.field_id(),
            state: 0,
        };
        let block = FieldPoly::from_roots(&[Fp::new(0), one]);
        let x = FieldPoly::monomial(one, 1);
        assert_eq!(
            splitter.try_split(&block, 1, &FieldPoly::zero_like(&one)),
            None
        );
        assert_eq!(
            splitter.try_split(&block, 1, &FieldPoly::constant(one)),
            None
        );
        assert_eq!(splitter.try_split(&block, 1, &x), Some(x));
    }
}

//! Complete irreducibility validation for finite-field polynomials by Rabin's
//! criterion (`@/citation/Rabin1980`), with a certificate that lets a
//! quotient-field constructor reuse the validation.

use std::sync::Arc;

use crate::field::extension::{
    Basis, CertificateBasis, ExtensionCertificate, FactorWitness, FieldError, FieldId,
    FieldIdentity, ModulusId,
};
use crate::field::runtime_prime::RuntimePrime;
use crate::field::{FieldPoly, FiniteField};
use crate::BitPoly;

/// Evidence that a polynomial is irreducible over a named finite field.
///
/// The certificate owns the canonical base-field identity and modulus
/// description used by the decision procedure.  It is therefore cheap to
/// clone and can be promoted to an [`ExtensionCertificate`] by quotient-field
/// constructors without repeating the irreducibility test.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IrreducibilityCertificate(Arc<IrreducibilityCertificateRepr>);

#[derive(Debug, PartialEq, Eq)]
struct IrreducibilityCertificateRepr {
    base_id: FieldId,
    modulus: ModulusId,
    method: IrreducibilityMethod,
}

impl IrreducibilityCertificate {
    /// Returns the identity of the coefficient field.
    pub fn base_id(&self) -> &FieldId {
        &self.0.base_id
    }

    /// Returns the canonical modulus recorded by this certificate.
    pub fn modulus(&self) -> &ModulusId {
        &self.0.modulus
    }

    /// Returns the complete decision procedure that produced this evidence.
    pub fn method(&self) -> IrreducibilityMethod {
        self.0.method
    }

    /// Promotes this evidence to a certificate for the polynomial quotient
    /// extension named by the base and modulus.
    ///
    /// # Panics
    ///
    /// Panics only if the internally stored certificate is inconsistent with
    /// [`ModulusId`] or [`FieldId`] invariants.  Such a value cannot be
    /// produced by [`prove_irreducible`].
    pub fn extension_certificate(&self) -> ExtensionCertificate {
        let extension = FieldId::quotient(
            self.base_id().clone(),
            self.modulus().clone(),
            Basis::Polynomial,
        )
        .expect("an irreducibility certificate stores a modulus over its base");
        ExtensionCertificate::from_parts(
            self.base_id().clone(),
            extension,
            CertificateBasis::Proved,
        )
        .expect("an irreducibility certificate stores a tower quotient")
    }
}

/// Complete algorithms that can provide irreducibility evidence.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IrreducibilityMethod {
    /// Rabin's finite-field irreducibility criterion (`@/citation/Rabin1980`).
    Rabin,
    /// Distinct-degree factor detection.
    DistinctDegree,
    /// A verified repository polynomial registry entry.
    Registry,
}

/// Decides whether `f` is irreducible over the field represented by `witness`.
///
/// The decision uses Rabin's criterion.  For a monic degree-`n` polynomial
/// over $𝔽_q$, it checks
/// `x^(q^n) = x (mod f)` and
/// `gcd(f, x^(q^(n/r)) - x) = 1` for every distinct prime `r` dividing `n`.
/// The required powers are computed by iterating the absolute Frobenius
/// `d = [B : GF(p)]` times per `q`-Frobenius step, so neither `q` nor any
/// `q^k` exponent has to fit in a machine integer. Over GF(2) each step
/// is a packed modular square on [`BitPoly`].
///
/// The coefficient identities are checked before arithmetic, and the
/// resulting modulus is stored in canonical prime coordinates.  A failed
/// gcd is reported as either a base-field root or a proper factor; when the
/// final Rabin equality fails, a distinct-degree scan supplies the witness
/// factor class.
///
/// # Errors
///
/// - [`FieldError::ModulusDegreeTooSmall`] for a constant or zero polynomial.
/// - [`FieldError::NonMonicModulus`] when the leading coefficient is not one.
/// - [`FieldError::IdentityMismatch`] when a coefficient belongs to a
///   different runtime field than `witness`.
/// - [`FieldError::ReducibleModulus`] with a [`FactorWitness`] when a proper
///   factor class is found.
/// - [`FieldError::UnsupportedSize`] if canonical modulus-coordinate storage
///   cannot be sized for the input degree.
///
/// # Complexity
///
/// Let `n` be the polynomial degree, `d` the base-field degree over its prime
/// field, and `p` its characteristic.  Rabin's checks use
/// `O(d log p · n)` modular polynomial multiplications plus the gcds for the
/// distinct prime divisors of `n`; with the schoolbook polynomial substrate
/// this is `O(d log p · n^3)` field operations in the conservative worst case.
/// A distinct-degree scan is run only to obtain a witness after the final
/// Rabin equality fails and has the same polynomial-operation bound.
pub fn prove_irreducible<F: FieldIdentity>(
    f: &FieldPoly<F>,
    witness: &F,
) -> Result<IrreducibilityCertificate, FieldError> {
    let degree = f
        .degree()
        .ok_or(FieldError::ModulusDegreeTooSmall { degree: 0 })?;
    let base_id = witness.field_id();

    if degree == 0 {
        return Err(FieldError::ModulusDegreeTooSmall { degree: 0 });
    }

    for coefficient in f.iter() {
        let found = coefficient.field_id();
        if found != base_id {
            return Err(FieldError::IdentityMismatch {
                expected: base_id.clone(),
                found,
            });
        }
    }

    if !f
        .leading_coeff()
        .expect("a non-zero polynomial has a leading coefficient")
        .is_one()
    {
        return Err(FieldError::NonMonicModulus);
    }

    let coefficient_count = degree
        .checked_add(1)
        .ok_or_else(|| unsupported_size(degree, base_id.characteristic()))?;
    let coordinate_count = coefficient_count
        .checked_mul(base_id.degree())
        .ok_or_else(|| unsupported_size(degree, base_id.characteristic()))?;
    let modulus = modulus_id(f, &base_id, coordinate_count);

    if base_id.characteristic() == 2 && base_id.degree() == 1 {
        let coefficients = modulus.coefficients();
        let packed =
            BitPoly::from_binary_coefficients(coefficients.len(), coefficients.iter().copied());
        packed_rabin(&packed, degree).prove()
    } else {
        prove_with_field_arithmetic(f, witness, degree, &base_id)
    }
    .map_err(|witness| FieldError::ReducibleModulus { witness })?;
    Ok(certificate(base_id, modulus, IrreducibilityMethod::Rabin))
}

fn prove_with_field_arithmetic<F: FieldIdentity>(
    f: &FieldPoly<F>,
    witness: &F,
    degree: usize,
    base_id: &FieldId,
) -> Result<(), FactorWitness> {
    Rabin {
        degree,
        x: FieldPoly::monomial(witness.one_like(), 1),
        next: |value: &FieldPoly<F>| {
            q_frobenius(
                value,
                f,
                witness,
                base_id.degree(),
                base_id.characteristic(),
            )
        },
        gcd_degree: |value: &FieldPoly<F>, x: &FieldPoly<F>| {
            let gcd = FieldPoly::gcd(f, &(value - x));
            (!is_one(&gcd)).then(|| {
                gcd.degree()
                    .expect("a gcd with a nonzero modulus is nonzero")
            })
        },
    }
    .prove()
}

pub(crate) fn is_irreducible_binary(f: &BitPoly) -> bool {
    let Some(degree @ 1..) = f.degree() else {
        return false;
    };
    matches!(packed_rabin(f, degree).check(), Ok(true))
}

fn packed_rabin(
    f: &BitPoly,
    degree: usize,
) -> Rabin<
    BitPoly,
    impl Fn(&BitPoly) -> BitPoly + '_,
    impl Fn(&BitPoly, &BitPoly) -> Option<usize> + '_,
> {
    Rabin {
        degree,
        x: BitPoly::from_exponents(&[1]),
        next: |value: &BitPoly| value.square_mod(f),
        gcd_degree: |value: &BitPoly, x: &BitPoly| f.gcd(&(value + x)).degree().filter(|&d| d > 0),
    }
}

// Both representations visit the same gcd targets in witness-priority order.
struct Rabin<P, Next, Gcd> {
    degree: usize,
    x: P,
    next: Next,
    gcd_degree: Gcd,
}

impl<P: PartialEq, Next: Fn(&P) -> P, Gcd: Fn(&P, &P) -> Option<usize>> Rabin<P, Next, Gcd> {
    fn check_factor(&self, value: &P, step: usize) -> Result<(), FactorWitness> {
        let Some(degree) = (self.gcd_degree)(value, &self.x) else {
            return Ok(());
        };
        Err(if step == 1 {
            FactorWitness::BaseFieldRoot
        } else if degree == self.degree {
            FactorWitness::DistinctDegreeSplit { degree: step }
        } else {
            FactorWitness::ProperFactor { degree }
        })
    }

    // A failed final equality decides reducibility without identifying a factor.
    fn check(&self) -> Result<bool, FactorWitness> {
        if self.degree == 1 {
            return Ok(true);
        }
        let mut value = (self.next)(&self.x);
        self.check_factor(&value, 1)?;

        let mut targets: Vec<_> = prime_divisors(self.degree)
            .into_iter()
            .map(|prime| self.degree / prime)
            .filter(|&target| target > 1)
            .collect();
        targets.sort_unstable();
        let mut step = 1;
        for target in targets {
            for _ in step..target {
                value = (self.next)(&value);
            }
            step = target;
            self.check_factor(&value, step)?;
        }
        for _ in step..self.degree {
            value = (self.next)(&value);
        }
        Ok(value == self.x)
    }

    fn prove(self) -> Result<(), FactorWitness> {
        if self.check()? {
            return Ok(());
        }
        // Every reducible polynomial has an irreducible factor of degree ≤ n/2.
        let mut value = (self.next)(&self.x);
        for step in 1..=self.degree / 2 {
            self.check_factor(&value, step)?;
            value = (self.next)(&value);
        }
        // Defensive result for a malformed field implementation.
        Err(FactorWitness::ProperFactor {
            degree: self.degree - 1,
        })
    }
}

/// Certifies a monic polynomial over the runtime-selected prime field GF(`p`).
///
/// Supply canonical residues in ascending degree order, ending with one.
///
/// # Errors
///
/// Returns [`FieldError::CharacteristicOutOfRange`] outside `1 < p <= 2^63`
/// and [`FieldError::CompositeCharacteristic`] for a composite `p` in range.
/// A list with fewer than two coefficients returns [`FieldError::ModulusDegreeTooSmall`].
/// A coefficient at or above `p` returns [`FieldError::CoordinateOutOfRange`].
/// A final residue other than one returns [`FieldError::NonMonicModulus`].
/// A reducible polynomial returns [`FieldError::ReducibleModulus`] with its factor witness.
///
/// # Complexity
///
/// Primality validation uses `O(log p)` modular multiplications and coefficient
/// conversion is linear. For degree `n`, [`prove_irreducible`] uses
/// `O(n^3 log p)` field operations in the conservative worst case.
pub fn prove_irreducible_over_prime(
    p: u64,
    coefficients: &[u64],
) -> Result<IrreducibilityCertificate, FieldError> {
    let base = RuntimePrime::new(p, 0)?;
    if coefficients.len() < 2 {
        return Err(FieldError::ModulusDegreeTooSmall { degree: 0 });
    }
    let coefficients = coefficients
        .iter()
        .enumerate()
        .map(|(index, &value)| base.with_coordinate(index, value))
        .collect::<Result<Vec<_>, _>>()?;
    if !coefficients.last().is_some_and(FiniteField::is_one) {
        return Err(FieldError::NonMonicModulus);
    }
    prove_irreducible(&FieldPoly::new(coefficients), &base)
}

fn certificate(
    base_id: FieldId,
    modulus: ModulusId,
    method: IrreducibilityMethod,
) -> IrreducibilityCertificate {
    IrreducibilityCertificate(Arc::new(IrreducibilityCertificateRepr {
        base_id,
        modulus,
        method,
    }))
}

fn modulus_id<F: FieldIdentity>(
    polynomial: &FieldPoly<F>,
    base_id: &FieldId,
    coordinate_count: usize,
) -> ModulusId {
    let mut coordinates = Vec::with_capacity(coordinate_count);
    let mut coefficient_coordinates = Vec::new();
    for coefficient in polynomial.iter() {
        coefficient.write_prime_coords(&mut coefficient_coordinates);
        coordinates.extend_from_slice(&coefficient_coordinates);
    }
    ModulusId::new(base_id, coordinates)
        .expect("validated polynomial coefficients produce a valid modulus identity")
}

fn unsupported_size(degree: usize, characteristic: u64) -> FieldError {
    FieldError::UnsupportedSize {
        degree,
        characteristic,
    }
}

fn is_one<F: FiniteField>(polynomial: &FieldPoly<F>) -> bool {
    polynomial.degree() == Some(0) && polynomial.leading_coeff().is_some_and(FiniteField::is_one)
}

fn prime_divisors(mut value: usize) -> Vec<usize> {
    let mut divisors = Vec::new();
    let mut factor = 2usize;
    while factor <= value / factor {
        if value.is_multiple_of(factor) {
            divisors.push(factor);
            while value.is_multiple_of(factor) {
                value /= factor;
            }
        }
        factor += 1;
    }
    if value > 1 {
        divisors.push(value);
    }
    divisors
}

fn q_frobenius<F: FieldIdentity>(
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

fn pow_mod<F: FieldIdentity>(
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

fn mul_mod<F: FieldIdentity>(
    left: &FieldPoly<F>,
    right: &FieldPoly<F>,
    modulus: &FieldPoly<F>,
) -> FieldPoly<F> {
    let product = left * right;
    let (_, remainder) = product.div_rem(modulus);
    remainder
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::field::extension::{FactorWitness, FieldError, FieldIdentity};
    use crate::field::{ConstField, FieldPoly, FiniteField};
    use crate::gfp::Fp;
    use crate::gfpn::{ExtConfig, QuadraticExt};

    fn check_binary(f: &BitPoly) {
        let field_poly = FieldPoly::from(f);
        let proof = prove_irreducible(&field_poly, &Fp::<2>::zero());
        let packed = f.is_irreducible();
        assert_eq!(packed, proof.is_ok(), "{f:?}");
        let Some(degree @ 1..) = f.degree() else {
            assert_eq!(proof, Err(FieldError::ModulusDegreeTooSmall { degree: 0 }));
            return;
        };

        let witness = Fp::<2>::zero();
        let base_id = witness.field_id();
        let expected = prove_with_field_arithmetic(&field_poly, &witness, degree, &base_id)
            .map(|()| {
                let coordinates = field_poly.iter().map(|c| c.value()).collect();
                let modulus = ModulusId::new(&base_id, coordinates).unwrap();
                certificate(base_id, modulus, IrreducibilityMethod::Rabin)
            })
            .map_err(|witness| FieldError::ReducibleModulus { witness });
        assert_eq!(proof, expected, "{f:?}");

        if degree < 128 {
            let word = u128::from(f.words()[0])
                | (u128::from(f.words().get(1).copied().unwrap_or(0)) << 64);
            assert_eq!(
                packed,
                crate::primitive_polys::is_irreducible_u128(word, degree as u32),
                "{f:?}"
            );
            if let Ok(word) = u64::try_from(word) {
                assert_eq!(
                    packed,
                    crate::gf2m::Gf2mField::candidate(word).is_irreducible_rabin(),
                    "{f:?}"
                );
            }
        }
    }

    #[test]
    fn binary_irreducibility_exhaustive_through_degree_16() {
        for word in 0..1 << 17 {
            check_binary(&BitPoly::from_words(vec![word]));
        }
    }

    #[test]
    fn binary_irreducibility_seeded_and_multiword() {
        let mut seed = 0xda30_ba0f;
        for degree in (17usize..=129).chain([191, 192, 193, 256]) {
            for _ in 0..4 {
                let mut words: Vec<_> = (0..=degree / 64)
                    .map(|_| crate::rng::splitmix64(&mut seed))
                    .collect();
                let top = 1 << (degree % 64);
                words[degree / 64] = top | (words[degree / 64] & (top - 1));
                check_binary(&BitPoly::from_words(words));
            }
        }
        // Φ_(3^5) is irreducible because 2 has order 162 modulo 243.
        let cyclotomic = BitPoly::from_exponents(&[162, 81, 0]);
        assert!(cyclotomic.is_irreducible());
        check_binary(&cyclotomic);
        check_binary(&(&cyclotomic * &cyclotomic));
    }

    #[test]
    fn binary_irreducibility_preserves_witness_priority() {
        let quadratic = BitPoly::from_exponents(&[2, 1, 0]);
        let cubic = BitPoly::from_exponents(&[3, 1, 0]);
        let other_cubic = BitPoly::from_exponents(&[3, 2, 0]);
        let quartic = BitPoly::from_exponents(&[4, 1, 0]);
        let sextic = &quadratic * &quartic;
        for (f, expected) in [
            (
                &sextic * &BitPoly::from_exponents(&[1]),
                FactorWitness::BaseFieldRoot,
            ),
            (
                &cubic * &other_cubic,
                FactorWitness::DistinctDegreeSplit { degree: 3 },
            ),
            // At degree 12 the degree-4 check sees both factors, degree 6 only one.
            (&sextic * &sextic, FactorWitness::ProperFactor { degree: 6 }),
            // Prime degree, so only the scan after the failed equality finds a factor.
            (
                &quadratic * &cubic,
                FactorWitness::ProperFactor { degree: 2 },
            ),
        ] {
            let poly = FieldPoly::from(&f);
            let coefficients: Vec<_> = poly.iter().map(|c| c.value()).collect();
            let error = Err(FieldError::ReducibleModulus { witness: expected });
            assert_eq!(prove_irreducible(&poly, &Fp::<2>::zero()), error);
            assert_eq!(prove_irreducible_over_prime(2, &coefficients), error);
            assert!(!f.is_irreducible());
        }
    }

    fn fp2_modulus() -> FieldPoly<Fp<2>> {
        FieldPoly::new(vec![
            Fp::new(1),
            Fp::new(1),
            Fp::new(0),
            Fp::new(0),
            Fp::new(1),
        ])
    }

    #[test]
    fn runtime_prime_proof_rejects_invalid_characteristics() {
        for p in [0, 1, (1 << 63) + 1] {
            assert_eq!(
                prove_irreducible_over_prime(p, &[1, 1]),
                Err(FieldError::CharacteristicOutOfRange { characteristic: p })
            );
        }
        for p in [9, 1 << 63] {
            assert_eq!(
                prove_irreducible_over_prime(p, &[1, 1]),
                Err(FieldError::CompositeCharacteristic { characteristic: p })
            );
        }
    }

    #[test]
    fn runtime_prime_proof_rejects_invalid_moduli() {
        assert_eq!(
            prove_irreducible_over_prime(7, &[0, 0, 1]),
            Err(FieldError::ReducibleModulus {
                witness: FactorWitness::BaseFieldRoot,
            })
        );
        for coefficients in [&[][..], &[1][..]] {
            assert_eq!(
                prove_irreducible_over_prime(7, coefficients),
                Err(FieldError::ModulusDegreeTooSmall { degree: 0 })
            );
        }
        for coefficients in [&[1, 2][..], &[1, 1, 0][..]] {
            assert_eq!(
                prove_irreducible_over_prime(7, coefficients),
                Err(FieldError::NonMonicModulus)
            );
        }
        assert_eq!(
            prove_irreducible_over_prime(7, &[1, 7, 1]),
            Err(FieldError::CoordinateOutOfRange {
                index: 1,
                value: 7,
                characteristic: 7,
            })
        );
    }

    #[test]
    fn accepts_gf2_irreducible_polynomial_and_builds_reusable_certificate() {
        let witness = Fp::<2>::zero();
        let certificate = prove_irreducible(&fp2_modulus(), &witness).unwrap();

        assert_eq!(certificate.method(), IrreducibilityMethod::Rabin);
        assert_eq!(certificate.base_id(), &witness.field_id());
        assert_eq!(certificate.modulus().coefficients(), &[1, 1, 0, 0, 1]);

        let extension = certificate.extension_certificate();
        assert_eq!(extension.relative_degree(), 4);
        assert_eq!(
            extension.basis(),
            crate::field::extension::CertificateBasis::Proved
        );
        let extension_id = FieldId::quotient(
            certificate.base_id().clone(),
            certificate.modulus().clone(),
            crate::field::extension::Basis::Polynomial,
        )
        .unwrap();
        assert!(extension.matches(certificate.base_id(), &extension_id,));
    }

    #[test]
    fn rejects_gf2_polynomial_with_a_base_field_root() {
        let witness = Fp::<2>::zero();
        let polynomial = FieldPoly::new(vec![Fp::new(1), Fp::new(0), Fp::new(1)]);

        assert_eq!(
            prove_irreducible(&polynomial, &witness),
            Err(FieldError::ReducibleModulus {
                witness: FactorWitness::BaseFieldRoot,
            })
        );
    }

    #[test]
    fn accepts_gf5_irreducible_cubic() {
        let witness = Fp::<5>::zero();
        let polynomial = FieldPoly::new(vec![Fp::new(1), Fp::new(1), Fp::new(0), Fp::new(1)]);

        assert_eq!(
            prove_irreducible(&polynomial, &witness).unwrap().method(),
            IrreducibilityMethod::Rabin
        );
    }

    #[test]
    fn identifies_a_gf5_distinct_degree_factor_class_without_a_root() {
        let witness = Fp::<5>::zero();
        // (x² + 2)(x² + 3) = x⁴ + 1.  Both factors are irreducible over GF(5).
        let polynomial = FieldPoly::new(vec![
            Fp::new(1),
            Fp::new(0),
            Fp::new(0),
            Fp::new(0),
            Fp::new(1),
        ]);

        assert_eq!(
            prove_irreducible(&polynomial, &witness),
            Err(FieldError::ReducibleModulus {
                witness: FactorWitness::DistinctDegreeSplit { degree: 2 },
            })
        );
    }

    #[test]
    fn identifies_a_gf5_proper_factor_after_the_final_rabin_check() {
        let witness = Fp::<5>::zero();
        // (x² + 2)(x³ + x + 1) has no base-field root, but is reducible.
        let polynomial = FieldPoly::new(vec![
            Fp::new(2),
            Fp::new(2),
            Fp::new(1),
            Fp::new(3),
            Fp::new(0),
            Fp::new(1),
        ]);

        assert_eq!(
            prove_irreducible(&polynomial, &witness),
            Err(FieldError::ReducibleModulus {
                witness: FactorWitness::ProperFactor { degree: 2 },
            })
        );
    }

    struct Gf9Config;

    impl ExtConfig for Gf9Config {
        type BaseField = Fp<3>;
        const NON_RESIDUE: Fp<3> = Fp::<3>::new(2);
    }

    type Gf9 = QuadraticExt<Gf9Config>;

    struct Gf7Beta6Config;

    impl ExtConfig for Gf7Beta6Config {
        type BaseField = Fp<7>;
        const NON_RESIDUE: Fp<7> = Fp::<7>::new(6);
    }

    struct Gf7Beta3Config;

    impl ExtConfig for Gf7Beta3Config {
        type BaseField = Fp<7>;
        const NON_RESIDUE: Fp<7> = Fp::<7>::new(3);
    }

    struct Gf13Beta2Config;

    impl ExtConfig for Gf13Beta2Config {
        type BaseField = Fp<13>;
        const NON_RESIDUE: Fp<13> = Fp::<13>::new(2);
    }

    struct Gf7CubicBeta3Config;

    impl ExtConfig for Gf7CubicBeta3Config {
        type BaseField = Fp<7>;
        const NON_RESIDUE: Fp<7> = Fp::<7>::new(3);
    }

    struct Gf7CubicBeta2Config;

    impl ExtConfig for Gf7CubicBeta2Config {
        type BaseField = Fp<7>;
        const NON_RESIDUE: Fp<7> = Fp::<7>::new(2);
    }

    struct Gf9BetaOnePlusUConfig;

    impl ExtConfig for Gf9BetaOnePlusUConfig {
        type BaseField = Gf9;
        const NON_RESIDUE: Gf9 = QuadraticExt::new(Fp::<3>::new(1), Fp::<3>::new(1));
    }

    type Gf81 = QuadraticExt<Gf9BetaOnePlusUConfig>;

    fn assert_binomial_irreducible<C: ExtConfig>(degree: usize)
    where
        C::BaseField: ConstField + FieldIdentity,
    {
        let witness = <C::BaseField as ConstField>::zero();
        let beta = C::mul_by_non_residue(<C::BaseField as ConstField>::one());
        let zero = witness.zero_like();
        let one = witness.one_like();
        let coefficients = match degree {
            2 => vec![-beta, zero, one],
            3 => vec![-beta, zero, zero, one],
            _ => panic!("test helper only covers quadratic and cubic moduli"),
        };
        let modulus = FieldPoly::new(coefficients);
        let certificate = prove_irreducible(&modulus, &witness).unwrap();
        assert_eq!(certificate.method(), IrreducibilityMethod::Rabin);
    }

    #[test]
    fn ext_config_moduli_are_irreducible() {
        // The moduli declared by the in-tree `ExtConfig` implementations. A
        // value repeats where independent configs declare the same modulus.
        assert_binomial_irreducible::<Gf7Beta6Config>(2);
        assert_binomial_irreducible::<Gf7Beta3Config>(2);
        assert_binomial_irreducible::<Gf13Beta2Config>(2);
        assert_binomial_irreducible::<Gf7CubicBeta3Config>(3);
        assert_binomial_irreducible::<Gf7CubicBeta2Config>(3);
        assert_binomial_irreducible::<Gf9Config>(2);
        assert_binomial_irreducible::<Gf9BetaOnePlusUConfig>(2);

        struct Fp251QuadraticConfig;
        impl ExtConfig for Fp251QuadraticConfig {
            type BaseField = Fp<251>;
            const NON_RESIDUE: Fp<251> = Fp::<251>::new(250);
        }
        assert_binomial_irreducible::<Fp251QuadraticConfig>(2);

        struct Fp65537QuadraticConfig;
        impl ExtConfig for Fp65537QuadraticConfig {
            type BaseField = Fp<65537>;
            const NON_RESIDUE: Fp<65537> = Fp::<65537>::new(3);
        }
        assert_binomial_irreducible::<Fp65537QuadraticConfig>(2);

        let tower_witness = Gf9::zero();
        let tower_beta = Gf9::new(Fp::<3>::new(1), Fp::<3>::new(1));
        let tower_modulus = FieldPoly::new(vec![
            -tower_beta,
            tower_witness.zero_like(),
            tower_witness.one_like(),
        ]);
        assert_eq!(
            prove_irreducible(&tower_modulus, &tower_witness)
                .unwrap()
                .method(),
            IrreducibilityMethod::Rabin
        );
        let tower_extension = Gf81::zero();
        assert_eq!(
            tower_extension.field_id().base(),
            Some(&tower_witness.field_id())
        );
    }

    #[test]
    fn accepts_and_rejects_polynomials_over_a_gf9_base() {
        let witness = Gf9::zero();
        let beta = Gf9::new(Fp::<3>::new(1), Fp::<3>::new(1));
        let irreducible = FieldPoly::new(vec![-beta, witness.zero_like(), witness.one_like()]);
        let reducible = FieldPoly::new(vec![
            -witness.one_like(),
            witness.zero_like(),
            witness.one_like(),
        ]);

        assert_eq!(
            prove_irreducible(&irreducible, &witness).unwrap().method(),
            IrreducibilityMethod::Rabin
        );
        assert!(matches!(
            prove_irreducible(&reducible, &witness),
            Err(FieldError::ReducibleModulus {
                witness: FactorWitness::BaseFieldRoot,
            })
        ));
    }

    #[test]
    fn accepts_a_polynomial_over_a_runtime_gf4_base() {
        let field = crate::gf2m::Gf2mField::new(2, 0b111);
        let witness = field.zero();
        // x² + x + α has no root in GF(4), where α is the class of x.
        let polynomial = FieldPoly::new(vec![
            field.element(2),
            witness.one_like(),
            witness.one_like(),
        ]);

        assert_eq!(
            prove_irreducible(&polynomial, &witness).unwrap().base_id(),
            &witness.field_id()
        );
    }

    #[test]
    fn rejects_non_monic_and_constant_inputs() {
        let witness = Fp::<5>::zero();
        let non_monic = FieldPoly::new(vec![Fp::new(1), Fp::new(2)]);
        let constant = FieldPoly::constant(Fp::<5>::new(1));

        assert_eq!(
            prove_irreducible(&non_monic, &witness),
            Err(FieldError::NonMonicModulus)
        );
        assert_eq!(
            prove_irreducible(&constant, &witness),
            Err(FieldError::ModulusDegreeTooSmall { degree: 0 })
        );
    }
}

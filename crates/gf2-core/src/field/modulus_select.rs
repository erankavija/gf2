//! Deterministic selection of irreducible extension-field moduli.
//!
//! # Candidate order
//!
//! If no registry entry applies, the selector searches the complete finite
//! candidate range in this exact order.  For a base field of order `q` and a
//! requested degree `r`, candidate rank `s` is written in base `q` as
//! `s = c_0 + c_1 q + ... + c_(r-1) q^(r-1)`.  The candidate is
//! `x^r + c_(r-1)x^(r-1) + ... + c_1x + c_0`, so the constant coefficient
//! varies fastest.  Each coefficient's rank is its canonical index, whose
//! prime-field digits are in the coordinate order defined by [`FieldId`].
//! The search returns the first irreducible candidate in ascending rank.
//! When the field order and degree rule out irreducible binomials, the
//! search skips the initial block with only the constant coefficient varying.
//!
//! This order is part of the field identity contract: changing it changes
//! the presentation selected for a serialized field.

use std::fmt;

use crate::field::extension::{
    is_prime_u64, BinaryPrimeExt, FieldError, FieldExtension, FieldId, FieldIdentity, ModulusId,
};
use crate::field::irreducibility::prove_irreducible;
use crate::field::runtime_prime::RuntimePrime;
use crate::field::{FieldPoly, FiniteField};
use crate::gf2m::{Gf2mField_, UintExt};
use crate::gfp::Fp;
use crate::gfpn::QuotientField;
use crate::primitive_polys::PrimitivePolynomialDatabase;

/// The provenance class of a registry modulus.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RegistryProvenance {
    /// A canonical Conway polynomial from the registry's cited source.
    Conway,
    /// A registry polynomial with the primitive guarantee documented by its
    /// source and the adapter.
    VerifiedPrimitive,
    /// A registry polynomial with an irreducibility guarantee, but no
    /// independently established primitivity guarantee.
    VerifiedIrreducible,
}

/// A monic polynomial encoded in canonical coordinates for a registry
/// adapter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegistryEntry {
    coefficients: Vec<u64>,
    provenance: RegistryProvenance,
}

impl RegistryEntry {
    /// Creates an adapter entry.
    ///
    /// `coefficients` are flattened in the same order accepted by
    /// [`ModulusId::new`]: coefficient zero first, with the base field's
    /// canonical coordinates varying fastest.  The selector validates the
    /// degree, coordinate range, and monicity against the requested base.
    pub fn new(coefficients: Vec<u64>, provenance: RegistryProvenance) -> Self {
        Self {
            coefficients,
            provenance,
        }
    }

    /// Returns the flattened canonical coefficient coordinates.
    pub fn coefficients(&self) -> &[u64] {
        &self.coefficients
    }

    /// Returns the registry evidence class.
    pub fn provenance(&self) -> RegistryProvenance {
        self.provenance
    }
}

/// A source of deterministic, pre-verified modulus entries.
///
/// `conway` is queried before `verified`.  An implementation with several
/// entries for one `(base, degree)` pair must return the canonical Conway
/// entry from `conway`; the selector then never lets a non-Conway entry shadow
/// it.  Both methods default to no entry.
pub trait ModulusRegistry {
    /// Returns the canonical Conway entry for `(base, degree)`, if present.
    fn conway(&self, _base: &FieldId, _degree: usize) -> Option<RegistryEntry> {
        None
    }

    /// Returns another entry whose verification evidence is documented by the
    /// adapter, if present.
    fn verified(&self, _base: &FieldId, _degree: usize) -> Option<RegistryEntry> {
        None
    }
}

/// An empty registry, useful for explicitly requesting the deterministic
/// search path.
#[derive(Clone, Copy, Debug, Default)]
pub struct EmptyRegistry;

impl ModulusRegistry for EmptyRegistry {}

/// Distinguishable failures from deterministic modulus selection.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ModulusSelectionError {
    /// The supplied characteristic is outside the range of a prime field identity.
    InvalidCharacteristic(FieldError),
    /// The supplied carrier does not describe a valid prime-characteristic
    /// finite field identity.
    InvalidBase {
        /// Identity reported by the carrier.
        base: FieldId,
        /// Why the identity cannot be used for selection.
        reason: BaseValidationError,
    },
    /// Degree zero has no monic extension modulus candidate.
    NoCandidates {
        /// Identity of the coefficient field.
        base: FieldId,
        /// Requested polynomial degree.
        degree: usize,
    },
    /// The requested coefficients or extension representation cannot be stored.
    UnsupportedSize {
        /// Identity of the coefficient field.
        base: FieldId,
        /// Requested polynomial degree.
        degree: usize,
    },
    /// A registry entry does not satisfy the structural contract for the
    /// requested base and degree.
    InvalidRegistryEntry {
        /// Identity of the coefficient field.
        base: FieldId,
        /// Requested polynomial degree.
        degree: usize,
        /// Evidence class supplied by the adapter.
        provenance: RegistryProvenance,
        /// Structural validation failure.
        error: FieldError,
    },
    /// A structurally valid registry coefficient could not be rebuilt in the
    /// supplied carrier.
    RegistryMaterialization {
        /// Identity of the coefficient field.
        base: FieldId,
        /// Requested polynomial degree.
        degree: usize,
        /// Coefficient index that failed to materialize.
        coefficient: usize,
        /// Carrier conversion failure.
        error: FieldError,
    },
    /// A fallback candidate could not be rebuilt in the supplied carrier.
    CandidateMaterialization {
        /// Identity of the coefficient field.
        base: FieldId,
        /// Requested polynomial degree.
        degree: usize,
        /// Coefficient index that failed to materialize.
        coefficient: usize,
        /// Carrier conversion failure.
        error: FieldError,
    },
    /// A non-reducibility error occurred while proving a fallback candidate.
    Verification {
        /// Identity of the coefficient field.
        base: FieldId,
        /// Requested polynomial degree.
        degree: usize,
        /// Rank of the candidate in the specified search order, saturated at
        /// `u128::MAX` if it is too large to report exactly.
        rank: u128,
        /// Error returned by the complete irreducibility decision.
        error: FieldError,
    },
    /// The selected modulus could not be materialized as the requested
    /// validated extension witness.
    ExtensionConstruction {
        /// Identity of the coefficient field.
        base: FieldId,
        /// Requested relative extension degree.
        degree: usize,
        /// Validation failure returned by the extension constructor.
        error: FieldError,
    },
}

/// Reasons a coefficient carrier is rejected before candidate enumeration.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum BaseValidationError {
    /// The characteristic is composite; `FieldId` itself deliberately leaves
    /// primality to its caller, while selection requires an actual field.
    CompositeCharacteristic,
    /// The carrier's characteristic disagrees with its identity.
    CharacteristicMismatch,
    /// The carrier's extension degree disagrees with its identity.
    DegreeMismatch,
    /// The identity's cardinality is not representable by the selector.
    CardinalityUnavailable,
}

impl fmt::Display for BaseValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CompositeCharacteristic => f.write_str("base characteristic is composite"),
            Self::CharacteristicMismatch => {
                f.write_str("carrier and identity characteristics differ")
            }
            Self::DegreeMismatch => f.write_str("carrier and identity degrees differ"),
            Self::CardinalityUnavailable => f.write_str("base cardinality is unavailable"),
        }
    }
}

impl fmt::Display for ModulusSelectionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidCharacteristic(error) => error.fmt(f),
            Self::InvalidBase { base, reason } => {
                write!(
                    f,
                    "cannot select over base of degree {}: {reason}",
                    base.degree()
                )
            }
            Self::NoCandidates { degree, .. } => {
                write!(f, "no monic modulus candidates exist for degree {degree}")
            }
            Self::UnsupportedSize { base, degree } => write!(
                f,
                "modulus search for degree {degree} over the degree-{} base is too large",
                base.degree()
            ),
            Self::InvalidRegistryEntry {
                degree,
                provenance,
                error,
                ..
            } => write!(
                f,
                "{provenance:?} registry entry for degree {degree} is invalid: {error}"
            ),
            Self::RegistryMaterialization {
                coefficient, error, ..
            } => write!(
                f,
                "registry coefficient {coefficient} cannot be materialized: {error}"
            ),
            Self::CandidateMaterialization {
                coefficient, error, ..
            } => write!(
                f,
                "candidate coefficient {coefficient} cannot be materialized: {error}"
            ),
            Self::Verification { rank, error, .. } => {
                write!(f, "candidate rank {rank} could not be verified: {error}")
            }
            Self::ExtensionConstruction { degree, error, .. } => write!(
                f,
                "selected modulus for degree {degree} could not construct an extension: {error}"
            ),
        }
    }
}

impl std::error::Error for ModulusSelectionError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InvalidCharacteristic(error)
            | Self::InvalidRegistryEntry { error, .. }
            | Self::RegistryMaterialization { error, .. }
            | Self::CandidateMaterialization { error, .. }
            | Self::Verification { error, .. }
            | Self::ExtensionConstruction { error, .. } => Some(error),
            _ => None,
        }
    }
}

/// A field extension constructible from its base witness and relative degree
/// by deterministic modulus selection.
pub trait SelectExtension: FieldExtension + Sized {
    /// Selects the modulus for the degree-`degree` extension of the field
    /// `base` witnesses and constructs the validated extension witness.
    ///
    /// The same base presentation and degree always produce the same modulus
    /// presentation, selected as by [`select_modulus`].
    ///
    /// # Errors
    ///
    /// Returns [`ModulusSelectionError`] when selection or extension
    /// validation fails, including [`ModulusSelectionError::NoCandidates`]
    /// for degree zero and [`ModulusSelectionError::UnsupportedSize`] when
    /// the requested presentation cannot be represented.
    ///
    /// # Complexity
    ///
    /// Registry selection is linear in the selected modulus coordinates. A
    /// fallback selection additionally performs the complete irreducibility
    /// search described by [`select_modulus`], and extension construction runs
    /// its validating field decision once.
    fn select(base: Self::Base, degree: usize) -> Result<Self, ModulusSelectionError>;
}

impl<F: FieldIdentity> SelectExtension for QuotientField<F> {
    fn select(base: F, degree: usize) -> Result<Self, ModulusSelectionError> {
        let base_id = base.field_id();
        let modulus = select_modulus(&base, degree)?;
        Self::new(base, modulus).map_err(|error| ModulusSelectionError::ExtensionConstruction {
            base: base_id,
            degree,
            error,
        })
    }
}

impl<V: UintExt> SelectExtension for BinaryPrimeExt<V> {
    /// Returns [`ModulusSelectionError::UnsupportedSize`] when
    /// `degree` exceeds [`Gf2mField_::<V>::MAX_DEGREE`].
    fn select(base: Fp<2>, degree: usize) -> Result<Self, ModulusSelectionError> {
        let base_id = base.field_id();
        if degree > Gf2mField_::<V>::MAX_DEGREE {
            return Err(ModulusSelectionError::UnsupportedSize {
                base: base_id,
                degree,
            });
        }

        let modulus = select_modulus(&base, degree)?;
        let tail = modulus.iter().take(degree).enumerate().fold(
            V::ZERO,
            |packed, (index, coefficient)| {
                if coefficient.is_one() {
                    packed | (V::ONE << index as u32)
                } else {
                    packed
                }
            },
        );
        let field = Gf2mField_::<V>::from_modulus_tail(degree, tail);
        Self::new(field).map_err(|error| ModulusSelectionError::ExtensionConstruction {
            base: base_id,
            degree,
            error,
        })
    }
}

/// Selects a modulus using the built-in Conway/verified binary registry and
/// the deterministic verified fallback search.
///
/// The returned [`FieldPoly`] has coefficients in the same field as `base`.
/// In particular, if `base` is a non-prime tower field, all candidate
/// coefficients are elements of that tower field and the result is a
/// relative extension presentation.
///
/// See [`select_modulus_with_registry`] for search order, costs and errors.
pub fn select_modulus<F: FieldIdentity>(
    base: &F,
    degree: usize,
) -> Result<FieldPoly<F>, ModulusSelectionError> {
    select_modulus_with_registry(base, degree, &PrimitivePolynomialDatabase)
}

/// Selects a monic modulus of the requested degree over the runtime-selected
/// prime field GF(`p`), using the registry and search order of [`select_modulus`].
///
/// The returned canonical residues are in ascending degree order, ending with one.
///
/// # Example
///
/// ```
/// use gf2_core::field::{prove_irreducible_over_prime, select_modulus_for_prime};
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let p: u64 = "65521".parse()?;
/// let modulus = select_modulus_for_prime(p, 2)?;
/// let certificate = prove_irreducible_over_prime(p, &modulus)?;
/// assert_eq!(certificate.modulus().degree(), 2);
/// # Ok(())
/// # }
/// ```
///
/// # Errors
///
/// Returns [`ModulusSelectionError::InvalidCharacteristic`] outside `1 < p <= 2^63`
/// and [`ModulusSelectionError::InvalidBase`] for a composite `p` in range.
/// Degree zero and failures in the search return the errors of
/// [`select_modulus_with_registry`].
///
/// # Complexity
///
/// Primality validation uses `O(log p)` modular multiplications. For degree `n`
/// the fallback search visits up to `p^n` candidates, with linear coefficient
/// work and one irreducibility test per candidate.
pub fn select_modulus_for_prime(p: u64, degree: usize) -> Result<Vec<u64>, ModulusSelectionError> {
    if p == 2 {
        let polynomial = select_modulus(&Fp::<2>::new(0), degree)?;
        return Ok(polynomial
            .iter()
            .map(|coefficient| coefficient.value())
            .collect());
    }

    let base_id = FieldId::prime(p).map_err(ModulusSelectionError::InvalidCharacteristic)?;
    let base = RuntimePrime::new(p, 0).map_err(|_| ModulusSelectionError::InvalidBase {
        base: base_id.clone(),
        reason: BaseValidationError::CompositeCharacteristic,
    })?;
    let polynomial = select_modulus_for_validated_base(
        &base,
        degree,
        &PrimitivePolynomialDatabase,
        base_id,
        p.into(),
    )?;
    Ok(polynomial
        .iter()
        .map(|coefficient| coefficient.value())
        .collect())
}

/// Selects a modulus with an explicitly supplied registry adapter.
///
/// The adapter's Conway entries are tried first, followed by its other
/// verified entries. The fallback orders monic polynomials by their coefficient
/// indices, constant coefficient varying fastest, and accepts the first for
/// which [`prove_irreducible`] succeeds. The number of candidates need not fit
/// an integer type.
///
/// # Errors
///
/// Returns [`ModulusSelectionError`] for an invalid base, degree zero,
/// an invalid registry entry, or a failure to construct or verify a candidate.
///
/// # Complexity
///
/// For degree `r` over a field of order `q` and absolute degree `d`,
/// the search can visit up to `q^r` candidates. Each visit uses `O(rd)`
/// coordinate work and one irreducibility test.
pub fn select_modulus_with_registry<F: FieldIdentity, R: ModulusRegistry>(
    base: &F,
    degree: usize,
    registry: &R,
) -> Result<FieldPoly<F>, ModulusSelectionError> {
    let (base_id, order) = validate_base(base)?;
    select_modulus_for_validated_base(base, degree, registry, base_id, order)
}

fn select_modulus_for_validated_base<F: FieldIdentity, R: ModulusRegistry>(
    base: &F,
    degree: usize,
    registry: &R,
    base_id: FieldId,
    order: u128,
) -> Result<FieldPoly<F>, ModulusSelectionError> {
    if degree == 0 {
        return Err(ModulusSelectionError::NoCandidates {
            base: base_id,
            degree,
        });
    }

    if let Some(entry) = registry.conway(&base_id, degree) {
        return materialize_registry_entry(base, &base_id, degree, entry);
    }
    if let Some(entry) = registry.verified(&base_id, degree) {
        return materialize_registry_entry(base, &base_id, degree, entry);
    }

    let mut indices = Vec::new();
    indices
        .try_reserve_exact(degree)
        .map_err(|_| ModulusSelectionError::UnsupportedSize {
            base: base_id.clone(),
            degree,
        })?;
    indices.resize(degree, 0u128);
    if degree > 1 && !admits_irreducible_binomial(order, degree) {
        indices[1] = 1;
    }

    loop {
        let candidate = materialize_candidate(base, &base_id, &indices)?;
        match prove_irreducible(&candidate, &base.zero_like()) {
            Ok(_) => return Ok(candidate),
            Err(FieldError::ReducibleModulus { .. }) => {}
            Err(error) => {
                let rank = indices.iter().rev().fold(0u128, |rank, &index| {
                    rank.saturating_mul(order).saturating_add(index)
                });
                return Err(ModulusSelectionError::Verification {
                    base: base_id,
                    degree,
                    rank,
                    error,
                });
            }
        }
        if !advance_indices(&mut indices, order) {
            break;
        }
    }

    Err(ModulusSelectionError::NoCandidates {
        base: base_id,
        degree,
    })
}

/// Selects a modulus and returns its canonical identity representation.
///
/// This is the identity-facing companion to [`select_modulus`].  The
/// polynomial decision still runs over the supplied carrier so fallback
/// candidates receive full irreducibility verification.
pub fn select_modulus_id<F: FieldIdentity>(
    base: &F,
    degree: usize,
) -> Result<ModulusId, ModulusSelectionError> {
    let polynomial = select_modulus(base, degree)?;
    modulus_id(&base.field_id(), &polynomial).map_err(|error| {
        ModulusSelectionError::CandidateMaterialization {
            base: base.field_id(),
            degree,
            coefficient: polynomial.len().saturating_sub(1),
            error,
        }
    })
}

fn validate_base<F: FieldIdentity>(base: &F) -> Result<(FieldId, u128), ModulusSelectionError> {
    let base_id = base.field_id();
    let characteristic = base.characteristic();
    if base_id.characteristic() != characteristic {
        return Err(ModulusSelectionError::InvalidBase {
            base: base_id,
            reason: BaseValidationError::CharacteristicMismatch,
        });
    }
    if base_id.degree() != base.extension_degree() {
        return Err(ModulusSelectionError::InvalidBase {
            base: base_id,
            reason: BaseValidationError::DegreeMismatch,
        });
    }
    if !is_prime_u64(characteristic) {
        return Err(ModulusSelectionError::InvalidBase {
            base: base_id,
            reason: BaseValidationError::CompositeCharacteristic,
        });
    }
    let Some(order) = base_id.order() else {
        return Err(ModulusSelectionError::InvalidBase {
            base: base_id,
            reason: BaseValidationError::CardinalityUnavailable,
        });
    };
    Ok((base_id, order))
}

fn advance_indices(indices: &mut [u128], order: u128) -> bool {
    for index in indices {
        *index += 1;
        if *index < order {
            return true;
        }
        *index = 0;
    }
    false
}

fn admits_irreducible_binomial(order: u128, degree: usize) -> bool {
    // Every prime dividing the degree must divide q - 1. If 4 divides
    // the degree, then x^4 - a must also be able to be irreducible.
    if degree.is_multiple_of(4) && order % 4 != 1 {
        return false;
    }
    let mut remainder = degree;
    let mut factor = 2;
    while factor <= remainder / factor {
        if remainder.is_multiple_of(factor) {
            if !(order - 1).is_multiple_of(factor as u128) {
                return false;
            }
            while remainder.is_multiple_of(factor) {
                remainder /= factor;
            }
        }
        factor += 1;
    }
    (order - 1).is_multiple_of(remainder as u128)
}

fn materialize_registry_entry<F: FieldIdentity>(
    base: &F,
    base_id: &FieldId,
    degree: usize,
    entry: RegistryEntry,
) -> Result<FieldPoly<F>, ModulusSelectionError> {
    let provenance = entry.provenance;
    let modulus = ModulusId::new(base_id, entry.coefficients).map_err(|error| {
        ModulusSelectionError::InvalidRegistryEntry {
            base: base_id.clone(),
            degree,
            provenance,
            error,
        }
    })?;
    if modulus.degree() != degree {
        return Err(ModulusSelectionError::InvalidRegistryEntry {
            base: base_id.clone(),
            degree,
            provenance,
            error: FieldError::ModulusDegreeTooSmall {
                degree: modulus.degree(),
            },
        });
    }

    let coefficients = (0..=degree)
        .map(|index| {
            base.from_prime_coords(modulus.coefficient(index))
                .map_err(|error| ModulusSelectionError::RegistryMaterialization {
                    base: base_id.clone(),
                    degree,
                    coefficient: index,
                    error,
                })
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(FieldPoly::new(coefficients))
}

fn materialize_candidate<F: FieldIdentity>(
    base: &F,
    base_id: &FieldId,
    indices: &[u128],
) -> Result<FieldPoly<F>, ModulusSelectionError> {
    let degree = indices.len();
    let base_degree = base_id.degree();
    let characteristic = u128::from(base_id.characteristic());
    let coefficient_count =
        degree
            .checked_add(1)
            .ok_or_else(|| ModulusSelectionError::UnsupportedSize {
                base: base_id.clone(),
                degree,
            })?;
    let mut coefficients = Vec::new();
    coefficients
        .try_reserve_exact(coefficient_count)
        .map_err(|_| ModulusSelectionError::UnsupportedSize {
            base: base_id.clone(),
            degree,
        })?;
    let mut coordinates = vec![0; base_degree];

    for (index, &coefficient_index) in indices.iter().enumerate() {
        let mut value = coefficient_index;
        for coordinate in &mut coordinates {
            *coordinate = (value % characteristic) as u64;
            value /= characteristic;
        }
        coefficients.push(base.from_prime_coords(&coordinates).map_err(|error| {
            ModulusSelectionError::CandidateMaterialization {
                base: base_id.clone(),
                degree,
                coefficient: index,
                error,
            }
        })?);
    }
    coefficients.push(base.one_like());
    Ok(FieldPoly::new(coefficients))
}

fn modulus_id<F: FieldIdentity>(
    base: &FieldId,
    polynomial: &FieldPoly<F>,
) -> Result<ModulusId, FieldError> {
    let mut coordinates = Vec::new();
    let mut coefficient_coordinates = Vec::new();
    for coefficient in polynomial.iter() {
        coefficient.write_prime_coords(&mut coefficient_coordinates);
        coordinates.extend_from_slice(&coefficient_coordinates);
    }
    ModulusId::new(base, coordinates)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::field::extension::FieldIdentity;
    use crate::field::irreducibility::{prove_irreducible, prove_irreducible_over_prime};
    use crate::field::{ConstField, FieldPoly, FiniteField};
    use crate::gfp::Fp;
    use crate::gfpn::{ExtConfig, QuadraticExt};

    fn coefficients<F: FieldIdentity>(polynomial: &FieldPoly<F>) -> Vec<Vec<u64>> {
        polynomial
            .iter()
            .map(|coefficient| {
                let mut coordinates = Vec::new();
                coefficient.write_prime_coords(&mut coordinates);
                coordinates
            })
            .collect()
    }

    #[test]
    fn fallback_pins_binary_selection_order() {
        let selected = select_modulus_with_registry(&Fp::<2>::zero(), 4, &EmptyRegistry).unwrap();
        assert_eq!(
            coefficients(&selected),
            vec![vec![1], vec![1], vec![0], vec![0], vec![1]]
        );
    }

    #[test]
    fn fallback_pins_prime_field_selection_order() {
        let selected = select_modulus_with_registry(&Fp::<3>::zero(), 2, &EmptyRegistry).unwrap();
        assert_eq!(coefficients(&selected), vec![vec![1], vec![0], vec![1]]);
    }

    #[test]
    fn prime_selections_keep_their_low_first_moduli() {
        fn selected<const P: u64>(degree: usize) -> Vec<u64> {
            select_modulus(&Fp::<P>::zero(), degree)
                .unwrap()
                .iter()
                .map(|coefficient| coefficient.value())
                .collect()
        }

        assert_eq!(selected::<65521>(2), [17, 0, 1]);
        assert_eq!(selected::<4294967291>(2), [1, 0, 1]);
        assert_eq!(selected::<251>(3), [4, 1, 0, 1]);
        assert_eq!(selected::<7>(8), [3, 1, 0, 0, 0, 0, 0, 0, 1]);
        assert_eq!(selected::<4611686018427387847>(3), [2, 0, 0, 1]);
    }

    #[test]
    fn runtime_prime_selection_and_proof_agree_with_const_prime_fields() {
        fn check<const P: u64>(degree: usize) {
            let base = Fp::<P>::zero();
            let polynomial = select_modulus(&base, degree).unwrap();
            let expected: Vec<_> = polynomial
                .iter()
                .map(|coefficient| coefficient.value())
                .collect();
            let selected = select_modulus_for_prime(P, degree).unwrap();
            assert_eq!(selected, expected);
            assert_eq!(
                prove_irreducible_over_prime(P, &selected).unwrap(),
                prove_irreducible(&polynomial, &base).unwrap()
            );
        }

        check::<7>(3);
        check::<31>(2);
        check::<65521>(2);
        check::<2147483647>(2);
        check::<7>(1);
        for degree in [1, 8, 32, 63, 64, 65] {
            check::<2>(degree);
        }
    }

    #[test]
    fn runtime_prime_selection_rejects_invalid_characteristics_and_degree_zero() {
        for p in [0, 1, (1 << 63) + 1] {
            assert_eq!(
                select_modulus_for_prime(p, 2),
                Err(ModulusSelectionError::InvalidCharacteristic(
                    FieldError::CharacteristicOutOfRange { characteristic: p }
                ))
            );
        }
        for p in [9, 1 << 63] {
            assert_eq!(
                select_modulus_for_prime(p, 2),
                Err(ModulusSelectionError::InvalidBase {
                    base: FieldId::prime(p).unwrap(),
                    reason: BaseValidationError::CompositeCharacteristic,
                })
            );
        }
        assert!(matches!(
            select_modulus_for_prime(2, 0),
            Err(ModulusSelectionError::NoCandidates { degree: 0, .. })
        ));
    }

    struct Gf9Config;

    impl ExtConfig for Gf9Config {
        type BaseField = Fp<3>;
        const NON_RESIDUE: Fp<3> = Fp::<3>::new(2);
    }

    type Gf9 = QuadraticExt<Gf9Config>;

    #[test]
    fn fallback_pins_relative_tower_selection() {
        let base = <Gf9 as ConstField>::zero();
        let selected = select_modulus_with_registry(&base, 2, &EmptyRegistry).unwrap();
        let coordinate_vectors = coefficients(&selected);
        assert_eq!(coordinate_vectors, vec![vec![1, 1], vec![0, 0], vec![1, 0]]);
        assert_eq!(selected.coeff(0).field_id(), base.field_id());
        assert!(prove_irreducible(&selected, &base).is_ok());
    }

    #[test]
    fn built_in_registry_prefers_the_conway_entry() {
        let selected = select_modulus(&Fp::<2>::zero(), 32).unwrap();
        let mut value = 0u64;
        for (index, coefficient) in selected.iter().enumerate() {
            if coefficient.is_one() {
                value |= 1u64 << index;
            }
        }
        assert_eq!(value, 0x1_0000_8299);
    }

    #[test]
    fn fallback_is_stable_and_verified() {
        let base = Fp::<5>::zero();
        let first = select_modulus_with_registry(&base, 3, &EmptyRegistry).unwrap();
        let second = select_modulus_with_registry(&base, 3, &EmptyRegistry).unwrap();
        assert_eq!(coefficients(&first), coefficients(&second));
        assert!(prove_irreducible(&first, &base).is_ok());
    }

    #[test]
    fn binary_adapter_matches_existing_registry() {
        let selected = select_modulus(&Fp::<2>::zero(), 8).unwrap();
        let mut value = 0u64;
        for (index, coefficient) in selected.iter().enumerate() {
            if coefficient.is_one() {
                value |= 1u64 << index;
            }
        }
        assert_eq!(
            Some(value),
            crate::primitive_polys::PrimitivePolynomialDatabase::standard(8)
        );
    }

    #[test]
    fn selected_binary_extension_matches_the_registry_modulus() {
        let degree_four = <BinaryPrimeExt as SelectExtension>::select(Fp::<2>::zero(), 4)
            .expect("the registry supplies the GF(16) modulus");
        assert_eq!(degree_four.field().degree(), 4);
        assert_eq!(degree_four.field().modulus_tail(), 0b0011);
        assert_eq!(degree_four.ext_unit_group_order(), Some(15));

        let degree_eight = <BinaryPrimeExt as SelectExtension>::select(Fp::<2>::zero(), 8)
            .expect("the registry supplies the GF(256) modulus");
        assert_eq!(degree_eight.field().degree(), 8);
        assert_eq!(degree_eight.field().modulus_tail(), 0b0001_1101);
        assert_eq!(degree_eight.ext_unit_group_order(), Some(255));
    }

    #[test]
    fn selected_quotient_extension_is_deterministic_over_prime_and_tower_bases() {
        let prime_first = <QuotientField<Fp<5>> as SelectExtension>::select(Fp::<5>::zero(), 2)
            .expect("a GF(25) presentation");
        let prime_second = <QuotientField<Fp<5>> as SelectExtension>::select(Fp::<5>::zero(), 2)
            .expect("the same GF(25) presentation");
        assert_eq!(prime_first.ext_id(), prime_second.ext_id());

        let gf9_modulus = select_modulus(&Fp::<3>::zero(), 2).expect("a GF(9) modulus");
        let gf9 = QuotientField::new(Fp::<3>::zero(), gf9_modulus).expect("a GF(9) base");
        let tower_first = <QuotientField<_> as SelectExtension>::select(gf9.ext_zero(), 2)
            .expect("a relative GF(81) presentation");
        let tower_second = <QuotientField<_> as SelectExtension>::select(gf9.ext_zero(), 2)
            .expect("the same relative GF(81) presentation");
        assert_eq!(tower_first.base_id(), gf9.ext_id());
        assert_eq!(tower_first.ext_id(), tower_second.ext_id());
    }

    #[test]
    fn selection_reports_typed_errors() {
        assert!(matches!(
            <BinaryPrimeExt as SelectExtension>::select(Fp::<2>::zero(), 0),
            Err(ModulusSelectionError::NoCandidates { degree: 0, .. })
        ));
        assert!(matches!(
            <BinaryPrimeExt as SelectExtension>::select(Fp::<2>::zero(), u64::BITS as usize),
            Err(ModulusSelectionError::UnsupportedSize { .. })
        ));
    }

    #[test]
    fn binary_u128_adapter_matches_existing_registry() {
        let selected = select_modulus(&Fp::<2>::zero(), 64).unwrap();
        let mut value = 0u128;
        for (index, coefficient) in selected.iter().enumerate() {
            if coefficient.is_one() {
                value |= 1u128 << index;
            }
        }
        assert_eq!(
            Some(value),
            crate::primitive_polys::PrimitivePolynomialDatabase::standard_u128(64)
        );
    }

    #[test]
    fn typed_selection_errors_cover_invalid_empty_and_oversized_requests() {
        assert!(matches!(
            select_modulus_with_registry(&Fp::<2>::zero(), 0, &EmptyRegistry),
            Err(ModulusSelectionError::NoCandidates { degree: 0, .. })
        ));
        assert!(matches!(
            select_modulus_with_registry(&Fp::<4>::new(0), 2, &EmptyRegistry),
            Err(ModulusSelectionError::InvalidBase {
                reason: BaseValidationError::CompositeCharacteristic,
                ..
            })
        ));

        assert!(matches!(
            select_modulus_with_registry(&Fp::<2>::zero(), usize::MAX, &EmptyRegistry),
            Err(ModulusSelectionError::UnsupportedSize { .. })
        ));
    }

    #[test]
    fn fallback_selects_over_a_base_with_large_coefficient_indices() {
        let binary = crate::gf2m::Gf2mField_::<u128>::new(127, (1u128 << 127) | 0b11);
        let element = binary.element(0);
        let selected = select_modulus_with_registry(&element, 2, &EmptyRegistry).unwrap();
        assert_eq!(selected, FieldPoly::new(vec![element.one_like(); 3]));
    }

    #[test]
    fn primality_check_handles_large_u63_values() {
        assert!(is_prime_u64(2));
        assert!(is_prime_u64(2_305_843_009_213_693_951));
        assert!(!is_prime_u64(2_305_843_009_213_693_952));
    }

    #[test]
    fn selected_identity_uses_the_actual_base_presentation() {
        let base = <Gf9 as ConstField>::zero();
        let id = select_modulus_id(&base, 2).unwrap();
        assert_eq!(id.coefficients().len(), 6);
        assert_eq!(base.field_id().degree(), 2);
    }
}

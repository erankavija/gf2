//! Polynomial quotient extension fields $E = B\lbrack x\rbrack/(f)$: the
//! runtime descriptor [`QuotientField`] with its [`QuotientElement`]s, and the
//! compile-time carrier [`ConstQuotient`].
//!
//! # Equivalence of the two forms
//!
//! [`QuotientField`] and [`ConstQuotient`] of one base and modulus are the
//! same field under three propositions, which the
//! `const_and_runtime_forms_agree_on_*` tests check over $\mathrm{GF}(2^4)$,
//! $\mathrm{GF}(5^3)$, and $\mathrm{GF}(3^4)$ over $\mathrm{GF}(9)$:
//!
//! 1. **Identity agreement.** `<ConstQuotient<R, C> as FieldIdentity>::field_id_hint()`
//!    is `Some` of the runtime descriptor's [`FieldExtension::ext_id`].
//! 2. **Coordinate agreement.** [`FieldIdentity::write_prime_coords`] produces
//!    equal vectors for corresponding elements.
//! 3. **Observable equivalence.**
//!    [`convert_element`](crate::field::extension::convert_element) commutes
//!    with addition, subtraction, multiplication, inversion, `pow`,
//!    [`FieldExtension::relative_frobenius`],
//!    [`minimal_polynomial`](crate::field::extension::minimal_polynomial), and
//!    [`canonical_generator`](crate::field::extension::canonical_generator).
//!
//! ```
//! use gf2_core::field::extension::{convert_element, FieldExtension, FieldIdentity};
//! use gf2_core::field::{ConstField, FiniteField};
//! use gf2_core::gfp::Fp;
//! use gf2_core::gfpn::{ConstQuotient, ConstQuotientConfig};
//!
//! // GF(5^3) = GF(5)[x] / (x^3 + x + 1); the leading one is implicit.
//! struct Gf125;
//! impl ConstQuotientConfig<3> for Gf125 {
//!     type BaseField = Fp<5>;
//!     const MODULUS: [Fp<5>; 3] = [Fp::new(1), Fp::new(1), Fp::new(0)];
//! }
//! type Field = ConstQuotient<3, Gf125>;
//!
//! // The validating path decides the declaration before handing back a witness.
//! let ext = Field::extension()?;
//! assert_eq!(ext.relative_degree(), 3);
//!
//! let a = Field::new([Fp::new(2), Fp::new(3), Fp::new(0)]);
//! assert!((a * a.inv().unwrap()).is_one());
//! assert_eq!(ext.relative_frobenius(&Field::indeterminate(), 3), Field::indeterminate());
//!
//! // One field, two carriers: equal identity, and coordinate-preserving transport.
//! let runtime = Field::runtime_field()?;
//! assert_eq!(Field::field_id_hint(), Some(runtime.ext_id().clone()));
//! let transported = convert_element(&a, &runtime.ext_zero())?;
//! assert_eq!(convert_element(&transported, &Field::zero())?, a);
//! # Ok::<(), gf2_core::field::FieldError>(())
//! ```

use std::fmt;
use std::hash::{Hash, Hasher};
use std::ops::{Add, AddAssign, Div, Mul, MulAssign, Neg, Sub, SubAssign};
use std::sync::Arc;

use crate::field::extension::{
    modulus_id, Basis, ConstExt, ConstSimpleExtension, ExtensionCertificate, FieldError,
    FieldExtension, FieldId, FieldIdentity, ModulusId,
};
use crate::field::irreducibility::{prove_irreducible, IrreducibilityCertificate};
use crate::field::vec::clone_slice;
#[cfg(not(verify_lean))]
use crate::field::{
    panel_gemm::PanelCarrier, sparse_matrix::csr_matvec_into, FlatPresentation, FlatShape,
};
use crate::field::{ConstField, FieldPoly, FiniteField, FiniteFieldExt};

struct QuotientParams<F: FieldIdentity> {
    base_zero: F,
    modulus: FieldPoly<F>,
    degree: usize,
    absolute_degree: usize,
    field_id: FieldId,
    certificate: ExtensionCertificate,
    #[cfg(not(verify_lean))]
    powers: crate::field::resources::PackedPowersSlot,
}

/// The identity and the packed-power slot that a runtime handle carries.
#[cfg(not(verify_lean))]
struct HandlePresentation;

#[cfg(not(verify_lean))]
impl<F: FieldIdentity> crate::field::coordinates::ExtensionIdentity<QuotientElement<F>>
    for HandlePresentation
{
    fn field_id(
        &self,
        witness: &QuotientElement<F>,
        _: &impl crate::field::PresentationCoordinates<F>,
    ) -> FieldId {
        witness.params.field_id.clone()
    }

    fn packed_powers_slot<'a>(
        &self,
        witness: &'a QuotientElement<F>,
    ) -> Option<&'a crate::field::resources::PackedPowersSlot> {
        Some(&witness.params.powers)
    }
}

impl<F: FieldIdentity> QuotientParams<F> {
    fn product_len(&self) -> usize {
        2 * self.degree - 1
    }

    fn element(self: &Arc<Self>, coefficients: impl IntoIterator<Item = F>) -> QuotientElement<F> {
        let mut buffer = Vec::with_capacity(self.product_len());
        buffer.extend(coefficients);
        buffer.resize_with(self.degree, || self.base_zero.clone());
        QuotientElement {
            coefficients: buffer,
            params: Arc::clone(self),
        }
    }
}

/// A runtime descriptor and extension witness for $B\lbrack x\rbrack/(f)$.
///
/// The descriptor owns the canonicalized base witness, the monic modulus, and
/// the validation certificate. Clones share those parameters through an
/// `Arc`; independently constructed descriptors compare equal when both the
/// presentation and certificate agree.
pub struct QuotientField<F: FieldIdentity> {
    params: Arc<QuotientParams<F>>,
}

impl<F: FieldIdentity> Clone for QuotientField<F> {
    fn clone(&self) -> Self {
        Self {
            params: Arc::clone(&self.params),
        }
    }
}

impl<F: FieldIdentity> fmt::Debug for QuotientField<F> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("QuotientField")
            .field("base", self.params.certificate.base_id())
            .field("extension", &self.params.field_id)
            .field("modulus", &self.params.modulus)
            .field("certificate_basis", &self.params.certificate.basis())
            .finish()
    }
}

impl<F: FieldIdentity> PartialEq for QuotientField<F> {
    fn eq(&self, other: &Self) -> bool {
        self.params.field_id == other.params.field_id
            && self.params.certificate == other.params.certificate
    }
}

impl<F: FieldIdentity> Eq for QuotientField<F> {}

impl<F: FieldIdentity> QuotientField<F> {
    /// Validates `modulus` completely and constructs $B\lbrack x\rbrack/(f)$.
    ///
    /// `base` is an element witness for $B$; its value is ignored. The
    /// modulus coefficients are canonicalized into that witness's runtime
    /// context before [`prove_irreducible`] runs. This is the deciding path;
    /// use [`from_certificate`](Self::from_certificate) to consume an
    /// existing irreducibility result.
    ///
    /// # Errors
    ///
    /// - [`FieldError::ModulusDegreeTooSmall`] for a constant or zero modulus.
    /// - [`FieldError::NonMonicModulus`] for a leading coefficient other than one.
    /// - [`FieldError::IdentityMismatch`] when a coefficient is not in `base`.
    /// - [`FieldError::ReducibleModulus`] when the complete decision finds a factor.
    /// - [`FieldError::UnsupportedSize`] when coefficient or absolute-degree
    ///   materialization would overflow `usize`.
    /// - Coordinate errors reported by [`FieldIdentity::from_prime_coords`]
    ///   if a base carrier rejects its own canonical coordinates.
    ///
    /// # Complexity
    ///
    /// The validation has the `O(d log(p) r^3)` conservative bound of
    /// [`prove_irreducible`], for base degree `d`, characteristic `p`, and
    /// modulus degree `r`.
    ///
    /// # Examples
    ///
    /// ```
    /// use gf2_core::field::{ConstField, FieldError, FieldPoly};
    /// use gf2_core::gfp::Fp;
    /// use gf2_core::gfpn::QuotientField;
    ///
    /// let valid = QuotientField::new(
    ///     Fp::<5>::zero(),
    ///     FieldPoly::new(vec![Fp::new(1), Fp::new(1), Fp::new(0), Fp::new(1)]),
    /// )?;
    /// assert_eq!(valid.extension_degree(), 3);
    /// assert_eq!(valid.order()?, 125);
    ///
    /// let reducible = FieldPoly::new(vec![Fp::<5>::new(4), Fp::new(0), Fp::new(1)]);
    /// assert!(matches!(
    ///     QuotientField::new(Fp::<5>::zero(), reducible),
    ///     Err(FieldError::ReducibleModulus { .. })
    /// ));
    /// # Ok::<(), gf2_core::field::FieldError>(())
    /// ```
    pub fn new(base: F, modulus: FieldPoly<F>) -> Result<Self, FieldError> {
        let base_zero = base.zero_like();
        let modulus = canonicalize_modulus(&base_zero, modulus)?;
        let certificate = prove_irreducible(&modulus, &base_zero)?;
        Self::from_certificate(base_zero, certificate)
    }

    /// Consumes complete irreducibility evidence and constructs its quotient.
    ///
    /// The modulus is rebuilt from the certificate's canonical coordinates in
    /// the runtime context supplied by `base`. No irreducibility decision is
    /// repeated.
    ///
    /// # Errors
    ///
    /// - [`FieldError::IdentityMismatch`] when `base` is not the certified base.
    /// - [`FieldError::UnsupportedSize`] when the absolute extension degree
    ///   or an arithmetic work-buffer length would overflow `usize`.
    /// - Coordinate errors from [`FieldIdentity::from_prime_coords`] if the
    ///   base carrier rejects a certified coefficient coordinate vector.
    ///
    /// # Complexity
    ///
    /// Linear in the number of canonical modulus coordinates; no polynomial
    /// decision procedure runs.
    ///
    /// # Examples
    ///
    /// ```
    /// use gf2_core::field::{prove_irreducible, ConstField, FieldPoly};
    /// use gf2_core::gfp::Fp;
    /// use gf2_core::gfpn::QuotientField;
    ///
    /// let base = Fp::<2>::zero();
    /// let modulus = FieldPoly::new(vec![Fp::new(1), Fp::new(1), Fp::new(0), Fp::new(1)]);
    /// let certificate = prove_irreducible(&modulus, &base)?;
    /// let field = QuotientField::from_certificate(base, certificate)?;
    /// assert_eq!(field.modulus(), &modulus);
    /// # Ok::<(), gf2_core::field::FieldError>(())
    /// ```
    pub fn from_certificate(
        base: F,
        certificate: IrreducibilityCertificate,
    ) -> Result<Self, FieldError> {
        let base_zero = base.zero_like();
        let expected = base_zero.field_id();
        if certificate.base_id() != &expected {
            return Err(FieldError::IdentityMismatch {
                expected,
                found: certificate.base_id().clone(),
            });
        }
        checked_degrees(&expected, certificate.modulus().degree())?;
        let modulus = polynomial_from_modulus(&base_zero, certificate.modulus())?;
        let extension_certificate = certificate.extension_certificate();
        build_field(base_zero, modulus, extension_certificate)
    }

    /// Constructs a quotient from a caller-supplied validation memo.
    ///
    /// This method validates the base, modulus shape, monicity, materialized
    /// sizes, and the certificate's two identities. It deliberately does not
    /// decide irreducibility or verify what the certificate's provenance
    /// variant claims. The identity comparisons are structural and linear in
    /// the modulus coordinates; they are not a decision procedure.
    ///
    /// # Contract
    ///
    /// The caller promises that `certificate` memoizes a valid irreducibility
    /// decision for exactly `base` and `modulus`. Violating that precondition
    /// gives unspecified mathematical results (GIGO), never memory unsafety.
    /// This is the caller-trusted validation-cost fast path fixed by
    /// `@/inv/caller-trusted-fast-paths`.
    ///
    /// # Errors
    ///
    /// - [`FieldError::ModulusDegreeTooSmall`],
    ///   [`FieldError::NonMonicModulus`], or
    ///   [`FieldError::IdentityMismatch`] for structurally invalid inputs.
    /// - [`FieldError::UnsupportedSize`] when materialized degree arithmetic
    ///   would overflow `usize`.
    /// - Coordinate errors from canonicalizing base-field coefficients.
    ///
    /// # Complexity
    ///
    /// Linear in the modulus coordinate count; irreducibility is not tested.
    ///
    /// # Examples
    ///
    /// ```
    /// use gf2_core::field::extension::FieldExtension;
    /// use gf2_core::field::{ConstField, FieldPoly};
    /// use gf2_core::gfp::Fp;
    /// use gf2_core::gfpn::QuotientField;
    ///
    /// let base = Fp::<2>::zero();
    /// let modulus = FieldPoly::new(vec![Fp::new(1), Fp::new(1), Fp::new(0), Fp::new(1)]);
    /// let decided = QuotientField::new(base, modulus.clone())?;
    /// let reused = QuotientField::from_certificate_unchecked(
    ///     base,
    ///     modulus,
    ///     decided.certificate().clone(),
    /// )?;
    /// assert_eq!(reused, decided);
    /// # Ok::<(), gf2_core::field::FieldError>(())
    /// ```
    pub fn from_certificate_unchecked(
        base: F,
        modulus: FieldPoly<F>,
        certificate: ExtensionCertificate,
    ) -> Result<Self, FieldError> {
        let base_zero = base.zero_like();
        let modulus = canonicalize_modulus(&base_zero, modulus)?;
        build_field(base_zero, modulus, certificate)
    }

    /// Returns the canonical monic modulus, with its constant coefficient first.
    pub fn modulus(&self) -> &FieldPoly<F> {
        &self.params.modulus
    }

    /// Reduces a base-coefficient polynomial to its canonical quotient element.
    ///
    /// `coefficients[i]` is the coefficient of $x^i$. Any length is accepted;
    /// values of degree at least the modulus degree are reduced. Stored output
    /// always has exactly `relative_degree()` coefficients, including zero
    /// padding.
    ///
    /// # Errors
    ///
    /// - [`FieldError::IdentityMismatch`] when any coefficient is not in the
    ///   descriptor's base field.
    /// - Coordinate errors if the base carrier cannot rebuild one of its own
    ///   canonical values.
    ///
    /// # Complexity
    ///
    /// For `n` input coefficients and modulus degree `r`, polynomial long
    /// division costs `O(n r)` base-field operations.
    ///
    /// # Examples
    ///
    /// ```
    /// use gf2_core::field::{ConstField, FieldPoly, FiniteField};
    /// use gf2_core::gfp::Fp;
    /// use gf2_core::gfpn::QuotientField;
    ///
    /// let field = QuotientField::new(
    ///     Fp::<3>::zero(),
    ///     FieldPoly::new(vec![Fp::new(1), Fp::new(0), Fp::new(1)]),
    /// )?;
    /// // x^2 = -1 = 2 in this quotient.
    /// let reduced = field.element(vec![Fp::new(0), Fp::new(0), Fp::new(1)])?;
    /// assert_eq!(reduced.coefficients(), &[Fp::new(2), Fp::new(0)]);
    /// # Ok::<(), gf2_core::field::FieldError>(())
    /// ```
    pub fn element(&self, coefficients: Vec<F>) -> Result<QuotientElement<F>, FieldError> {
        let coefficients = coefficients
            .into_iter()
            .map(|coefficient| canonicalize_coefficient(&self.params.base_zero, &coefficient))
            .collect::<Result<Vec<_>, _>>()?;
        let polynomial = FieldPoly::new(coefficients);
        let (_, remainder) = polynomial.div_rem(&self.params.modulus);
        Ok(self.element_from_remainder(&remainder))
    }

    /// Returns the class of the polynomial indeterminate $x$.
    ///
    /// For a degree-one modulus this is its reduced constant representative;
    /// for every higher degree its coefficient vector is `[0, 1, 0, ...]`.
    ///
    /// # Complexity
    ///
    /// `O(r)` base-field operations for modulus degree `r`.
    pub fn indeterminate(&self) -> QuotientElement<F> {
        self.element(vec![
            self.params.base_zero.clone(),
            self.params.base_zero.one_like(),
        ])
        .expect("the quotient indeterminate uses canonical base coefficients")
    }

    /// Returns the absolute degree over the prime field, the base degree
    /// times $r$.
    pub fn extension_degree(&self) -> usize {
        self.params.absolute_degree
    }

    /// Returns the field order $|B|^r$.
    ///
    /// # Errors
    ///
    /// [`FieldError::UnsupportedSize`] when the order exceeds `u128::MAX`.
    pub fn order(&self) -> Result<u128, FieldError> {
        self.params
            .field_id
            .order()
            .ok_or_else(|| self.unsupported())
    }

    /// Materializes every element in ascending canonical-index order.
    ///
    /// This convenience is intentionally explicit and uncached. Index `i` is
    /// decoded in base `p` into canonical prime coordinates before rebuilding
    /// the corresponding quotient element.
    ///
    /// # Errors
    ///
    /// - [`FieldError::UnsupportedSize`] when the field order exceeds either
    ///   `u128::MAX` or `usize::MAX`, or when allocation cannot be reserved.
    /// - Coordinate reconstruction errors from the base carrier.
    ///
    /// # Complexity
    ///
    /// `O(|E| [E:GF(p)])` time and `O(|E| r)` stored base coefficients.
    pub fn elements(&self) -> Result<Vec<QuotientElement<F>>, FieldError> {
        let order = self.order()?;
        let count = usize::try_from(order).map_err(|_| self.unsupported())?;
        let mut elements = Vec::new();
        elements
            .try_reserve_exact(count)
            .map_err(|_| self.unsupported())?;
        for index in 0..order {
            elements.push(self.element_at_canonical_index(index)?);
        }
        Ok(elements)
    }

    fn element_from_remainder(&self, remainder: &FieldPoly<F>) -> QuotientElement<F> {
        self.params.element(remainder.iter().cloned())
    }

    fn element_at_canonical_index(
        &self,
        mut index: u128,
    ) -> Result<QuotientElement<F>, FieldError> {
        let characteristic = u128::from(self.params.field_id.characteristic());
        let mut coordinates = Vec::with_capacity(self.params.absolute_degree);
        for _ in 0..self.params.absolute_degree {
            coordinates.push((index % characteristic) as u64);
            index /= characteristic;
        }
        debug_assert_eq!(index, 0);
        self.element_from_prime_coords(&coordinates)
    }

    fn element_from_prime_coords(
        &self,
        coordinates: &[u64],
    ) -> Result<QuotientElement<F>, FieldError> {
        let base_degree = self.params.certificate.base_id().degree();
        let mut coefficients = Vec::with_capacity(self.params.product_len());
        for (index, chunk) in coordinates.chunks_exact(base_degree).enumerate() {
            coefficients.push(
                self.params
                    .base_zero
                    .from_prime_coords(chunk)
                    .map_err(|error| shift_coordinate_index(error, index * base_degree))?,
            );
        }
        Ok(QuotientElement {
            coefficients,
            params: Arc::clone(&self.params),
        })
    }

    fn unsupported(&self) -> FieldError {
        FieldError::UnsupportedSize {
            degree: self.params.absolute_degree,
            characteristic: self.params.field_id.characteristic(),
        }
    }
}

fn canonicalize_modulus<F: FieldIdentity>(
    base_zero: &F,
    modulus: FieldPoly<F>,
) -> Result<FieldPoly<F>, FieldError> {
    let degree = modulus
        .degree()
        .ok_or(FieldError::ModulusDegreeTooSmall { degree: 0 })?;
    if degree == 0 {
        return Err(FieldError::ModulusDegreeTooSmall { degree: 0 });
    }
    checked_degrees(&base_zero.field_id(), degree)?;
    let coefficients = modulus
        .iter()
        .map(|coefficient| canonicalize_coefficient(base_zero, coefficient))
        .collect::<Result<Vec<_>, _>>()?;
    let canonical = FieldPoly::new(coefficients);
    if !canonical.leading_coeff().is_some_and(FiniteField::is_one) {
        return Err(FieldError::NonMonicModulus);
    }
    Ok(canonical)
}

fn canonicalize_coefficient<F: FieldIdentity>(
    base_zero: &F,
    coefficient: &F,
) -> Result<F, FieldError> {
    let expected = base_zero.field_id();
    let found = coefficient.field_id();
    if expected != found {
        return Err(FieldError::IdentityMismatch { expected, found });
    }
    let mut coordinates = Vec::new();
    coefficient.write_prime_coords(&mut coordinates);
    base_zero.from_prime_coords(&coordinates)
}

fn checked_degrees(base: &FieldId, degree: usize) -> Result<usize, FieldError> {
    let unsupported = || FieldError::UnsupportedSize {
        degree,
        characteristic: base.characteristic(),
    };
    degree
        .checked_mul(2)
        .and_then(|value| value.checked_sub(1))
        .ok_or_else(unsupported)?;
    base.degree().checked_mul(degree).ok_or_else(unsupported)
}

fn polynomial_from_modulus<F: FieldIdentity>(
    base_zero: &F,
    modulus: &ModulusId,
) -> Result<FieldPoly<F>, FieldError> {
    let base_degree = base_zero.field_id().degree();
    let coefficients = (0..=modulus.degree())
        .map(|index| {
            base_zero
                .from_prime_coords(modulus.coefficient(index))
                .map_err(|error| shift_coordinate_index(error, index * base_degree))
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(FieldPoly::new(coefficients))
}

fn build_field<F: FieldIdentity>(
    base_zero: F,
    modulus: FieldPoly<F>,
    certificate: ExtensionCertificate,
) -> Result<QuotientField<F>, FieldError> {
    let base_id = base_zero.field_id();
    let degree = modulus
        .degree()
        .ok_or(FieldError::ModulusDegreeTooSmall { degree: 0 })?;
    let absolute_degree = checked_degrees(&base_id, degree)?;
    let identity = FieldId::quotient(
        base_id.clone(),
        modulus_id(&base_id, &modulus)?,
        Basis::Polynomial,
    )?;
    if certificate.base_id() != &base_id {
        return Err(FieldError::IdentityMismatch {
            expected: base_id,
            found: certificate.base_id().clone(),
        });
    }
    if certificate.ext_id() != &identity {
        return Err(FieldError::IdentityMismatch {
            expected: identity,
            found: certificate.ext_id().clone(),
        });
    }
    Ok(QuotientField {
        params: Arc::new(QuotientParams {
            base_zero,
            modulus,
            degree,
            absolute_degree,
            field_id: certificate.ext_id().clone(),
            certificate,
            #[cfg(not(verify_lean))]
            powers: Default::default(),
        }),
    })
}

fn shift_coordinate_index(error: FieldError, offset: usize) -> FieldError {
    match error {
        FieldError::CoordinateOutOfRange {
            index,
            value,
            characteristic,
        } => FieldError::CoordinateOutOfRange {
            index: index + offset,
            value,
            characteristic,
        },
        other => other,
    }
}

#[cfg(test)]
thread_local! {
    // Restored by field::matrix::observation_cells.
    pub(crate) static POLICY_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static HANDLE_COMPARISONS: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
}

/// An element of a runtime polynomial quotient field.
///
/// Coefficients are always reduced to degree below the modulus and padded to
/// exactly the relative degree. The coefficient buffer has capacity for at least
/// $2r - 1$ entries for in-place multiplication at relative degree $r$.
/// Equality and hashing include the algebraic
/// [`FieldId`], so equal coordinate vectors in distinct presentations remain
/// distinct values.
///
/// [`gemm`](crate::field::matrix::gemm) over this carrier runs as
/// base-field `gemm` calls on coefficient panels, $K(r)$ under Karatsuba and
/// $2r - 1$ under evaluation and interpolation ([`crate::field::panel_gemm`]
/// selects the algorithm), once `m · k · n` reaches
/// [`structural_min_volume`](crate::field::panel_gemm::structural_min_volume);
/// [`gemm_with_panel_threshold`](crate::field::matrix::gemm_with_panel_threshold)
/// overrides that threshold or forces the per-cell route.
///
/// [`resource_policy`](FiniteField::resource_policy) reports the policy of the
/// base witness that the field was constructed with. Arithmetic over two
/// descriptors of one field resolves the policies before its first
/// coefficient operation and returns the more restrictive descriptor, the
/// left one on a tie. The packed-power table of the field belongs to its
/// descriptor. A matrix operation resolves the entries that take part before
/// it reads a table.
pub struct QuotientElement<F: FieldIdentity> {
    coefficients: Vec<F>,
    params: Arc<QuotientParams<F>>,
}

impl<F: FieldIdentity> Clone for QuotientElement<F> {
    fn clone(&self) -> Self {
        Self {
            coefficients: clone_slice(&self.coefficients, self.params.product_len()),
            params: Arc::clone(&self.params),
        }
    }

    fn clone_from(&mut self, source: &Self) {
        let additional = source
            .params
            .product_len()
            .saturating_sub(self.coefficients.len());
        self.coefficients.reserve_exact(additional);
        self.coefficients.clone_from(&source.coefficients);
        if !Arc::ptr_eq(&self.params, &source.params) {
            self.params = Arc::clone(&source.params);
        }
    }
}

impl<F: FieldIdentity> fmt::Debug for QuotientElement<F> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("QuotientElement")
            .field("coefficients", &self.coefficients)
            .field("field", &self.params.field_id)
            .finish()
    }
}

impl<F: FieldIdentity> PartialEq for QuotientElement<F> {
    fn eq(&self, other: &Self) -> bool {
        self.params.field_id == other.params.field_id && self.coefficients == other.coefficients
    }
}

impl<F: FieldIdentity> Eq for QuotientElement<F> {}

impl<F: FieldIdentity> Hash for QuotientElement<F> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.params.field_id.hash(state);
        self.coefficients.hash(state);
    }
}

impl<F: FieldIdentity> QuotientElement<F> {
    /// Returns the fixed-length base-coefficient vector, constant first.
    pub fn coefficients(&self) -> &[F] {
        &self.coefficients
    }

    /// Returns a descriptor for this element's field.
    pub fn field(&self) -> QuotientField<F> {
        QuotientField {
            params: Arc::clone(&self.params),
        }
    }

    /// Applies the `k`-fold absolute Frobenius $a \mapsto a^{p^k}$.
    ///
    /// `k` is reduced modulo the absolute degree before exponentiation, so
    /// the exponent itself never overflows `u64`.
    ///
    /// # Complexity
    ///
    /// `O((k mod d) log(p) r^2)` base-field operations for absolute degree
    /// `d` and relative degree `r`.
    pub fn frobenius(&self, k: usize) -> Self {
        let mut result = self.clone();
        let steps = k % self.params.absolute_degree;
        let characteristic = self.params.field_id.characteristic();
        for _ in 0..steps {
            result = result.pow(characteristic);
        }
        result
    }

    /// Equal identities fix the base field, the modulus in canonical
    /// coordinates and the polynomial basis, so compatible operands store
    /// interchangeable coefficients, which differ at most in their policy.
    fn assert_compatible(&self, other: &Self) {
        assert!(
            Arc::ptr_eq(&self.params, &other.params)
                || self.params.field_id == other.params.field_id,
            "quotient arithmetic requires elements of one algebraic field"
        );
    }

    /// Takes the descriptor of `rhs` when its policy is more restrictive, so
    /// the operation that follows runs under the more restrictive of the two.
    /// Operands that share a descriptor need only the pointer comparison.
    #[inline]
    fn resolve(&mut self, rhs: &Self) {
        #[cold]
        #[inline(never)]
        fn resolve_distinct<F: FieldIdentity>(
            element: &mut QuotientElement<F>,
            rhs: &QuotientElement<F>,
        ) {
            element.assert_compatible(rhs);
            let policy = element.resource_policy();
            if policy.meet(rhs.resource_policy()) != policy {
                for coefficient in &mut element.coefficients {
                    *coefficient = coefficient.rebind_like(&rhs.params.base_zero);
                }
                element.params = Arc::clone(&rhs.params);
            }
        }

        if !Arc::ptr_eq(&self.params, &rhs.params) {
            resolve_distinct(self, rhs);
        }
    }

    fn multiply_assign(&mut self, rhs: &Self) {
        self.resolve(rhs);
        let degree = self.params.degree;
        let product = &mut self.coefficients;
        product.resize_with(self.params.product_len(), || self.params.base_zero.clone());

        // Descending diagonals read only left coefficients at or below k.
        for k in (0..product.len()).rev() {
            let start = k.saturating_sub(degree - 1);
            let end = k.min(degree - 1) + 1;
            let left = &product[start..end];
            let right = &rhs.coefficients[start..end];
            let mut sum = left[0].clone() * &right[right.len() - 1];
            for (a, b) in left[1..].iter().zip(right.iter().rev().skip(1)) {
                sum += a.clone() * b;
            }
            product[k] = sum;
        }
        for high in (degree..product.len()).rev() {
            let (low, tail) = product.split_at_mut(high);
            let leading = &tail[0];
            if !leading.is_zero() {
                for (slot, coefficient) in low[high - degree..]
                    .iter_mut()
                    .zip(self.params.modulus.iter())
                {
                    *slot -= &(leading.clone() * coefficient);
                }
            }
        }
        product.truncate(degree);
    }

    fn inverse_euclid(&self) -> Option<Self> {
        let reduced = euclid_inverse(
            &self.params.modulus,
            &FieldPoly::new(clone_slice(&self.coefficients, 0)),
        )?;
        Some(self.field().element_from_remainder(&reduced))
    }
}

/// Returns the residue $u$ with $u \cdot v \equiv 1 \pmod{f}$ for a monic `modulus`
/// $f$ and a representative `value` $v$, or `None` when $v$ is zero.
///
/// This is the single extended-Euclid implementation both quotient carriers
/// use, so the runtime and compile-time forms invert by the same procedure
/// rather than by two parallel ones. It returns the Bezout coefficient reduced
/// modulo `f`; each carrier stores it in its own coefficient layout.
///
/// When `f` is reducible the Bezout run still terminates, and a `value` sharing
/// a factor with `f` yields a residue that is not an inverse. That is the
/// declared-modulus caller contract, not a condition this function decides.
///
/// # Complexity
///
/// `O(r^2)` base-field operations for modulus degree `r`, using the schoolbook
/// polynomial substrate.
fn euclid_inverse<F: FieldIdentity>(
    modulus: &FieldPoly<F>,
    value: &FieldPoly<F>,
) -> Option<FieldPoly<F>> {
    if value.is_zero() {
        return None;
    }
    let sample = modulus.leading_coeff()?;
    let mut old_remainder = modulus.clone();
    let mut remainder = value.clone();
    let mut old_coefficient = FieldPoly::zero_like(sample);
    let mut coefficient = FieldPoly::one_like(sample);

    // A nonzero constant is already a gcd. With a reducible modulus,
    // exact division can instead leave a nonconstant gcd.
    while remainder.len() > 1 {
        let (quotient, next_remainder) = old_remainder.div_rem(&remainder);
        if next_remainder.is_zero() {
            break;
        }
        let next_coefficient = &old_coefficient - &(&quotient * &coefficient);
        old_remainder = remainder;
        remainder = next_remainder;
        old_coefficient = coefficient;
        coefficient = next_coefficient;
    }

    let inverse_leading = remainder.leading_coeff()?.inv()?;
    coefficient.scale(&inverse_leading);
    let (_, reduced) = coefficient.div_rem(modulus);
    Some(reduced)
}

impl<F: FieldIdentity> Add for &QuotientElement<F> {
    type Output = QuotientElement<F>;

    /// Adds coefficient-wise in `O(r)` base-field additions.
    fn add(self, rhs: Self) -> Self::Output {
        self.clone() + rhs
    }
}

impl<F: FieldIdentity> Add for QuotientElement<F> {
    type Output = Self;

    fn add(self, rhs: Self) -> Self::Output {
        self + &rhs
    }
}

impl<F: FieldIdentity> Add<&Self> for QuotientElement<F> {
    type Output = Self;

    fn add(mut self, rhs: &Self) -> Self::Output {
        self += rhs;
        self
    }
}

impl<F: FieldIdentity> AddAssign for QuotientElement<F> {
    fn add_assign(&mut self, rhs: Self) {
        *self += &rhs;
    }
}

impl<F: FieldIdentity> AddAssign<&Self> for QuotientElement<F> {
    /// Adds coefficient-wise in place, in `O(r)` base-field additions.
    ///
    /// # Panics
    /// Panics when the operands belong to different algebraic fields.
    fn add_assign(&mut self, rhs: &Self) {
        self.resolve(rhs);
        for (left, right) in self.coefficients.iter_mut().zip(&rhs.coefficients) {
            *left += right;
        }
    }
}

impl<F: FieldIdentity> Sub for &QuotientElement<F> {
    type Output = QuotientElement<F>;

    /// Subtracts coefficient-wise in `O(r)` base-field subtractions.
    fn sub(self, rhs: Self) -> Self::Output {
        self.clone() - rhs
    }
}

impl<F: FieldIdentity> Sub for QuotientElement<F> {
    type Output = Self;

    fn sub(self, rhs: Self) -> Self::Output {
        self - &rhs
    }
}

impl<F: FieldIdentity> Sub<&Self> for QuotientElement<F> {
    type Output = Self;

    fn sub(mut self, rhs: &Self) -> Self::Output {
        self -= rhs;
        self
    }
}

impl<F: FieldIdentity> SubAssign<&Self> for QuotientElement<F> {
    /// Subtracts in place in `O(r)` base-field operations.
    ///
    /// # Panics
    /// Panics when the operands belong to different algebraic fields.
    fn sub_assign(&mut self, rhs: &Self) {
        self.resolve(rhs);
        for (left, right) in self.coefficients.iter_mut().zip(&rhs.coefficients) {
            *left -= right;
        }
    }
}

impl<F: FieldIdentity> Neg for &QuotientElement<F> {
    type Output = QuotientElement<F>;

    /// Negates every coefficient in `O(r)` base-field negations.
    fn neg(self) -> Self::Output {
        self.params
            .element(self.coefficients.iter().map(|c| -c.clone()))
    }
}

impl<F: FieldIdentity> Neg for QuotientElement<F> {
    type Output = Self;

    fn neg(self) -> Self::Output {
        -&self
    }
}

impl<F: FieldIdentity> Mul for &QuotientElement<F> {
    type Output = QuotientElement<F>;

    /// Multiplies and reduces in `O(r^2)` base-field operations.
    fn mul(self, rhs: Self) -> Self::Output {
        self.clone() * rhs
    }
}

impl<F: FieldIdentity> Mul for QuotientElement<F> {
    type Output = Self;

    fn mul(self, rhs: Self) -> Self::Output {
        self * &rhs
    }
}

impl<F: FieldIdentity> Mul<&Self> for QuotientElement<F> {
    type Output = Self;

    fn mul(mut self, rhs: &Self) -> Self::Output {
        self *= rhs;
        self
    }
}

impl<F: FieldIdentity> MulAssign<&Self> for QuotientElement<F> {
    /// Multiplies and reduces in place in `O(r^2)` base-field operations.
    ///
    /// # Panics
    /// Panics when the operands belong to different algebraic fields.
    fn mul_assign(&mut self, rhs: &Self) {
        self.multiply_assign(rhs);
    }
}

impl<F: FieldIdentity> Div for &QuotientElement<F> {
    type Output = QuotientElement<F>;

    /// Divides through extended-Euclid inversion.
    ///
    /// # Panics
    ///
    /// Panics when `rhs` is zero, matching the crate's other field carriers.
    #[allow(clippy::suspicious_arithmetic_impl)]
    fn div(self, rhs: Self) -> Self::Output {
        let mut quotient = self.clone();
        quotient.resolve(rhs);
        // The inversion already follows the policy of the quotient.
        let inverse = if quotient.resource_policy() == rhs.resource_policy() {
            rhs.inv()
        } else {
            rhs.rebind_like(&quotient).inv()
        };
        quotient *= &inverse.expect("division by zero in a polynomial quotient field");
        quotient
    }
}

impl<F: FieldIdentity> Div for QuotientElement<F> {
    type Output = Self;

    fn div(self, rhs: Self) -> Self::Output {
        &self / &rhs
    }
}

impl<F: FieldIdentity> Div<&Self> for QuotientElement<F> {
    type Output = Self;

    fn div(self, rhs: &Self) -> Self::Output {
        &self / rhs
    }
}

impl<F: FieldIdentity> FiniteField for QuotientElement<F> {
    type Cells = crate::field::FieldVec<Self>;
    type Characteristic = u64;
    type Wide = Self;

    #[inline]
    fn resource_policy(&self) -> crate::field::resources::ResourcePolicy {
        #[cfg(test)]
        POLICY_READS.set(POLICY_READS.get() + 1);
        self.params.base_zero.resource_policy()
    }

    #[inline]
    fn shares_handle(&self, other: &Self) -> bool {
        #[cfg(test)]
        HANDLE_COMPARISONS.set(HANDLE_COMPARISONS.get() + 1);
        Arc::ptr_eq(&self.params, &other.params)
    }

    #[cfg(not(verify_lean))]
    fn prepare_resources(&self) {
        crate::field::packed_powers::prepare(self);
        self.params.base_zero.prepare_resources();
    }

    fn rebind_like(&self, witness: &Self) -> Self {
        let (params, target) = (&self.params, &witness.params);
        if Arc::ptr_eq(params, target) || params.field_id != target.field_id {
            return self.clone();
        }
        target.element(
            self.coefficients
                .iter()
                .map(|c| c.rebind_like(&target.base_zero)),
        )
    }

    #[cfg(not(verify_lean))]
    fn product_units<const PREFLIGHT: bool>(
        &self,
        _tower: crate::reference::TowerPresentation,
    ) -> usize {
        let base = self.coefficients.first().map_or(1, |c| {
            c.product_units::<PREFLIGHT>(crate::reference::TowerPresentation::Native)
        });
        self.coefficients
            .len()
            .saturating_pow(2)
            .saturating_mul(base)
    }

    #[cfg(not(verify_lean))]
    fn presentation_coordinates(
        &self,
    ) -> Option<impl crate::field::PresentationCoordinates<Self> + '_> {
        let base = crate::field::coordinates::quotient_base(self.coefficients.first()?);
        Some(crate::field::coordinates::extension(
            self,
            base,
            HandlePresentation,
            |v, i| &mut v.coefficients[i],
            |a, b| Arc::ptr_eq(&a.params, &b.params) || a.params.field_id == b.params.field_id,
            crate::field::CoordinateLayout::Extension,
        ))
    }

    fn characteristic(&self) -> Self::Characteristic {
        self.params.field_id.characteristic()
    }

    fn extension_degree(&self) -> usize {
        self.params.absolute_degree
    }

    fn is_zero(&self) -> bool {
        self.coefficients.iter().all(FiniteField::is_zero)
    }

    fn is_one(&self) -> bool {
        self.coefficients[0].is_one() && self.coefficients[1..].iter().all(FiniteField::is_zero)
    }

    /// Inverts with polynomial extended Euclid in `O(r^2)` base-field
    /// operations using schoolbook polynomial arithmetic.
    fn inv(&self) -> Option<Self> {
        self.inverse_euclid()
    }

    crate::field::panel_gemm::panel_gemm_hook!();

    fn zero_like(&self) -> Self {
        self.params.element([])
    }

    fn one_like(&self) -> Self {
        self.params.element([self.params.base_zero.one_like()])
    }

    fn to_wide(&self) -> Self::Wide {
        self.clone()
    }

    fn mul_to_wide(&self, rhs: &Self) -> Self::Wide {
        self * rhs
    }

    fn reduce_wide(wide: &Self::Wide) -> Self {
        wide.clone()
    }

    fn max_unreduced_additions() -> usize {
        usize::MAX
    }

    /// Forms `a * b` by Horner's rule over `a` with the reduction
    /// interleaved, in `r` accumulator coefficients of `scratch` followed by
    /// two base-field slots of its own. `scratch` keeps all `r + 2`
    /// coefficients on return, so a nested base reuses its storage too; it
    /// is working storage until it is next assigned. Every base-field step is
    /// the base field's own `mul_add_assign`, so the call reaches no
    /// allocator when the base field's in-place arithmetic does not and
    /// `scratch` has served a call of this degree.
    ///
    /// # Panics
    ///
    /// Panics when the operands belong to different algebraic fields, as `*`
    /// and `+` do.
    fn mul_add_assign(&mut self, a: &Self, b: &Self, scratch: &mut Self) {
        self.resolve(a);
        self.resolve(b);
        let params = &self.params;
        let (degree, zero) = (params.degree, &params.base_zero);
        let buffer = &mut scratch.coefficients;
        buffer.reserve_exact(params.product_len().saturating_sub(buffer.len()));
        buffer.truncate(degree + 2);
        buffer.resize_with(degree + 2, || zero.clone());
        let (accumulator, rest) = buffer.split_at_mut(degree);
        let [top, product] = rest else {
            unreachable!("the buffer holds two slots past the degree")
        };
        for slot in accumulator.iter_mut() {
            slot.clone_from(zero);
        }
        for left in a.coefficients.iter().rev() {
            // accumulator <- x * accumulator mod f, using x^r = -(f_0 + ... + f_{r-1} x^{r-1}).
            top.clone_from(&accumulator[degree - 1]);
            accumulator.rotate_right(1);
            accumulator[0].clone_from(zero);
            if !top.is_zero() {
                top.neg_assign();
                for (slot, coefficient) in accumulator.iter_mut().zip(params.modulus.iter()) {
                    slot.mul_add_assign(top, coefficient, product);
                }
            }
            for (slot, right) in accumulator.iter_mut().zip(&b.coefficients) {
                slot.mul_add_assign(left, right, product);
            }
        }
        for (target, term) in self.coefficients.iter_mut().zip(accumulator.iter()) {
            *target += term;
        }
        if !Arc::ptr_eq(&scratch.params, params) {
            scratch.params = Arc::clone(params);
        }
    }

    fn neg_assign(&mut self) {
        for coefficient in &mut self.coefficients {
            coefficient.neg_assign();
        }
    }

    fn add_one_assign(&mut self) {
        self.coefficients[0].add_one_assign();
    }
}

#[cfg(not(verify_lean))]
impl<F: FieldIdentity> PanelCarrier for QuotientElement<F> {
    type Base = F;

    fn relative_degree(&self) -> usize {
        self.params.degree
    }

    fn coefficient(&self, index: usize) -> &F {
        &self.coefficients[index]
    }

    fn modulus_coefficient(&self, index: usize) -> F {
        assert!(
            index < self.params.degree,
            "modulus index {index} out of range"
        );
        self.params.modulus.coeff(index)
    }

    fn from_coefficients_unchecked(template: &Self, coefficients: &[F]) -> Self {
        assert_eq!(
            coefficients.len(),
            template.params.degree,
            "QuotientElement::from_coefficients_unchecked: coefficient count"
        );
        template.params.element(coefficients.iter().cloned())
    }

    fn assert_same_field(&self, other: &Self) {
        self.assert_compatible(other);
    }
}

impl<F: FieldIdentity> FieldIdentity for QuotientElement<F> {
    fn field_id(&self) -> FieldId {
        self.params.field_id.clone()
    }

    fn write_prime_coords(&self, out: &mut Vec<u64>) {
        out.clear();
        let mut coefficient_coordinates = Vec::new();
        for coefficient in &self.coefficients {
            coefficient.write_prime_coords(&mut coefficient_coordinates);
            out.extend_from_slice(&coefficient_coordinates);
        }
    }

    fn from_prime_coords(&self, coords: &[u64]) -> Result<Self, FieldError> {
        if coords.len() != self.params.absolute_degree {
            return Err(FieldError::CoordinateCountMismatch {
                expected: self.params.absolute_degree,
                found: coords.len(),
            });
        }
        self.field().element_from_prime_coords(coords)
    }
}

impl<F: FieldIdentity> FieldExtension for QuotientField<F> {
    type Base = F;
    type Ext = QuotientElement<F>;

    fn certificate(&self) -> &ExtensionCertificate {
        &self.params.certificate
    }

    fn base_zero(&self) -> Self::Base {
        self.params.base_zero.clone()
    }

    fn embed(&self, x: &Self::Base) -> Self::Ext {
        self.element(vec![x.clone()])
            .expect("FieldExtension::embed receives an element of its named base")
    }

    fn try_restrict(&self, x: &Self::Ext) -> Option<Self::Base> {
        if x.params.field_id != self.params.field_id
            || x.coefficients[1..]
                .iter()
                .any(|coefficient| !coefficient.is_zero())
        {
            return None;
        }
        canonicalize_coefficient(&self.params.base_zero, &x.coefficients[0]).ok()
    }

    fn contains(&self, x: &Self::Ext) -> bool {
        x.params.field_id == self.params.field_id
            && x.coefficients[1..].iter().all(FiniteField::is_zero)
    }
}

/// Compile-time declaration of the quotient $B\lbrack x\rbrack/(f)$ of relative degree `R`.
///
/// The implementor is a zero-sized marker naming the base field and the monic
/// modulus, in the spirit of [`ExtConfig`](crate::gfpn::ExtConfig) but for an
/// arbitrary degree rather than a binomial one. [`MODULUS`](Self::MODULUS)
/// holds the low coefficients $f_0, \ldots, f_{R-1}$ constant first; the
/// leading $f_R = 1$ is implicit, the same convention
/// [`Gf2mWideConfig`](crate::gf2m::Gf2mWideConfig) uses for its top bit.
///
/// Declaring the modulus does not decide it. [`ConstQuotient::extension`] runs
/// [`prove_irreducible`] over the declaration and reports a typed error when it
/// is reducible; see `@/inv/caller-trusted-fast-paths` for the trust model
/// [`ConstQuotient::extension_unchecked`] applies instead.
///
/// The configuration is `'static` because its carrier is a [`FiniteField`]; a
/// modulus chosen at run time belongs in [`QuotientElement`], whose elements
/// share their parameters through an `Arc`.
///
/// # Examples
///
/// ```
/// use gf2_core::field::extension::FieldExtension;
/// use gf2_core::gfp::Fp;
/// use gf2_core::gfpn::{ConstQuotient, ConstQuotientConfig};
///
/// // GF(2^4) = GF(2)[x] / (x^4 + x + 1). The leading one is not listed.
/// struct Gf16;
/// impl ConstQuotientConfig<4> for Gf16 {
///     type BaseField = Fp<2>;
///     const MODULUS: [Fp<2>; 4] = [Fp::new(1), Fp::new(1), Fp::new(0), Fp::new(0)];
/// }
///
/// assert_eq!(ConstQuotient::<4, Gf16>::extension()?.ext_order(), Some(16));
/// # Ok::<(), gf2_core::field::FieldError>(())
/// ```
pub trait ConstQuotientConfig<const R: usize>: 'static {
    /// The base field $B$, itself a compile-time carrier with an identity.
    type BaseField: ConstField + FieldIdentity;

    /// Supply a compiled presentation by passing the shape unchanged to
    /// [`ConstQuotient::for_tower`](crate::gfpn::ConstQuotient::for_tower).
    /// It panics when the flat carrier's prime base names a different
    /// [resource marker](crate::field::resources::ResourceMarker) from this
    /// tower's, so a configuration generic over the marker passes it to both.
    #[cfg(not(verify_lean))]
    fn quotient_flat(
        _: FlatShape,
    ) -> Option<FlatPresentation<ConstQuotient<R, Self>, impl FiniteField>>
    where
        Self: Sized,
    {
        None::<FlatPresentation<_, Self::BaseField>>
    }

    /// The low modulus coefficients $f_0, \ldots, f_{R-1}$, constant first.
    ///
    /// The leading coefficient $f_R = 1$ is implicit, so the declared modulus
    /// is $x^{R} + \sum_{i<R} f_i x^{i}$ and is monic by construction.
    const MODULUS: [Self::BaseField; R];
}

/// An element of the compile-time quotient $B\lbrack x\rbrack/(f)$ declared by `C`.
///
/// The element is exactly its `R` base coefficients, constant first: no modulus,
/// no descriptor, and no certificate is stored per value, and every arithmetic
/// path monomorphizes over [`ConstQuotientConfig::MODULUS`]. Validation is
/// therefore never on an arithmetic path — it happens once, when a caller asks
/// [`extension`](Self::extension) for a witness.
///
/// This carrier and [`QuotientField`] present the same field whenever they
/// declare the same base and modulus: the two share one [`FieldId`], write
/// identical canonical coordinates, and
/// [`convert_element`](crate::field::extension::convert_element) transports
/// elements between them. The module documentation states the full equivalence
/// contract.
///
/// Equality and hashing cover the coefficients only, because the type already
/// fixes the presentation.
///
/// [`gemm`](crate::field::matrix::gemm) over this carrier runs as
/// base-field `gemm` calls on coefficient panels, $K(R)$ under Karatsuba and
/// $2R - 1$ under evaluation and interpolation ([`crate::field::panel_gemm`]
/// selects the algorithm), once `m · k · n` reaches
/// [`structural_min_volume`](crate::field::panel_gemm::structural_min_volume);
/// [`gemm_with_panel_threshold`](crate::field::matrix::gemm_with_panel_threshold)
/// overrides that threshold or forces the per-cell route.
///
/// Delayed product sums keep the `2R - 1` unreduced polynomial coefficients
/// in base-field wide accumulators, reducing each coefficient and folding by
/// the modulus once per chunk. The chunk budget is the base field's
/// [`max_unreduced_additions`](FiniteField::max_unreduced_additions) divided
/// by `R`, since one coefficient contains at most `R` base products. When
/// that quotient is zero, products are fully reduced and the budget is one.
///
/// [`resource_policy`](FiniteField::resource_policy) reports the policy of the
/// base field, which also governs the tables of this extension.
/// [`ResourcePolicy`](crate::field::resources::ResourcePolicy) lists them.
pub struct ConstQuotient<const R: usize, C: ConstQuotientConfig<R>> {
    coefficients: [C::BaseField; R],
}

/// Fixed-size polynomial accumulator for [`ConstQuotient`].
///
/// The low half stores degrees below `R`, the high half degrees `R` through
/// `2R - 2`; its final slot stays zero. Addition takes `O(R)` base-wide additions.
#[derive(Clone, Debug)]
pub struct ConstQuotientWide<W, const R: usize> {
    low: [W; R],
    high: [W; R],
}

impl<W: AddAssign, const R: usize> AddAssign for ConstQuotientWide<W, R> {
    #[inline]
    fn add_assign(&mut self, rhs: Self) {
        for (slot, value) in self.low.iter_mut().zip(rhs.low) {
            *slot += value;
        }
        for (slot, value) in self.high[..R.saturating_sub(1)].iter_mut().zip(rhs.high) {
            *slot += value;
        }
    }
}

impl<W: AddAssign, const R: usize> Add for ConstQuotientWide<W, R> {
    type Output = Self;

    #[inline]
    fn add(mut self, rhs: Self) -> Self {
        self += rhs;
        self
    }
}

#[inline]
fn subtract_modulus_term<B: ConstField>(slot: &mut B, carry: B, coefficient: B) {
    if coefficient.is_one() {
        *slot = *slot - carry;
    } else if !coefficient.is_zero() {
        *slot = *slot - carry * coefficient;
    }
}

impl<W: Clone + AddAssign, const R: usize> ConstQuotientWide<W, R> {
    #[inline]
    fn product<B: ConstField<Wide = W>>(
        a: &[B; R],
        b: &[B; R],
        product: impl Fn(&B, &B) -> W,
    ) -> Self {
        let zero = product(&B::zero(), &B::zero());
        let mut wide = Self {
            low: std::array::from_fn(|_| zero.clone()),
            high: std::array::from_fn(|_| zero.clone()),
        };
        wide.add_product(a, b, product);
        wide
    }

    /// Adds each base product to its coefficient as soon as it is formed.
    #[inline]
    fn add_product<B: ConstField<Wide = W>>(
        &mut self,
        a: &[B; R],
        b: &[B; R],
        product: impl Fn(&B, &B) -> W,
    ) {
        for (i, a) in a.iter().enumerate() {
            for (j, b) in b.iter().enumerate() {
                let slot = if i + j < R {
                    &mut self.low[i + j]
                } else {
                    &mut self.high[i + j - R]
                };
                *slot += product(a, b);
            }
        }
    }

    #[inline]
    fn reduce<B: ConstField<Wide = W>>(
        &self,
        modulus: &[B; R],
        reduce: impl Fn(&W) -> B,
    ) -> [B; R] {
        let mut low = std::array::from_fn(|i| reduce(&self.low[i]));
        let mut high: [B; R] = std::array::from_fn(|i| reduce(&self.high[i]));
        for offset in (0..R.saturating_sub(1)).rev() {
            let carry = high[offset];
            if !carry.is_zero() {
                for (j, coefficient) in modulus.iter().enumerate() {
                    let slot = if offset + j < R {
                        &mut low[offset + j]
                    } else {
                        &mut high[offset + j - R]
                    };
                    subtract_modulus_term(slot, carry, *coefficient);
                }
            }
        }
        low
    }
}

/// The extension witness for a compile-time quotient, and the compile-time
/// counterpart of [`QuotientField`].
///
/// Build it with [`ConstQuotient::extension`] (deciding) or
/// [`ConstQuotient::extension_unchecked`] (trusting).
pub type ConstQuotientExt<const R: usize, C> = ConstExt<ConstQuotient<R, C>>;

/// Returns the canonical [`ModulusId`] of the declaration `C`, restoring the
/// implicit leading one.
fn const_modulus_id<const R: usize, C: ConstQuotientConfig<R>>() -> Result<ModulusId, FieldError> {
    let base_zero = <C::BaseField as ConstField>::zero();
    let base_id = base_zero.field_id();
    let modulus = C::MODULUS;
    let mut coordinates = Vec::with_capacity((R + 1) * base_id.degree());
    let mut buffer = Vec::new();
    for coefficient in modulus.iter() {
        coefficient.write_prime_coords(&mut buffer);
        coordinates.extend_from_slice(&buffer);
    }
    <C::BaseField as ConstField>::one().write_prime_coords(&mut buffer);
    coordinates.extend_from_slice(&buffer);
    ModulusId::new(&base_id, coordinates)
}

impl<const R: usize, C: ConstQuotientConfig<R>> ConstQuotient<R, C> {
    /// Wraps an already reduced coefficient array, constant first.
    ///
    /// Every array of `R` base coefficients is a canonical representative, so
    /// no reduction runs. Use [`reduce`](Self::reduce) for a longer vector.
    ///
    /// # Panics
    ///
    /// Fails to compile, rather than panicking, when `R` is zero: a quotient
    /// modulus has degree at least one.
    pub fn new(coefficients: [C::BaseField; R]) -> Self {
        const { assert!(R > 0, "a quotient modulus has degree at least one") };
        Self { coefficients }
    }

    /// Reduces a coefficient slice of any length modulo the declared modulus.
    ///
    /// `coefficients[i]` is the coefficient of $x^i$. The compile-time
    /// counterpart of [`QuotientField::element`], and the one construction path
    /// that allocates.
    ///
    /// # Complexity
    ///
    /// `O(n R)` base-field operations for `n` input coefficients.
    pub fn reduce(coefficients: &[C::BaseField]) -> Self {
        let (_, remainder) = FieldPoly::new(clone_slice(coefficients, 0)).div_rem(&Self::modulus());
        Self::from_remainder(&remainder)
    }

    /// Returns the fixed-length coefficient array, constant first.
    pub fn coefficients(&self) -> &[C::BaseField; R] {
        &self.coefficients
    }

    /// Returns the declared monic modulus with its implicit leading one
    /// restored, constant coefficient first.
    ///
    /// # Complexity
    ///
    /// `O(R)`; the polynomial is materialized from the associated constant.
    pub fn modulus() -> FieldPoly<C::BaseField> {
        let mut coefficients = clone_slice(&C::MODULUS, R + 1);
        coefficients.push(<C::BaseField as ConstField>::one());
        FieldPoly::new(coefficients)
    }

    /// Returns the class of the polynomial indeterminate $x$.
    ///
    /// For a degree-one modulus this is its reduced constant representative;
    /// for every higher degree the coefficient vector is `[0, 1, 0, ...]`.
    ///
    /// # Complexity
    ///
    /// `O(R)` base-field operations.
    pub fn indeterminate() -> Self {
        Self::reduce(&[
            <C::BaseField as ConstField>::zero(),
            <C::BaseField as ConstField>::one(),
        ])
    }

    /// Decides the declared modulus and returns the extension witness.
    ///
    /// This is the validating construction path. It runs [`prove_irreducible`]
    /// over the declaration and, on success, returns a witness carrying
    /// [`CertificateBasis::Proved`](crate::field::extension::CertificateBasis::Proved).
    /// Every in-tree [`ConstQuotientConfig`] is built through this path in the
    /// shared conformance harness, so in-tree declarations are decided in CI.
    ///
    /// # Errors
    ///
    /// - [`FieldError::ReducibleModulus`] when the complete decision finds a
    ///   factor of the declared modulus.
    /// - [`FieldError::ModulusDegreeTooSmall`] or
    ///   [`FieldError::UnsupportedSize`] when the declared degree cannot name a
    ///   quotient.
    /// - [`FieldError::IdentityMismatch`] when the resulting certificate does
    ///   not name this declaration, which is an implementation defect rather
    ///   than a caller error.
    ///
    /// # Complexity
    ///
    /// The `O(d log(p) R^3)` conservative bound of [`prove_irreducible`], for
    /// base degree `d`, characteristic `p`, and relative degree `R`. The
    /// returned witness is the memo: holding it is what keeps repeated use from
    /// repeating the decision.
    ///
    /// # Examples
    ///
    /// ```
    /// use gf2_core::field::FieldError;
    /// use gf2_core::gfp::Fp;
    /// use gf2_core::gfpn::{ConstQuotient, ConstQuotientConfig};
    ///
    /// // x^4 + 1 = (x + 1)^4 over GF(2): a declaration that is not a field.
    /// struct Reducible;
    /// impl ConstQuotientConfig<4> for Reducible {
    ///     type BaseField = Fp<2>;
    ///     const MODULUS: [Fp<2>; 4] = [Fp::new(1), Fp::new(0), Fp::new(0), Fp::new(0)];
    /// }
    ///
    /// assert!(matches!(
    ///     ConstQuotient::<4, Reducible>::extension(),
    ///     Err(FieldError::ReducibleModulus { .. })
    /// ));
    /// ```
    pub fn extension() -> Result<ConstQuotientExt<R, C>, FieldError> {
        let base_zero = <C::BaseField as ConstField>::zero();
        let certificate = prove_irreducible(&Self::modulus(), &base_zero)?;
        ConstExt::from_certificate_unchecked(certificate.extension_certificate())
    }

    /// Returns the extension witness without deciding the declared modulus.
    ///
    /// The witness records
    /// [`CertificateBasis::Declared`](crate::field::extension::CertificateBasis::Declared),
    /// which is the honest name for evidence that rests on the type-level
    /// declaration alone.
    ///
    /// # Contract
    ///
    /// The caller promises that the declared modulus is irreducible over the
    /// declared base. Violating that precondition gives unspecified
    /// mathematical results (GIGO) — the carrier is then a ring that is not a
    /// field, and inversion in particular returns a residue that is not an
    /// inverse — never memory unsafety. This is the caller-trusted
    /// validation-cost fast path fixed by `@/inv/caller-trusted-fast-paths`;
    /// [`extension`](Self::extension) is the deciding counterpart.
    ///
    /// # Complexity
    ///
    /// `O(R)` structural work on the identities; no decision procedure runs.
    ///
    /// # Examples
    ///
    /// ```
    /// use gf2_core::field::extension::{CertificateBasis, FieldExtension};
    /// use gf2_core::gfp::Fp;
    /// use gf2_core::gfpn::{ConstQuotient, ConstQuotientConfig};
    ///
    /// struct Gf16;
    /// impl ConstQuotientConfig<4> for Gf16 {
    ///     type BaseField = Fp<2>;
    ///     const MODULUS: [Fp<2>; 4] = [Fp::new(1), Fp::new(1), Fp::new(0), Fp::new(0)];
    /// }
    ///
    /// let trusted = ConstQuotient::<4, Gf16>::extension_unchecked();
    /// let decided = ConstQuotient::<4, Gf16>::extension()?;
    /// assert_eq!(trusted.certificate().basis(), CertificateBasis::Declared);
    /// assert_eq!(decided.certificate().basis(), CertificateBasis::Proved);
    /// assert_eq!(trusted.ext_id(), decided.ext_id());
    /// # Ok::<(), gf2_core::field::FieldError>(())
    /// ```
    pub fn extension_unchecked() -> ConstQuotientExt<R, C> {
        ConstExt::new()
    }

    /// Returns the runtime descriptor for this same presentation.
    ///
    /// The two carriers produce equal [`FieldId`]s, so this is the bridge a
    /// caller crosses to move a compile-time field into exploratory runtime
    /// code. It decides the modulus exactly as [`QuotientField::new`] does; a
    /// caller already holding an [`IrreducibilityCertificate`] uses
    /// [`QuotientField::from_certificate`] instead of paying twice.
    ///
    /// # Errors
    ///
    /// The conditions of [`QuotientField::new`], for the declared modulus.
    ///
    /// # Complexity
    ///
    /// One [`prove_irreducible`] decision over the declared modulus.
    pub fn runtime_field() -> Result<QuotientField<C::BaseField>, FieldError> {
        QuotientField::new(<C::BaseField as ConstField>::zero(), Self::modulus())
    }

    /// Copies a reduced polynomial into the fixed-size coefficient array,
    /// zero-padding the unused high positions.
    fn from_remainder(remainder: &FieldPoly<C::BaseField>) -> Self {
        let mut coefficients = [<C::BaseField as ConstField>::zero(); R];
        for (slot, value) in coefficients.iter_mut().zip(remainder.iter()) {
            *slot = *value;
        }
        Self::new(coefficients)
    }

    /// Multiplies and reduces without allocating.
    ///
    /// Horner's scheme over the left operand: each step multiplies the
    /// accumulator by $x$ — a shift plus the rewrite
    /// $x^{R} = -\sum_{i<R} f_i x^{i}$ — and then adds a scalar multiple of the
    /// right operand. A `2R - 1` convolution buffer is never materialized, so
    /// the whole product stays in one `R`-wide array.
    fn multiply(&self, other: &Self) -> Self {
        let modulus = C::MODULUS;
        let zero = <C::BaseField as ConstField>::zero();
        let mut accumulator = [zero; R];
        for index in (0..R).rev() {
            let carry = accumulator[R - 1];
            for position in (1..R).rev() {
                accumulator[position] = accumulator[position - 1];
            }
            accumulator[0] = zero;
            if !carry.is_zero() {
                for (slot, coefficient) in accumulator.iter_mut().zip(modulus.iter()) {
                    subtract_modulus_term(slot, carry, *coefficient);
                }
            }
            let scalar = self.coefficients[index];
            if !scalar.is_zero() {
                for (slot, coefficient) in accumulator.iter_mut().zip(other.coefficients.iter()) {
                    *slot += scalar * *coefficient;
                }
            }
        }
        Self::new(accumulator)
    }

    /// Inverts through the shared [`euclid_inverse`] procedure.
    fn inverse(&self) -> Option<Self> {
        let reduced = euclid_inverse(
            &Self::modulus(),
            &FieldPoly::new(clone_slice(&self.coefficients, 0)),
        )?;
        Some(Self::from_remainder(&reduced))
    }
}

// Manual trait impls, so that no bound lands on the config marker itself; only
// `C::BaseField` needs them, and `ConstField: FiniteField + Copy` supplies them.

impl<const R: usize, C: ConstQuotientConfig<R>> Clone for ConstQuotient<R, C> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<const R: usize, C: ConstQuotientConfig<R>> Copy for ConstQuotient<R, C> {}

impl<const R: usize, C: ConstQuotientConfig<R>> PartialEq for ConstQuotient<R, C> {
    fn eq(&self, other: &Self) -> bool {
        self.coefficients == other.coefficients
    }
}

impl<const R: usize, C: ConstQuotientConfig<R>> Eq for ConstQuotient<R, C> {}

impl<const R: usize, C: ConstQuotientConfig<R>> Hash for ConstQuotient<R, C> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.coefficients.hash(state);
    }
}

impl<const R: usize, C: ConstQuotientConfig<R>> fmt::Debug for ConstQuotient<R, C> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ConstQuotient")
            .field("coefficients", &self.coefficients)
            .field("field", &<Self as FieldIdentity>::field_id_hint())
            .finish()
    }
}

impl<const R: usize, C: ConstQuotientConfig<R>> Add for ConstQuotient<R, C> {
    type Output = Self;

    /// Adds coefficient-wise in `O(R)` base-field additions.
    fn add(mut self, rhs: Self) -> Self {
        for (slot, value) in self.coefficients.iter_mut().zip(rhs.coefficients.iter()) {
            *slot += *value;
        }
        self
    }
}

impl<const R: usize, C: ConstQuotientConfig<R>> Sub for ConstQuotient<R, C> {
    type Output = Self;

    /// Subtracts coefficient-wise in `O(R)` base-field subtractions.
    fn sub(mut self, rhs: Self) -> Self {
        for (slot, value) in self.coefficients.iter_mut().zip(rhs.coefficients.iter()) {
            *slot = *slot - *value;
        }
        self
    }
}

impl<const R: usize, C: ConstQuotientConfig<R>> Neg for ConstQuotient<R, C> {
    type Output = Self;

    /// Negates every coefficient in `O(R)` base-field negations.
    fn neg(mut self) -> Self {
        for slot in self.coefficients.iter_mut() {
            *slot = -*slot;
        }
        self
    }
}

impl<const R: usize, C: ConstQuotientConfig<R>> Mul for ConstQuotient<R, C> {
    type Output = Self;

    /// Multiplies and reduces in `O(R^2)` base-field operations.
    fn mul(self, rhs: Self) -> Self {
        self.multiply(&rhs)
    }
}

impl<const R: usize, C: ConstQuotientConfig<R>> Div for ConstQuotient<R, C> {
    type Output = Self;

    /// Divides through extended-Euclid inversion.
    ///
    /// # Panics
    ///
    /// Panics when `rhs` is zero, matching the crate's other field carriers.
    #[allow(clippy::suspicious_arithmetic_impl)]
    fn div(self, rhs: Self) -> Self {
        self * rhs
            .inv()
            .expect("division by zero in a polynomial quotient field")
    }
}

impl<const R: usize, C: ConstQuotientConfig<R>> AddAssign for ConstQuotient<R, C> {
    fn add_assign(&mut self, rhs: Self) {
        *self = *self + rhs;
    }
}

impl<const R: usize, C: ConstQuotientConfig<R>> AddAssign<&Self> for ConstQuotient<R, C> {
    fn add_assign(&mut self, rhs: &Self) {
        *self = *self + *rhs;
    }
}

impl<const R: usize, C: ConstQuotientConfig<R>> SubAssign<&Self> for ConstQuotient<R, C> {
    fn sub_assign(&mut self, rhs: &Self) {
        *self = *self - *rhs;
    }
}

impl<const R: usize, C: ConstQuotientConfig<R>> MulAssign<&Self> for ConstQuotient<R, C> {
    fn mul_assign(&mut self, rhs: &Self) {
        *self = *self * *rhs;
    }
}

impl<const R: usize, C: ConstQuotientConfig<R>> Add<&ConstQuotient<R, C>> for ConstQuotient<R, C> {
    type Output = ConstQuotient<R, C>;

    fn add(self, rhs: &ConstQuotient<R, C>) -> ConstQuotient<R, C> {
        self + *rhs
    }
}

impl<const R: usize, C: ConstQuotientConfig<R>> Add for &ConstQuotient<R, C> {
    type Output = ConstQuotient<R, C>;

    fn add(self, rhs: Self) -> ConstQuotient<R, C> {
        *self + *rhs
    }
}

impl<const R: usize, C: ConstQuotientConfig<R>> Sub<&ConstQuotient<R, C>> for ConstQuotient<R, C> {
    type Output = ConstQuotient<R, C>;

    fn sub(self, rhs: &ConstQuotient<R, C>) -> ConstQuotient<R, C> {
        self - *rhs
    }
}

impl<const R: usize, C: ConstQuotientConfig<R>> Sub for &ConstQuotient<R, C> {
    type Output = ConstQuotient<R, C>;

    fn sub(self, rhs: Self) -> ConstQuotient<R, C> {
        *self - *rhs
    }
}

impl<const R: usize, C: ConstQuotientConfig<R>> Mul<&ConstQuotient<R, C>> for ConstQuotient<R, C> {
    type Output = ConstQuotient<R, C>;

    fn mul(self, rhs: &ConstQuotient<R, C>) -> ConstQuotient<R, C> {
        self * *rhs
    }
}

impl<const R: usize, C: ConstQuotientConfig<R>> Mul for &ConstQuotient<R, C> {
    type Output = ConstQuotient<R, C>;

    fn mul(self, rhs: Self) -> ConstQuotient<R, C> {
        *self * *rhs
    }
}

impl<const R: usize, C: ConstQuotientConfig<R>> Div<&ConstQuotient<R, C>> for ConstQuotient<R, C> {
    type Output = ConstQuotient<R, C>;

    fn div(self, rhs: &ConstQuotient<R, C>) -> ConstQuotient<R, C> {
        self / *rhs
    }
}

impl<const R: usize, C: ConstQuotientConfig<R>> Div for &ConstQuotient<R, C> {
    type Output = ConstQuotient<R, C>;

    fn div(self, rhs: Self) -> ConstQuotient<R, C> {
        *self / *rhs
    }
}

impl<const R: usize, C: ConstQuotientConfig<R>> Neg for &ConstQuotient<R, C> {
    type Output = ConstQuotient<R, C>;

    fn neg(self) -> ConstQuotient<R, C> {
        -(*self)
    }
}

impl<const R: usize, C: ConstQuotientConfig<R>> FiniteField for ConstQuotient<R, C> {
    type Cells = crate::field::FieldVec<Self>;
    type Characteristic = u64;
    type Wide = ConstQuotientWide<<C::BaseField as FiniteField>::Wide, R>;

    #[cfg(not(verify_lean))]
    #[inline]
    fn resource_policy(&self) -> crate::field::resources::ResourcePolicy {
        self.coefficients
            .first()
            .map(FiniteField::resource_policy)
            .unwrap_or_default()
    }

    #[cfg(not(verify_lean))]
    fn prepare_resources(&self) {
        crate::field::packed_powers::prepare(self);
        if let Some(coefficient) = self.coefficients.first() {
            coefficient.prepare_resources();
        }
    }

    #[cfg(not(verify_lean))]
    #[inline(always)]
    fn flat_presentation(shape: FlatShape) -> Option<FlatPresentation<Self, impl FiniteField>> {
        C::quotient_flat(shape)
    }

    #[cfg(not(verify_lean))]
    fn product_units<const PREFLIGHT: bool>(
        &self,
        tower: crate::reference::TowerPresentation,
    ) -> usize {
        let base = self.coefficients.first().map_or(1, |c| {
            c.product_units::<PREFLIGHT>(crate::reference::TowerPresentation::Native)
        });
        let native = self
            .coefficients
            .len()
            .saturating_pow(2)
            .saturating_mul(base);
        tower.product_bound(self, native)
    }

    #[cfg(not(verify_lean))]
    fn presentation_coordinates(
        &self,
    ) -> Option<impl crate::field::PresentationCoordinates<Self> + '_> {
        use crate::field::{CoordinateLayout, PresentationCoordinates};
        let base = crate::field::coordinates::quotient_base(self.coefficients.first()?);
        let layout = if base.layout() == CoordinateLayout::Prime {
            CoordinateLayout::FixedPrimeQuotient
        } else {
            CoordinateLayout::Extension
        };
        Some(crate::field::coordinates::extension(
            self,
            base,
            FieldIdentity::field_id,
            |v, i| &mut v.coefficients[i],
            |_, _| true,
            layout,
        ))
    }

    fn characteristic(&self) -> Self::Characteristic {
        <C::BaseField as ConstField>::zero().characteristic()
    }

    fn extension_degree(&self) -> usize {
        R * <C::BaseField as ConstField>::zero().extension_degree()
    }

    fn is_zero(&self) -> bool {
        self.coefficients.iter().all(FiniteField::is_zero)
    }

    fn is_one(&self) -> bool {
        self.coefficients[0].is_one() && self.coefficients[1..].iter().all(FiniteField::is_zero)
    }

    /// Inverts with polynomial extended Euclid in `O(R^2)` base-field
    /// operations, through the same procedure the runtime carrier uses.
    fn inv(&self) -> Option<Self> {
        self.inverse()
    }

    fn zero_like(&self) -> Self {
        <Self as ConstField>::zero()
    }

    fn one_like(&self) -> Self {
        <Self as ConstField>::one()
    }

    fn zero_hint() -> Option<Self> {
        Some(<Self as ConstField>::zero())
    }

    crate::field::panel_gemm::panel_gemm_hook!();

    #[inline]
    fn cardinality_log2_hint() -> Option<u32> {
        crate::field::extension::extension_order_log2::<C::BaseField>(R)
    }

    /// Applies multiplication by `a` as an `R × R` base-field map to the
    /// batch, using the base's whole-product hook. Declines without changing
    /// `y` when that hook is unavailable. For `n` entries, uses
    /// `O(R² (n + 1))` base operations and `O(R² + R n)` scratch.
    ///
    /// # Panics
    ///
    /// Panics if the slice lengths differ.
    #[cfg(not(verify_lean))]
    fn try_simd_axpy(
        choice: crate::reference::Routes,
        y: &mut [Self],
        a: &Self,
        x: &[Self],
    ) -> bool {
        Self::try_simd_axpy_with_workspace(choice, y, a, x, None)
    }

    /// [`try_simd_axpy`](Self::try_simd_axpy) with the base product on
    /// `scratch`.
    #[cfg(not(verify_lean))]
    fn try_simd_axpy_with_workspace(
        choice: crate::reference::Routes,
        y: &mut [Self],
        a: &Self,
        x: &[Self],
        scratch: Option<&mut crate::field::panel_gemm::WorkspacePart>,
    ) -> bool {
        assert_eq!(y.len(), x.len(), "axpy: slice lengths differ");
        if x.is_empty() || a.is_zero() {
            return true;
        }
        if a.is_one() {
            for (y, x) in y.iter_mut().zip(x) {
                *y += x;
            }
            return true;
        }
        let capability = C::BaseField::gemm_capability(choice, R, R, x.len());
        if !capability.classical && capability.lane_width <= 1 {
            return false;
        }
        let zero = <C::BaseField as ConstField>::zero();
        let mut map = vec![zero; R * R];
        let mut column = a.coefficients;
        for j in 0..R {
            // Column j is a * x^j modulo the declared polynomial.
            for i in 0..R {
                map[i * R + j] = column[i];
            }
            if j + 1 < R {
                let carry = column[R - 1];
                column.rotate_right(1);
                column[0] = zero;
                if !carry.is_zero() {
                    for (slot, coefficient) in column.iter_mut().zip(C::MODULUS) {
                        *slot = *slot - carry * coefficient;
                    }
                }
            }
        }
        let mut packed = Vec::with_capacity(R * x.len());
        for value in x {
            packed.extend_from_slice(&value.coefficients);
        }
        let mut products = vec![zero; R * x.len()];
        let ran =
            crate::field::panel_gemm::with_lent_fields::<C::BaseField, _>(scratch, |scratch| {
                C::BaseField::try_simd_gemm_classical(
                    choice,
                    &map,
                    &packed,
                    R,
                    R,
                    x.len(),
                    &mut products,
                    scratch,
                )
            });
        if !ran {
            return false;
        }
        // One pass over `y`; the rows share length `n`, so no per-element checks remain.
        let n = x.len();
        let y = &mut y[..n];
        let rows: [&[C::BaseField]; R] = std::array::from_fn(|i| &products[i * n..(i + 1) * n]);
        for j in 0..n {
            for i in 0..R {
                y[j].coefficients[i] += rows[i][j];
            }
        }
        true
    }

    fn to_wide(&self) -> Self::Wide {
        Self::Wide {
            low: std::array::from_fn(|i| self.coefficients[i].to_wide()),
            high: std::array::from_fn(|_| <C::BaseField as ConstField>::zero().to_wide()),
        }
    }

    #[inline]
    fn mul_to_wide(&self, rhs: &Self) -> Self::Wide {
        if C::BaseField::max_unreduced_additions() < R {
            return (*self * *rhs).to_wide();
        }
        Self::Wide::product(
            &self.coefficients,
            &rhs.coefficients,
            C::BaseField::mul_to_wide,
        )
    }

    #[inline]
    fn reduce_wide(wide: &Self::Wide) -> Self {
        Self::new(wide.reduce(&C::MODULUS, C::BaseField::reduce_wide))
    }

    #[inline]
    fn mul_product_sum_wide(&self, rhs: &Self) -> Self::Wide {
        if C::BaseField::max_unreduced_additions() < R {
            return (*self * *rhs).to_wide();
        }
        Self::Wide::product(
            &self.coefficients,
            &rhs.coefficients,
            C::BaseField::mul_product_sum_wide,
        )
    }

    #[inline]
    fn reduce_product_sum_wide(wide: &Self::Wide) -> Self {
        if C::BaseField::max_unreduced_additions() < R {
            return Self::reduce_wide(wide);
        }
        // Each coefficient stays in the base's product-sum representation
        // (e.g. Montgomery R²) until its paired reduction, before the fold.
        Self::new(wide.reduce(&C::MODULUS, C::BaseField::reduce_product_sum_wide))
    }

    /// For a quadratic, fold the sparse entry times x once per dense row.
    /// Each output then accumulates two coordinates instead of a convolution.
    #[cfg(not(verify_lean))]
    fn try_simd_spmm(
        (a_row_ptr, a_col_idx, a_values): (&[usize], &[usize], &[Self]),
        b: &[Self],
        n: usize,
        out: &mut [Self],
        strips: crate::reference::RowStrips,
    ) -> bool {
        // Reuse the second column of the multiplication map across outputs.
        if R != 2 || n < 2 || C::BaseField::max_unreduced_additions() < R {
            return false;
        }
        let limit = Self::max_unreduced_additions();
        let units = n.saturating_mul(
            <Self as ConstField>::zero()
                .product_units::<false>(crate::reference::TowerPresentation::Native),
        );
        // Capture the width by value to avoid a reload per sparse entry.
        // Keep the serial call direct even when strip tasks share the body.
        strips.fill_rows(
            a_row_ptr,
            n,
            units,
            out,
            #[inline(always)]
            move |a_row_ptr, out| {
                let zero = <C::BaseField as ConstField>::zero();
                let blank = std::array::from_fn::<_, R, _>(|_| zero.mul_product_sum_wide(&zero));
                let mut sums = vec![blank.clone(); n];
                for (bounds, row) in a_row_ptr.windows(2).zip(out.chunks_exact_mut(n)) {
                    let range = bounds[0]..bounds[1];
                    if range.is_empty() {
                        row.fill(Self::new([zero; R]));
                        continue;
                    }
                    let chunks = a_col_idx[range.clone()]
                        .chunks(limit)
                        .zip(a_values[range].chunks(limit));
                    for (chunk, (cols, values)) in chunks.enumerate() {
                        sums.fill(blank.clone());
                        for (&k, a) in cols.iter().zip(values) {
                            let left = a.coefficients;
                            let mut shifted = left;
                            shifted.rotate_right(1);
                            shifted[0] = zero;
                            for (slot, coefficient) in shifted.iter_mut().zip(C::MODULUS) {
                                subtract_modulus_term(slot, left[1], coefficient);
                            }
                            for (sum, right) in sums.iter_mut().zip(&b[k * n..][..n]) {
                                for i in 0..R {
                                    sum[i] += left[i].mul_product_sum_wide(&right.coefficients[0])
                                        + shifted[i].mul_product_sum_wide(&right.coefficients[1]);
                                }
                            }
                        }
                        for (cell, sum) in row.iter_mut().zip(&sums) {
                            let part = Self::new(std::array::from_fn(|i| {
                                C::BaseField::reduce_product_sum_wide(&sum[i])
                            }));
                            if chunk == 0 {
                                *cell = part;
                            } else {
                                *cell += part;
                            }
                        }
                    }
                }
            },
        );
        true
    }

    /// Adds each base product to its coefficient of the row sum at once: the
    /// loop holds one base product beside the sum, not a whole unreduced element.
    /// Declines when the base field reduces every product.
    #[cfg(not(verify_lean))]
    fn try_simd_spmv(
        csr: (&[usize], &[usize], &[Self]),
        x: &[Self],
        out: &mut [Self],
        strips: crate::reference::RowStrips,
    ) -> bool {
        if C::BaseField::max_unreduced_additions() < R {
            return false;
        }
        let zero = <Self as ConstField>::zero();
        out.fill(zero);
        let (row_ptr, a_col_idx, a_values) = csr;
        strips.fill_rows(
            row_ptr,
            1,
            zero.product_units::<false>(crate::reference::TowerPresentation::Native),
            out,
            |a_row_ptr, out| {
                csr_matvec_into(
                    (a_row_ptr, a_col_idx, a_values),
                    x,
                    &zero,
                    |v| v,
                    |sum: &mut Self::Wide, a: &Self, b: &Self| {
                        sum.add_product(
                            &a.coefficients,
                            &b.coefficients,
                            C::BaseField::mul_product_sum_wide,
                        )
                    },
                    out,
                );
            },
        );
        true
    }

    fn max_unreduced_additions() -> usize {
        (C::BaseField::max_unreduced_additions() / R).max(1)
    }
}

#[cfg(not(verify_lean))]
impl<const R: usize, C: ConstQuotientConfig<R>> PanelCarrier for ConstQuotient<R, C> {
    type Base = C::BaseField;

    #[inline]
    fn relative_degree(&self) -> usize {
        R
    }

    #[inline]
    fn coefficient(&self, index: usize) -> &C::BaseField {
        &self.coefficients[index]
    }

    #[inline]
    fn modulus_coefficient(&self, index: usize) -> C::BaseField {
        C::MODULUS[index]
    }

    #[inline]
    fn from_coefficients_unchecked(_template: &Self, coefficients: &[C::BaseField]) -> Self {
        let coefficients: [C::BaseField; R] = coefficients.try_into().unwrap_or_else(|_| {
            panic!(
                "ConstQuotient<{R}> takes {R} coefficients, got {}",
                coefficients.len()
            )
        });
        Self::new(coefficients)
    }
}

impl<const R: usize, C: ConstQuotientConfig<R>> ConstField for ConstQuotient<R, C> {
    fn zero() -> Self {
        Self::new([<C::BaseField as ConstField>::zero(); R])
    }

    fn one() -> Self {
        let mut coefficients = [<C::BaseField as ConstField>::zero(); R];
        coefficients[0] = <C::BaseField as ConstField>::one();
        Self::new(coefficients)
    }

    /// Returns $|B|^{R}$.
    ///
    /// # Panics
    ///
    /// Panics when the order exceeds `u128::MAX`, which the trait permits;
    /// probe [`FiniteField::cardinality_log2_hint`] first for a non-panicking
    /// width query.
    fn order() -> u128 {
        <C::BaseField as ConstField>::order()
            .checked_pow(u32::try_from(R).expect("a relative degree fits in u32"))
            .expect("the compile-time quotient order exceeds u128")
    }

    fn order_log2() -> u32 {
        Self::cardinality_log2_hint().expect("the field order width fits in u32")
    }
}

/// The identity is the declared presentation: the base identity, the declared
/// [`ModulusId`], and [`Basis::Polynomial`] — the same triple
/// [`QuotientField`] reports for the same declaration.
impl<const R: usize, C: ConstQuotientConfig<R>> FieldIdentity for ConstQuotient<R, C> {
    /// # Panics
    ///
    /// Panics when the declared modulus does not name a presentation over its
    /// base, which no `ConstQuotientConfig` implementation with in-range
    /// coefficients produces.
    fn field_id(&self) -> FieldId {
        Self::field_id_hint()
            .expect("a ConstQuotientConfig declares a monic modulus over its base field")
    }

    fn field_id_hint() -> Option<FieldId> {
        let base_id = <C::BaseField as ConstField>::zero().field_id();
        FieldId::quotient(base_id, const_modulus_id::<R, C>().ok()?, Basis::Polynomial).ok()
    }

    fn has_field_id_hint() -> bool {
        true
    }

    fn write_prime_coords(&self, out: &mut Vec<u64>) {
        out.clear();
        let mut buffer = Vec::new();
        for coefficient in &self.coefficients {
            coefficient.write_prime_coords(&mut buffer);
            out.extend_from_slice(&buffer);
        }
    }

    fn from_prime_coords(&self, coords: &[u64]) -> Result<Self, FieldError> {
        let base_zero = <C::BaseField as ConstField>::zero();
        let base_degree = base_zero.field_id().degree();
        let expected = R * base_degree;
        if coords.len() != expected {
            return Err(FieldError::CoordinateCountMismatch {
                expected,
                found: coords.len(),
            });
        }
        let mut coefficients = [base_zero; R];
        for (index, (slot, chunk)) in coefficients
            .iter_mut()
            .zip(coords.chunks_exact(base_degree))
            .enumerate()
        {
            *slot = base_zero
                .from_prime_coords(chunk)
                .map_err(|error| shift_coordinate_index(error, index * base_degree))?;
        }
        Ok(Self::new(coefficients))
    }
}

impl<const R: usize, C: ConstQuotientConfig<R>> ConstSimpleExtension for ConstQuotient<R, C> {
    type ConstBase = C::BaseField;

    fn from_base(x: Self::ConstBase) -> Self {
        let mut coefficients = [<C::BaseField as ConstField>::zero(); R];
        coefficients[0] = x;
        Self::new(coefficients)
    }

    fn try_into_base(self) -> Option<Self::ConstBase> {
        self.coefficients[1..]
            .iter()
            .all(FiniteField::is_zero)
            .then_some(self.coefficients[0])
    }

    fn modulus_id() -> ModulusId {
        const_modulus_id::<R, C>()
            .expect("a ConstQuotientConfig declares a monic modulus over its base field")
    }
}

#[cfg(test)]
#[path = "../../tests/support/quotient_fields.rs"]
mod test_fields;
#[cfg(test)]
use crate::gfp::Fp;
#[cfg(test)]
pub(crate) use test_fields::{
    Gf125QuotientConfig, Gf16QuotientConfig, Gf81QuotientConfig, Gf9, Gf9Config,
};

/// A deliberately reducible declaration: x⁴ + 1 = (x + 1)⁴ over GF(2). It
/// satisfies every trait bound and is not a field, which is exactly what the
/// validating path exists to catch; the conformance harness never registers it.
#[cfg(test)]
pub(crate) struct ReducibleGf16QuotientConfig;

#[cfg(test)]
impl ConstQuotientConfig<4> for ReducibleGf16QuotientConfig {
    type BaseField = Fp<2>;
    const MODULUS: [Fp<2>; 4] = [Fp::new(1), Fp::new(0), Fp::new(0), Fp::new(0)];
}

#[cfg(test)]
pub(crate) type ConstGf16 = ConstQuotient<4, Gf16QuotientConfig>;

#[cfg(test)]
pub(crate) type ConstGf125 = ConstQuotient<3, Gf125QuotientConfig>;

#[cfg(test)]
pub(crate) type ConstGf81 = ConstQuotient<2, Gf81QuotientConfig>;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::field::extension::{
        convert_element, convert_into_const, Basis, CertificateBasis, ExtensionCertificate,
        FieldError, FieldExtension, FieldId, FieldIdentity, ModulusId,
    };
    use crate::field::irreducibility::prove_irreducible;
    use crate::field::{ConstField, FieldPoly};
    use crate::gfp::Fp;
    use crate::gfpn::{ExtConfig, QuadraticExt};

    const P62: u64 = 4611686018427387847;

    struct P62Config;

    impl<const R: usize> ConstQuotientConfig<R> for P62Config {
        type BaseField = Fp<P62>;
        const MODULUS: [Fp<P62>; R] = {
            let mut coefficients = [Fp::new(0); R];
            coefficients[0] = Fp::new(2);
            coefficients[1] = Fp::new(1);
            coefficients
        };
    }

    fn reduced_dot<F: ConstField>(a: &[F], b: &[F]) -> F {
        a.iter().zip(b).fold(F::zero(), |acc, (a, b)| acc + *a * *b)
    }

    fn assert_p62_chunk_boundaries<const R: usize>() {
        use crate::field::FieldVec;

        type Base = Fp<P62>;
        let kmax = Base::max_unreduced_additions() / R;
        assert!(kmax > 1);
        assert_eq!(
            ConstQuotient::<R, P62Config>::max_unreduced_additions(),
            kmax
        );
        let value = ConstQuotient::<R, P62Config>::new([Base::new(P62 - 1); R]);
        for len in [kmax - 1, kmax, kmax + 1] {
            let a = FieldVec::from(vec![value; len]);
            assert_eq!(a.dot(&a), reduced_dot(a.as_slice(), a.as_slice()));
        }
    }

    #[test]
    fn const_quotient_p62_chunk_boundaries() {
        assert_p62_chunk_boundaries::<2>();
        assert_p62_chunk_boundaries::<4>();
    }

    #[test]
    fn const_quotient_wide_preserves_raw_base_products() {
        fn check<const R: usize>() {
            let a = ConstQuotient::<R, P62Config>::new([Fp::new(P62 - 1); R]);
            let wide = a.mul_product_sum_wide(&a);
            let sum = wide.clone() + wide;
            let base_product = Fp::<P62>::new(P62 - 1).mul_product_sum_wide(&Fp::new(P62 - 1));
            for degree in 0..2 * R - 1 {
                let terms = (degree + 1).min(2 * R - 1 - degree).min(R);
                let coefficient = if degree < R {
                    sum.low[degree]
                } else {
                    sum.high[degree - R]
                };
                assert_eq!(coefficient, 2 * terms as u128 * base_product);
            }
            assert_eq!(sum.high[R - 1], 0);
        }
        check::<2>();
        check::<4>();
    }

    #[test]
    fn const_quotient_small_base_budget_uses_reduced_products() {
        use crate::field::FieldVec;

        // Fp<P62> permits 16 products, below relative degree 17. Only ring
        // operations are needed here; the modulus need not be irreducible.
        type F = ConstQuotient<17, P62Config>;
        assert!(Fp::<P62>::max_unreduced_additions() < 17);
        assert_eq!(F::max_unreduced_additions(), 1);
        let a = FieldVec::from(vec![F::new([Fp::new(P62 - 1); 17]); 3]);
        assert_eq!(a.dot(&a), reduced_dot(a.as_slice(), a.as_slice()));
    }

    fn assert_wide_pairings<const R: usize, C: ConstQuotientConfig<R>>(
        a: ConstQuotient<R, C>,
        b: ConstQuotient<R, C>,
    ) {
        type F<const R: usize, C> = ConstQuotient<R, C>;
        assert_eq!(F::<R, C>::reduce_wide(&a.to_wide()), a);
        let mut canonical = a.mul_to_wide(&b);
        let mut product_sum = a.mul_product_sum_wide(&b);
        let len = F::<R, C>::max_unreduced_additions().min(3);
        for _ in 1..len {
            canonical += a.mul_to_wide(&b);
            product_sum += a.mul_product_sum_wide(&b);
        }
        let expected = (0..len).fold(F::<R, C>::zero(), |acc, _| acc + a * b);
        assert_eq!(F::<R, C>::reduce_wide(&canonical), expected);
        assert_eq!(F::<R, C>::reduce_product_sum_wide(&product_sum), expected);
    }

    #[test]
    fn const_quotient_wide_canonical_and_product_sum_pairings() {
        assert_wide_pairings(ConstGf16::new([Fp::new(1); 4]), ConstGf16::indeterminate());
        assert_wide_pairings(
            ConstGf125::new([Fp::new(4), Fp::new(2), Fp::new(3)]),
            ConstGf125::new([Fp::new(1), Fp::new(4), Fp::new(2)]),
        );
        assert_wide_pairings(
            ConstGf81::new([Gf9::new(Fp::new(1), Fp::new(2)); 2]),
            ConstGf81::new([Gf9::new(Fp::new(2), Fp::new(1)); 2]),
        );
        assert_wide_pairings(
            ConstQuotient::<4, P62Config>::new([Fp::new(P62 - 1); 4]),
            ConstQuotient::<4, P62Config>::new([Fp::new(P62 - 2); 4]),
        );
        assert_wide_pairings(
            ConstQuotient::<17, P62Config>::new([Fp::new(P62 - 1); 17]),
            ConstQuotient::<17, P62Config>::new([Fp::new(P62 - 2); 17]),
        );
    }

    #[test]
    fn const_quotient_linear_algebra_matches_reduced_reference() {
        use crate::field::matrix::{gemm, FieldMatrix};
        use crate::field::sparse_matrix::SpFieldMatrix;
        use crate::field::FieldVec;

        type F = ConstQuotient<4, P62Config>;
        let value = |i: usize| {
            F::new(std::array::from_fn(|j| {
                Fp::new(P62 - 1 - ((i * 7 + j * 3) % 19) as u64)
            }))
        };
        let kmax = Fp::<P62>::max_unreduced_additions() / 4;
        for len in [0, 1, kmax - 1, kmax, kmax + 1, 2 * kmax + 1] {
            let x: FieldVec<F> = (0..len).map(value).collect();
            let a = FieldMatrix::from_rows(
                (0..3)
                    .map(|i| {
                        (0..len)
                            .map(|j| {
                                if (i + j) % 3 == 0 {
                                    F::zero()
                                } else {
                                    value(i + j + 1)
                                }
                            })
                            .collect()
                    })
                    .collect(),
            );
            let b = if len == 0 {
                FieldMatrix::new(0, 2, F::zero())
            } else {
                FieldMatrix::from_rows(
                    (0..len)
                        .map(|i| (0..2).map(|j| value(i + j + 5)).collect())
                        .collect(),
                )
            };
            let sparse = SpFieldMatrix::from_dense(&a);
            let expected_vec: FieldVec<F> = (0..3)
                .map(|i| (0..len).fold(F::zero(), |acc, j| acc + a[(i, j)] * x[j]))
                .collect();
            if len > 0 {
                assert_eq!(x.dot(&x), reduced_dot(x.as_slice(), x.as_slice()));
            }
            assert_eq!(a.matvec(&x), expected_vec);
            assert_eq!(sparse.matvec(&x), expected_vec);
            let expected_matrix = FieldMatrix::from_rows(
                (0..3)
                    .map(|i| {
                        (0..2)
                            .map(|j| (0..len).fold(F::zero(), |acc, k| acc + a[(i, k)] * b[(k, j)]))
                            .collect()
                    })
                    .collect(),
            );
            assert_eq!(sparse.matmat(&b), expected_matrix);
            assert_eq!(gemm(&a, &b), expected_matrix);
        }
    }

    /// The CSR hook against the default row loop, a term-by-term sum and
    /// `matvec`, over rows of the given weights, into a destination that holds
    /// other values.
    fn assert_sparse_rows_match_the_default_loop<const R: usize, C: ConstQuotientConfig<R>>(
        weights: &[usize],
        overridden: bool,
        value: impl Fn(usize) -> ConstQuotient<R, C>,
    ) {
        use crate::field::sparse_matrix::SpFieldMatrix;
        use crate::field::FieldVec;

        type F<const R: usize, C> = ConstQuotient<R, C>;
        let cols = weights.iter().copied().max().unwrap_or(0);
        let entries = weights.iter().enumerate().flat_map(|(r, &weight)| {
            let value = &value;
            (0..weight).map(move |c| (r, c, value(7 * r + c)))
        });
        let matrix = SpFieldMatrix::from_coo(weights.len(), cols, entries);
        let (row_ptr, col_idx, values) = matrix.as_raw_parts();
        assert!(row_ptr
            .windows(2)
            .map(|w| w[1] - w[0])
            .eq(weights.iter().copied()));
        let x: Vec<_> = (0..cols).map(|c| value(3 * c + 1)).collect();

        let zero = F::<R, C>::zero();
        let mut default = vec![zero; weights.len()];
        csr_matvec_into(
            (row_ptr, col_idx, values),
            &x,
            &zero,
            |v| v,
            |sum: &mut <F<R, C> as FiniteField>::Wide, a: &F<R, C>, b: &F<R, C>| {
                *sum += a.mul_product_sum_wide(b)
            },
            &mut default,
        );
        let reduced: Vec<_> = row_ptr
            .windows(2)
            .map(|w| reduced_dot(&values[w[0]..w[1]], &x[..w[1] - w[0]]))
            .collect();
        assert_eq!(default, reduced);

        let mut hooked = vec![value(0); weights.len()];
        let ran = F::<R, C>::try_simd_spmv(
            (row_ptr, col_idx, values),
            &x,
            &mut hooked,
            crate::reference::RowStrips::Serial,
        );
        assert_eq!(ran, overridden);
        if ran {
            assert_eq!(hooked, default);
        }
        assert_eq!(matrix.matvec(&FieldVec::from(x)).as_slice(), default);
    }

    fn assert_p62_sparse_rows<const R: usize>() {
        let kmax = ConstQuotient::<R, P62Config>::max_unreduced_additions();
        assert!(kmax > 1);
        let weights = [0, 1, kmax - 1, kmax, kmax + 1, 0, 2 * kmax, 3 * kmax + 1, 0];
        let largest = ConstQuotient::<R, P62Config>::new([Fp::new(P62 - 1); R]);
        assert_sparse_rows_match_the_default_loop(&weights, true, |_| largest);
        assert_sparse_rows_match_the_default_loop::<R, P62Config>(&weights, true, |i| {
            ConstQuotient::new(std::array::from_fn(|j| {
                Fp::new(P62 - 1 - ((i * 7 + j * 3) % 19) as u64)
            }))
        });
        assert_sparse_rows_match_the_default_loop(&[], true, |_| largest);
        assert_sparse_rows_match_the_default_loop(&[0, 0], true, |_| largest);
    }

    #[test]
    fn const_quotient_sparse_rows_cross_reduction_chunks() {
        assert_p62_sparse_rows::<2>();
        assert_p62_sparse_rows::<3>();
        assert_p62_sparse_rows::<4>();
    }

    #[test]
    fn const_quotient_sparse_rows_of_degree_one() {
        struct Linear;
        impl ConstQuotientConfig<1> for Linear {
            type BaseField = Fp<P62>;
            const MODULUS: [Fp<P62>; 1] = [Fp::new(2)];
        }
        let kmax = ConstQuotient::<1, Linear>::max_unreduced_additions();
        let value = |i: usize| ConstQuotient::<1, Linear>::new([Fp::new(P62 - 1 - i as u64)]);
        assert_sparse_rows_match_the_default_loop(&[0, 1, kmax, kmax + 1, 0], true, value);
        assert_sparse_rows_match_the_default_loop(&[], true, value);
    }

    #[test]
    fn const_quotient_sparse_rows_over_small_and_tower_bases() {
        let weights = [0, 1, 2, 65, 0];
        assert_sparse_rows_match_the_default_loop(&weights, true, |i| {
            ConstGf16::new(std::array::from_fn(|j| {
                Fp::new(((i % 15 + 1) >> j & 1) as u64)
            }))
        });
        assert_sparse_rows_match_the_default_loop(&weights, true, |i| {
            ConstGf125::new([Fp::new(4), Fp::new(i as u64), Fp::new(3 * i as u64 + 1)])
        });
        assert_sparse_rows_match_the_default_loop(&weights, true, |i| {
            ConstGf81::new([
                Gf9::new(Fp::new(1), Fp::new(i as u64)),
                Gf9::new(Fp::new(i as u64 + 1), Fp::new(2)),
            ])
        });
    }

    #[test]
    fn const_quotient_sparse_rows_decline_when_the_base_reduces_each_product() {
        assert!(Fp::<P62>::max_unreduced_additions() < 17);
        assert_sparse_rows_match_the_default_loop::<17, P62Config>(&[0, 1, 2, 9, 0], false, |i| {
            ConstQuotient::new(std::array::from_fn(|j| {
                Fp::new(P62 - 1 - ((i * 7 + j * 3) % 19) as u64)
            }))
        });
    }

    fn gf16_modulus() -> FieldPoly<Fp<2>> {
        FieldPoly::new(vec![
            Fp::new(1),
            Fp::new(1),
            Fp::new(0),
            Fp::new(0),
            Fp::new(1),
        ])
    }

    fn gf16() -> QuotientField<Fp<2>> {
        QuotientField::new(Fp::<2>::zero(), gf16_modulus()).unwrap()
    }

    /// Operands of one identity under distinct descriptors are read in place
    /// by the in-place operations, which agree with the
    /// value-returning operators.
    #[test]
    fn in_place_operations_agree_across_distinct_descriptors() {
        let (left, right) = (gf16(), gf16());
        let element = |field: &QuotientField<Fp<2>>, bits: [u64; 4]| {
            field.element(bits.map(Fp::new).to_vec()).unwrap()
        };
        let a = element(&left, [1, 0, 1, 1]);
        let b = element(&right, [0, 1, 1, 0]);
        let c = element(&right, [1, 1, 0, 1]);
        let mut scratch = element(&left, [0, 0, 0, 1]);

        let mut target = c.clone();
        target.mul_add_assign(&a, &b, &mut scratch);
        assert_eq!(target, c.clone() + a.clone() * b.clone());

        let mut sum = a.clone();
        sum += &c;
        assert_eq!(sum, a.clone() + c.clone());

        let mut copy = c.clone();
        copy.clone_from(&a);
        assert_eq!(copy, a);
    }

    #[test]
    fn mixed_descriptors_resolve_before_coefficient_arithmetic() {
        use crate::field::resources::{take_table_observations, ResourcePolicy, TableKind};
        use crate::gf2m::{Gf2mElement, Gf2mField};
        use ResourcePolicy::{Ordinary, Prepare, Prohibit};
        type Element = QuotientElement<QuotientElement<Gf2mElement>>;

        // y² + y + c over GF(16), then z² + z + d over that quotient.
        fn quadratic<F: FieldIdentity>(base: F, constants: &[F]) -> QuotientField<F> {
            constants
                .iter()
                .find_map(|c| {
                    let one = base.one_like();
                    let modulus = FieldPoly::new(vec![c.clone(), one.clone(), one]);
                    QuotientField::new(base.clone(), modulus).ok()
                })
                .expect("an irreducible Artin-Schreier quadratic exists")
        }
        fn field(policy: ResourcePolicy) -> QuotientField<QuotientElement<Gf2mElement>> {
            let base = Gf2mField::new(4, 0b10011).with_resources(policy);
            let constants: Vec<_> = (1..16).map(|v| base.element(v)).collect();
            let middle = quadratic(base.element(0), &constants);
            let constants = middle.elements().unwrap();
            quadratic(middle.indeterminate().zero_like(), &constants)
        }
        let policies = [Ordinary, Prepare, Prohibit];
        let fields = policies.map(field);
        let value = |i: usize, index| fields[i].element_at_canonical_index(index).unwrap();
        let uniform = |v: &Element, policy| {
            assert_eq!(v.resource_policy(), policy);
            for c in v.coefficients() {
                assert_eq!(c.resource_policy(), policy);
                assert!(c
                    .coefficients()
                    .iter()
                    .all(|c| c.resource_policy() == policy));
            }
        };
        let run = |policy, op: &dyn Fn() -> Element| {
            take_table_observations();
            let result = op();
            let reads = take_table_observations()[TableKind::BinaryLogs].local;
            assert!(policy == Prepare || reads == 0, "{policy:?}: {reads} reads");
            uniform(&result, policy);
            result
        };
        let (x, y, z) = (0x1a2b, 0x3c4d, 0x5e6f);
        let [sum, difference, product, quotient, fused] = {
            let [x, y, z] = [x, y, z].map(|v| value(0, v));
            [&x + &y, &x - &y, &x * &y, &x / &y, &z + &(&x * &y)]
        };
        assert_eq!(&quotient * &value(0, y), value(0, x));
        for (i, p) in policies.into_iter().enumerate() {
            for (j, q) in policies.into_iter().enumerate() {
                let (a, b) = (value(i, x), value(j, y));
                uniform(&a, p);
                assert_eq!(run(p.meet(q), &|| &a + &b), sum);
                assert_eq!(run(p.meet(q), &|| &a - &b), difference);
                assert_eq!(run(p.meet(q), &|| &a * &b), product);
                assert_eq!(run(p.meet(q), &|| &a / &b), quotient);
                let rebound = a.rebind_like(&b);
                uniform(&rebound, q);
                assert_eq!(rebound, a);
                assert!(rebound.coefficients.capacity() >= rebound.params.product_len());
                for (k, r) in policies.into_iter().enumerate() {
                    let result = run(p.meet(q).meet(r), &|| {
                        let mut target = value(k, z);
                        // A scratch value can come from any descriptor.
                        target.mul_add_assign(&a, &b, &mut value(1, z));
                        target
                    });
                    assert_eq!(result, fused);
                }
            }
        }

        // Equal policies keep the left descriptor.
        let left = value(0, x);
        let right = field(Ordinary).element_at_canonical_index(y).unwrap();
        assert!(Arc::ptr_eq(&(&left * &right).params, &left.params));
        assert!(Arc::ptr_eq(&(&right * &left).params, &right.params));

        // A foreign field is never relabelled, in either order.
        let [foreign, other] = [[1, 0, 1], [2, 1, 1]].map(|modulus| {
            let modulus = FieldPoly::new(modulus.map(Fp::<3>::new).to_vec());
            QuotientField::new(Fp::zero(), modulus)
                .unwrap()
                .indeterminate()
        });
        for (a, b) in [(&foreign, &other), (&other, &foreign)] {
            assert!(Arc::ptr_eq(&a.rebind_like(b).params, &a.params));
            assert!(std::panic::catch_unwind(|| a * b).is_err());
            assert!(std::panic::catch_unwind(|| a / b).is_err());
        }
    }

    #[test]
    fn validating_construction_rejects_reducible_modulus() {
        let reducible = FieldPoly::new(vec![
            Fp::<2>::new(1),
            Fp::<2>::new(0),
            Fp::<2>::new(0),
            Fp::<2>::new(0),
            Fp::<2>::new(1),
        ]);
        assert!(matches!(
            QuotientField::new(Fp::<2>::zero(), reducible),
            Err(FieldError::ReducibleModulus { .. })
        ));
    }

    #[test]
    fn validating_construction_rejects_degenerate_and_non_monic_moduli() {
        assert_eq!(
            QuotientField::new(Fp::<5>::zero(), FieldPoly::constant(Fp::<5>::new(1))),
            Err(FieldError::ModulusDegreeTooSmall { degree: 0 })
        );
        assert_eq!(
            QuotientField::new(
                Fp::<5>::zero(),
                FieldPoly::new(vec![Fp::<5>::new(1), Fp::<5>::new(2)])
            ),
            Err(FieldError::NonMonicModulus)
        );
    }

    #[test]
    fn certificate_construction_and_unchecked_reuse_round_trip() {
        let base = Fp::<2>::zero();
        let modulus = gf16_modulus();
        let irreducibility = prove_irreducible(&modulus, &base).unwrap();
        let decided = QuotientField::from_certificate(base, irreducibility).unwrap();
        assert_eq!(decided.certificate().basis(), CertificateBasis::Proved);

        let reused =
            QuotientField::from_certificate_unchecked(base, modulus, decided.certificate().clone())
                .unwrap();
        assert_eq!(reused, decided);
    }

    #[test]
    fn unchecked_reuse_rejects_a_certificate_for_another_modulus() {
        let decided = gf16();
        let other_modulus = FieldPoly::new(vec![
            Fp::<2>::new(1),
            Fp::<2>::new(0),
            Fp::<2>::new(0),
            Fp::<2>::new(1),
            Fp::<2>::new(1),
        ]);
        assert!(matches!(
            QuotientField::from_certificate_unchecked(
                Fp::<2>::zero(),
                other_modulus,
                decided.certificate().clone(),
            ),
            Err(FieldError::IdentityMismatch { .. })
        ));
    }

    struct Gf49Config;

    impl ExtConfig for Gf49Config {
        type BaseField = Fp<7>;
        const NON_RESIDUE: Fp<7> = Fp::<7>::new(3);
    }

    type Gf49 = QuadraticExt<Gf49Config>;

    #[test]
    fn arithmetic_and_identity_agree_with_quadratic_tower() {
        let base = Fp::<7>::zero();
        let modulus = FieldPoly::new(vec![Fp::new(4), Fp::new(0), Fp::new(1)]);
        let quotient = QuotientField::new(base, modulus).unwrap();
        let a = quotient.element(vec![Fp::new(2), Fp::new(5)]).unwrap();
        let b = quotient.element(vec![Fp::new(6), Fp::new(3)]).unwrap();
        let tower_a = Gf49::new(Fp::new(2), Fp::new(5));
        let tower_b = Gf49::new(Fp::new(6), Fp::new(3));

        assert_eq!(a.field_id(), tower_a.field_id());
        assert_eq!(
            (a.clone() + b.clone()).coefficients(),
            &[Fp::new(1), Fp::new(1)]
        );
        let product = a * b;
        let tower_product = tower_a * tower_b;
        assert_eq!(
            product.coefficients(),
            &[tower_product.c0(), tower_product.c1()]
        );
    }

    #[test]
    fn frobenius_has_absolute_and_relative_orders() {
        let field = gf16();
        let x = field.indeterminate();
        assert_eq!(x.frobenius(4), x);
        assert_eq!(field.relative_frobenius(&x, 4), x);
        assert_ne!(field.relative_frobenius(&x, 1), x);
    }

    #[test]
    fn embedding_membership_and_restriction_round_trip() {
        let field = gf16();
        for value in 0..2 {
            let base = Fp::<2>::new(value);
            let embedded = field.embed(&base);
            assert!(field.contains(&embedded));
            assert_eq!(field.restrict(&embedded), Ok(base));
        }
        let x = field.indeterminate();
        assert!(!field.contains(&x));
        assert_eq!(field.restrict(&x), Err(FieldError::NotInBase));
    }

    #[test]
    fn oversize_order_and_materialization_report_typed_error() {
        let base = Fp::<2>::zero();
        let degree = 128usize;
        let mut coefficients = vec![Fp::<2>::zero(); degree + 1];
        coefficients[0] = Fp::new(1);
        coefficients[1] = Fp::new(1);
        coefficients[degree] = Fp::new(1);
        let modulus = FieldPoly::new(coefficients);
        let base_id = base.field_id();
        let modulus_id = ModulusId::new(
            &base_id,
            modulus
                .iter()
                .map(|coefficient| coefficient.value())
                .collect(),
        )
        .unwrap();
        let ext_id = FieldId::quotient(base_id.clone(), modulus_id, Basis::Polynomial).unwrap();
        let certificate =
            ExtensionCertificate::from_parts(base_id, ext_id, CertificateBasis::Declared).unwrap();
        let field = QuotientField::from_certificate_unchecked(base, modulus, certificate).unwrap();
        let expected = FieldError::UnsupportedSize {
            degree,
            characteristic: 2,
        };

        assert_eq!(field.order(), Err(expected.clone()));
        assert_eq!(field.elements(), Err(expected));
    }

    #[test]
    fn usize_limited_materialization_reports_typed_error() {
        let base = Fp::<2>::zero();
        let degree = usize::BITS as usize;
        let mut coefficients = vec![Fp::<2>::zero(); degree + 1];
        coefficients[0] = Fp::new(1);
        coefficients[1] = Fp::new(1);
        coefficients[degree] = Fp::new(1);
        let modulus = FieldPoly::new(coefficients);
        let base_id = base.field_id();
        let modulus_id = ModulusId::new(
            &base_id,
            modulus
                .iter()
                .map(|coefficient| coefficient.value())
                .collect(),
        )
        .unwrap();
        let ext_id = FieldId::quotient(base_id.clone(), modulus_id, Basis::Polynomial).unwrap();
        let certificate =
            ExtensionCertificate::from_parts(base_id, ext_id, CertificateBasis::Declared).unwrap();
        let field = QuotientField::from_certificate_unchecked(base, modulus, certificate).unwrap();

        if usize::BITS < u128::BITS {
            assert!(field.order().is_ok(), "the order still fits u128");
        }
        assert_eq!(
            field.elements(),
            Err(FieldError::UnsupportedSize {
                degree,
                characteristic: 2,
            })
        );
    }

    #[test]
    fn identity_is_structural_across_instances_and_presentations() {
        let first = gf16();
        let second = gf16();
        let other_modulus = FieldPoly::new(vec![
            Fp::<2>::new(1),
            Fp::<2>::new(0),
            Fp::<2>::new(0),
            Fp::<2>::new(1),
            Fp::<2>::new(1),
        ]);
        let other = QuotientField::new(Fp::<2>::zero(), other_modulus).unwrap();
        let odd = QuotientField::new(
            Fp::<5>::zero(),
            FieldPoly::new(vec![Fp::new(1), Fp::new(1), Fp::new(0), Fp::new(1)]),
        )
        .unwrap();

        assert_eq!(first.ext_id(), second.ext_id());
        assert_ne!(first.ext_id(), other.ext_id());
        assert_ne!(first.ext_id(), odd.ext_id());

        let first_element = first.element(vec![Fp::new(1), Fp::new(1)]).unwrap();
        let second_element = second.element(vec![Fp::new(0), Fp::new(1)]).unwrap();
        assert_eq!(
            first_element.clone() + second_element,
            first.element(vec![Fp::new(1)]).unwrap()
        );
    }

    #[test]
    fn exact_division_preserves_the_last_nonzero_bezout_coefficient() {
        type Ring = ConstQuotient<4, ReducibleGf16QuotientConfig>;
        // x⁴ + 1 = x(x³ + 1) + (x + 1), and x + 1 divides x³ + 1.
        let value = Ring::new([1, 0, 0, 1].map(Fp::new));
        let coefficient = value.inv().unwrap();
        assert_eq!(coefficient, Ring::indeterminate());
        assert_eq!(value * coefficient, Ring::new([1, 1, 0, 0].map(Fp::new)));
    }

    #[test]
    fn const_validation_rejects_a_reducible_declaration() {
        assert!(matches!(
            ConstQuotient::<4, ReducibleGf16QuotientConfig>::extension(),
            Err(FieldError::ReducibleModulus { .. })
        ));
        assert!(matches!(
            ConstQuotient::<4, ReducibleGf16QuotientConfig>::runtime_field(),
            Err(FieldError::ReducibleModulus { .. })
        ));
    }

    #[test]
    fn const_unchecked_extension_trusts_a_valid_declaration() {
        let trusted = ConstGf16::extension_unchecked();
        let decided = ConstGf16::extension().unwrap();
        assert_eq!(trusted.certificate().basis(), CertificateBasis::Declared);
        assert_eq!(decided.certificate().basis(), CertificateBasis::Proved);
        assert_eq!(trusted.ext_id(), decided.ext_id());
        assert_eq!(trusted.relative_degree(), 4);

        let runtime = ConstGf16::runtime_field().unwrap();
        let element = ConstGf16::new([Fp::new(1), Fp::new(0), Fp::new(1), Fp::new(1)]);
        let transported = convert_element(&element, &runtime.ext_zero()).unwrap();
        assert_eq!(
            convert_element(&transported, &ConstGf16::zero()).unwrap(),
            element
        );
    }

    #[test]
    fn const_conversion_rejects_a_different_presentation() {
        let other = QuotientField::new(
            Fp::<2>::zero(),
            FieldPoly::new(vec![
                Fp::new(1),
                Fp::new(0),
                Fp::new(0),
                Fp::new(1),
                Fp::new(1),
            ]),
        )
        .unwrap();
        let element = ConstGf16::new([Fp::new(1), Fp::new(1), Fp::new(0), Fp::new(0)]);
        assert!(matches!(
            convert_element(&element, &other.ext_zero()),
            Err(FieldError::IdentityMismatch { .. })
        ));
        assert!(matches!(
            convert_into_const::<_, ConstGf16>(&other.indeterminate()),
            Err(FieldError::IdentityMismatch { .. })
        ));
    }

    #[test]
    fn const_quotient_modulus_and_indeterminate_match_the_declaration() {
        let runtime = ConstGf16::runtime_field().unwrap();
        assert_eq!(&ConstGf16::modulus(), runtime.modulus());
        assert_eq!(ConstGf16::modulus().degree(), Some(4));
        assert_eq!(
            ConstGf16::indeterminate().coefficients(),
            &[Fp::new(0), Fp::new(1), Fp::new(0), Fp::new(0)]
        );
        // x^4 = x + 1 in this quotient, which is the rewrite the reduction uses.
        assert_eq!(
            ConstGf16::indeterminate().pow(4),
            ConstGf16::new([Fp::new(1), Fp::new(1), Fp::new(0), Fp::new(0)])
        );
    }

    #[test]
    fn const_quotient_over_a_tower_base_embeds_and_restricts() {
        let extension = ConstGf81::extension().unwrap();
        assert_eq!(extension.base_degree(), 2);
        assert_eq!(extension.ext_degree(), 4);
        assert_eq!(extension.relative_degree(), 2);

        let base = Gf9::new(Fp::new(1), Fp::new(2));
        let embedded = extension.embed(&base);
        assert!(extension.contains(&embedded));
        assert_eq!(extension.restrict(&embedded), Ok(base));

        let y = ConstGf81::indeterminate();
        assert!(!extension.contains(&y));
        assert_eq!(extension.restrict(&y), Err(FieldError::NotInBase));
    }

    #[test]
    fn const_quotient_coordinates_round_trip_through_the_runtime_carrier() {
        let runtime = ConstGf125::runtime_field().unwrap();
        for element in runtime.elements().unwrap() {
            let mut coordinates = Vec::new();
            element.write_prime_coords(&mut coordinates);
            let rebuilt = ConstGf125::zero().from_prime_coords(&coordinates).unwrap();
            let mut rebuilt_coordinates = Vec::new();
            rebuilt.write_prime_coords(&mut rebuilt_coordinates);
            assert_eq!(coordinates, rebuilt_coordinates);
            assert_eq!(
                convert_element(&rebuilt, &runtime.ext_zero()).unwrap(),
                element
            );
        }
        assert_eq!(
            ConstGf125::zero().from_prime_coords(&[0, 0]),
            Err(FieldError::CoordinateCountMismatch {
                expected: 3,
                found: 2
            })
        );
    }

    /// Checks that `elements()` is indexed by the canonical index: the element
    /// at position `i` writes `field_id().degree()` prime coordinates, each
    /// below the characteristic, whose base-`p` value is `i`.
    fn assert_canonical_index_decodes<F: FieldIdentity>(field: &QuotientField<F>) {
        let order = field.order().expect("the field order is representable");
        let identity = field.ext_id().clone();
        let characteristic = u128::from(identity.characteristic());
        let elements = field.elements().expect("the field enumerates");
        assert_eq!(u128::try_from(elements.len()).unwrap(), order);

        let mut seen = std::collections::HashSet::new();
        for (index, element) in elements.iter().enumerate() {
            assert_eq!(element.field_id(), identity);
            let mut coordinates = Vec::new();
            element.write_prime_coords(&mut coordinates);
            assert_eq!(coordinates.len(), identity.degree());

            let mut value = 0u128;
            let mut place = 1u128;
            for coordinate in &coordinates {
                let coordinate = u128::from(*coordinate);
                assert!(coordinate < characteristic);
                value += coordinate * place;
                place *= characteristic;
            }
            assert_eq!(value, u128::try_from(index).unwrap());
            assert!(seen.insert(coordinates));
        }
        assert_eq!(seen.len(), elements.len());
    }

    #[test]
    fn canonical_index_decodes_to_its_prime_coordinates() {
        assert_canonical_index_decodes(&gf16());
        assert_canonical_index_decodes(&ConstGf125::runtime_field().unwrap());
        assert_canonical_index_decodes(&ConstGf81::runtime_field().unwrap());
    }
}

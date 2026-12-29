//! Prime-field coordinates of a finite-field presentation.

#[cfg(not(verify_lean))]
use super::panel_gemm::PanelCarrier;
use super::FieldId;

/// Storage geometry used by small-field packed products.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CoordinateLayout {
    /// One prime-field residue.
    Prime,
    /// Polynomial coefficients packed as bits, with native binary products.
    Binary,
    /// Coefficients in a tower or a runtime-sized quotient.
    Extension,
    /// A fixed-size quotient with one prime residue per coefficient.
    FixedPrimeQuotient,
}

/// A batch converter selected from the presentation's two sources of coordinates.
#[cfg(not(verify_lean))]
#[derive(Debug)]
pub enum ResolvedCoordinates<D, I> {
    /// The carrier and its coefficients supply conversions directly.
    Direct(D),
    /// A coefficient uses its guaranteed [`FieldIdentity`](super::FieldIdentity) conversions.
    FromIdentity(I),
}

/// Conversion between elements of one presentation and its prime-field digits.
///
/// The identity includes the defining moduli and bases. Digits are constant
/// coefficient first, with the innermost base varying fastest. Encoding and
/// decoding each take O(absolute degree) digit operations. A runtime carrier
/// can additionally compare presentation identities for distinct descriptors.
/// The workers of a split product share one converter.
pub trait PresentationCoordinates<F>: Sync {
    /// Selects the concrete converter for a batch. Both variants implement the
    /// same conversions. A quotient uses the second when its coefficient field
    /// supplies coordinates through [`FieldIdentity`](super::FieldIdentity).
    #[cfg(not(verify_lean))]
    fn resolve(
        self,
    ) -> ResolvedCoordinates<impl PresentationCoordinates<F>, impl PresentationCoordinates<F>>
    where
        Self: Sized,
    {
        ResolvedCoordinates::<Self, std::convert::Infallible>::Direct(self)
    }

    /// The field presentation to which the conversions apply.
    fn field_id(&self) -> FieldId;

    /// The absolute degree, equal to the number of digits per element.
    fn degree(&self) -> usize {
        self.field_id().degree()
    }

    /// The radix of the canonical digits.
    fn characteristic(&self) -> u64 {
        self.field_id().characteristic()
    }

    /// The coefficient storage used by this carrier, independent of host and tuning.
    fn layout(&self) -> CoordinateLayout {
        CoordinateLayout::Extension
    }

    /// Writes canonical digits and returns `None` for a foreign presentation.
    ///
    /// # Panics
    /// May panic if the destination length differs from the absolute degree.
    fn encode(&self, value: &F, digits: &mut [u64]) -> Option<()>;

    /// Encodes into native prime-field storage for a typed change of basis.
    /// The caller supplies the presentation's prime and room for all its digits
    /// in the scratch bound `D`.
    #[cfg(not(verify_lean))]
    fn encode_prime<const P: u64, const D: usize>(
        &self,
        value: &F,
        out: &mut [crate::gfp::Fp<P>],
    ) -> Option<()> {
        encode_canonical_prime::<F, P, D>(self, value, out)
    }

    /// Decodes native prime-field coefficients with the same shape as `decode`.
    #[cfg(not(verify_lean))]
    fn decode_prime<const P: u64>(&self, value: &mut F, digits: &[crate::gfp::Fp<P>]) {
        self.decode_residues(value, |i| digits[i].value());
    }

    /// Sets an element of this presentation from its canonical digits.
    ///
    /// `value` must already be an element of this codec's presentation, for
    /// example a clone of its witness: decoding writes only the coefficients
    /// and keeps `value`'s field parameters. A destination of another
    /// presentation is caller error with an unspecified result.
    ///
    /// # Panics
    /// May panic if the slice length differs from the absolute degree or a digit
    /// exceeds the canonical range.
    fn decode(&self, value: &mut F, digits: &[u64]) {
        assert_eq!(digits.len(), self.degree());
        self.decode_residues(value, |i| digits[i]);
    }

    /// Sets an element of this presentation from coefficient sums, reducing
    /// each supplied residue modulo the characteristic. Propagates panics from
    /// the digit source. `value` must already be an element of this
    /// presentation, as for [`decode`](Self::decode).
    fn decode_residues(&self, value: &mut F, digit: impl Fn(usize) -> u64);

    /// The order when every canonical base-`p` index fits in a `u16`.
    fn small_order(&self) -> Option<u32> {
        let q = u32::try_from(self.characteristic())
            .ok()?
            .checked_pow(self.degree().try_into().ok()?)?;
        (q <= 1 << 16).then_some(q)
    }

    /// Encodes the canonical base-`p` index, or declines a foreign element.
    /// The caller checks [`small_order`](Self::small_order) once before the loop.
    ///
    /// # Panics
    /// May panic or produce an unspecified index when the order exceeds 2¹⁶.
    fn encode_u16_unchecked(&self, value: &F) -> Option<u16> {
        index_from_digits(self, value)
    }

    /// [`encode_u16_unchecked`](Self::encode_u16_unchecked) for a value that
    /// the caller knows to belong to this presentation, normally because it
    /// shares the handle of a value that encoded.
    ///
    /// # Panics
    /// May panic or produce an unspecified index for a foreign value or when
    /// the order exceeds 2¹⁶.
    #[doc(hidden)]
    #[inline]
    fn encode_u16_same_field_unchecked(&self, value: &F) -> u16 {
        self.encode_u16_unchecked(value)
            .expect("the value belongs to this presentation")
    }

    /// Writes the canonical digits of a value known to belong to this presentation.
    ///
    /// # Panics
    /// May panic or produce unspecified digits for a foreign value or if the
    /// destination length differs from the absolute degree.
    #[doc(hidden)]
    #[inline]
    fn encode_same_field_unchecked(&self, value: &F, digits: &mut [u64]) {
        self.encode(value, digits)
            .expect("the value belongs to this presentation");
    }

    /// The storage of the packed powers of a runtime presentation, normally in
    /// the parameters its elements share. The table then lives as long as the
    /// slot. A presentation fixed by its type needs none, since the process
    /// retains one table per such presentation. A runtime carrier, one whose
    /// [`zero_hint`](super::FiniteField::zero_hint) is `None`, that supplies
    /// no slot rebuilds the table for each operation that uses it.
    #[doc(hidden)]
    fn packed_powers_slot(&self) -> Option<&super::resources::PackedPowersSlot> {
        None
    }

    /// Whether this carrier uses packed powers for an admitted small product.
    fn admits_packed_powers(&self) -> bool {
        matches!(
            self.layout(),
            CoordinateLayout::Extension | CoordinateLayout::FixedPrimeQuotient
        ) && self.degree() >= 2
            && self.small_order().is_some()
    }
}

#[cfg(not(verify_lean))]
fn encode_canonical_prime<F, const P: u64, const D: usize>(
    codec: &(impl PresentationCoordinates<F> + ?Sized),
    value: &F,
    out: &mut [crate::gfp::Fp<P>],
) -> Option<()> {
    let mut raw = [0; D];
    let raw = &mut raw[..out.len()];
    codec.encode(value, raw)?;
    for (c, &digit) in out.iter_mut().zip(raw.iter()) {
        *c = crate::gfp::Fp::new(digit);
    }
    Some(())
}

fn index_from_digits<F>(
    codec: &(impl PresentationCoordinates<F> + ?Sized),
    value: &F,
) -> Option<u16> {
    let mut buffer = [0; 16];
    let digits = &mut buffer[..codec.degree()];
    codec.encode(value, digits)?;
    let p = codec.characteristic() as u32;
    Some(
        digits
            .iter()
            .rev()
            .fold(0, |acc, &digit| acc * p + digit as u32) as u16,
    )
}

// The declining default has no inhabited codec.
impl<F> PresentationCoordinates<F> for std::convert::Infallible {
    fn field_id(&self) -> FieldId {
        match *self {}
    }
    fn encode(&self, _: &F, _: &mut [u64]) -> Option<()> {
        match *self {}
    }
    fn decode_residues(&self, _: &mut F, _: impl Fn(usize) -> u64) {
        match *self {}
    }
}

#[cfg(not(verify_lean))]
pub(crate) trait ExtensionIdentity<F: PanelCarrier>: Sync {
    fn field_id(&self, witness: &F, base: &impl PresentationCoordinates<F::Base>) -> FieldId;

    /// See [`PresentationCoordinates::packed_powers_slot`].
    fn packed_powers_slot<'a>(
        &self,
        _witness: &'a F,
    ) -> Option<&'a super::resources::PackedPowersSlot> {
        None
    }
}

#[cfg(not(verify_lean))]
impl<F: PanelCarrier, I: Fn(&F) -> FieldId + Sync> ExtensionIdentity<F> for I {
    fn field_id(&self, witness: &F, _: &impl PresentationCoordinates<F::Base>) -> FieldId {
        self(witness)
    }
}

#[cfg(not(verify_lean))]
pub(crate) struct BinomialIdentity<B>(pub(crate) B);

#[cfg(not(verify_lean))]
impl<F: PanelCarrier> ExtensionIdentity<F> for BinomialIdentity<F::Base>
where
    F::Base: super::ConstField,
{
    #[inline(never)]
    fn field_id(&self, witness: &F, base: &impl PresentationCoordinates<F::Base>) -> FieldId {
        super::extension::binomial_presentation(base, self.0, witness.relative_degree())
    }
}

/// Composition in the coefficient order shared by all polynomial carriers.
#[cfg(not(verify_lean))]
struct ExtensionCoordinates<'a, F, B, I, M, T> {
    base: B,
    // Used only when the complete index fits u16.
    base_radix: u32,
    geometry: ExtensionGeometry<'a, F, I, M, T>,
}

#[cfg(not(verify_lean))]
struct ExtensionGeometry<'a, F, I, M, T> {
    witness: &'a F,
    identity: I,
    coefficient_mut: M,
    compatible: T,
    layout: CoordinateLayout,
}

#[cfg(not(verify_lean))]
impl<'a, F: PanelCarrier, I, M, T> ExtensionGeometry<'a, F, I, M, T> {
    fn over<B: PresentationCoordinates<F::Base>>(
        self,
        base: B,
    ) -> ExtensionCoordinates<'a, F, B, I, M, T> {
        ExtensionCoordinates {
            base_radix: base.small_order().unwrap_or_default(),
            base,
            geometry: self,
        }
    }
}

#[cfg(not(verify_lean))]
impl<F, B, I, M, T> PresentationCoordinates<F> for ExtensionCoordinates<'_, F, B, I, M, T>
where
    F: PanelCarrier,
    B: PresentationCoordinates<F::Base>,
    I: ExtensionIdentity<F>,
    M: Fn(&mut F, usize) -> &mut F::Base + Sync,
    T: Fn(&F, &F) -> bool + Sync,
{
    fn resolve(
        self,
    ) -> ResolvedCoordinates<impl PresentationCoordinates<F>, impl PresentationCoordinates<F>> {
        match self.base.resolve() {
            ResolvedCoordinates::Direct(base) => {
                ResolvedCoordinates::Direct(self.geometry.over(base))
            }
            ResolvedCoordinates::FromIdentity(base) => {
                ResolvedCoordinates::FromIdentity(self.geometry.over(base))
            }
        }
    }

    fn field_id(&self) -> FieldId {
        self.geometry
            .identity
            .field_id(self.geometry.witness, &self.base)
    }
    fn degree(&self) -> usize {
        self.geometry.witness.extension_degree()
    }
    fn characteristic(&self) -> u64 {
        self.base.characteristic()
    }
    fn layout(&self) -> CoordinateLayout {
        self.geometry.layout
    }
    fn packed_powers_slot(&self) -> Option<&super::resources::PackedPowersSlot> {
        self.geometry
            .identity
            .packed_powers_slot(self.geometry.witness)
    }

    fn encode(&self, value: &F, digits: &mut [u64]) -> Option<()> {
        if !(self.geometry.compatible)(self.geometry.witness, value) {
            return None;
        }
        assert_eq!(digits.len(), self.degree());
        for (i, chunk) in digits.chunks_exact_mut(self.base.degree()).enumerate() {
            self.base.encode(value.coefficient(i), chunk)?;
        }
        Some(())
    }

    #[inline]
    fn encode_prime<const P: u64, const D: usize>(
        &self,
        value: &F,
        out: &mut [crate::gfp::Fp<P>],
    ) -> Option<()> {
        if !(self.geometry.compatible)(self.geometry.witness, value) {
            return None;
        }
        for (i, chunk) in out.chunks_exact_mut(self.base.degree()).enumerate() {
            self.base
                .encode_prime::<P, D>(value.coefficient(i), chunk)?;
        }
        Some(())
    }

    #[inline]
    fn decode_prime<const P: u64>(&self, value: &mut F, digits: &[crate::gfp::Fp<P>]) {
        for (i, chunk) in digits.chunks_exact(self.base.degree()).enumerate() {
            self.base
                .decode_prime((self.geometry.coefficient_mut)(value, i), chunk);
        }
    }

    #[inline]
    fn encode_u16_unchecked(&self, value: &F) -> Option<u16> {
        if !(self.geometry.compatible)(self.geometry.witness, value) {
            return None;
        }
        let mut code = 0;
        for i in (0..value.relative_degree()).rev() {
            code = code * self.base_radix
                + u32::from(self.base.encode_u16_unchecked(value.coefficient(i))?);
        }
        Some(code as u16)
    }

    #[inline]
    fn encode_u16_same_field_unchecked(&self, value: &F) -> u16 {
        (0..value.relative_degree()).rev().fold(0, |code, i| {
            let digit = self
                .base
                .encode_u16_same_field_unchecked(value.coefficient(i));
            code * self.base_radix + u32::from(digit)
        }) as u16
    }

    // Let packers consume the digits in registers. Wider loads from a buffer
    // of scalar stores can stall until the stores retire.
    #[inline(always)]
    fn encode_same_field_unchecked(&self, value: &F, digits: &mut [u64]) {
        assert_eq!(digits.len(), self.degree());
        for (i, chunk) in digits.chunks_exact_mut(self.base.degree()).enumerate() {
            self.base
                .encode_same_field_unchecked(value.coefficient(i), chunk);
        }
    }

    #[inline]
    fn decode(&self, value: &mut F, digits: &[u64]) {
        assert_eq!(digits.len(), self.degree());
        for (i, chunk) in digits.chunks_exact(self.base.degree()).enumerate() {
            self.base
                .decode((self.geometry.coefficient_mut)(value, i), chunk);
        }
    }

    #[inline]
    fn decode_residues(&self, value: &mut F, digit: impl Fn(usize) -> u64) {
        let width = self.base.degree();
        for i in 0..value.relative_degree() {
            self.base
                .decode_residues((self.geometry.coefficient_mut)(value, i), |j| {
                    digit(i * width + j)
                });
        }
    }
}

#[cfg(not(verify_lean))]
pub(crate) fn extension<'a, F, B, I, M, T>(
    witness: &'a F,
    base: B,
    identity: I,
    coefficient_mut: M,
    compatible: T,
    layout: CoordinateLayout,
) -> impl PresentationCoordinates<F> + 'a
where
    F: PanelCarrier,
    B: PresentationCoordinates<F::Base> + 'a,
    I: ExtensionIdentity<F> + 'a,
    M: Fn(&mut F, usize) -> &mut F::Base + Sync + 'a,
    T: Fn(&F, &F) -> bool + Sync + 'a,
{
    ExtensionGeometry {
        witness,
        identity,
        coefficient_mut,
        compatible,
        layout,
    }
    .over(base)
}

/// A quotient's FieldIdentity bound supplies coordinates even for an external
/// coefficient type that keeps the FiniteField default.
#[cfg(not(verify_lean))]
pub(crate) fn quotient_base<F: super::FieldIdentity>(
    witness: &F,
) -> impl PresentationCoordinates<F> + '_ {
    KnownBase {
        witness,
        direct: witness.presentation_coordinates(),
    }
}

#[cfg(not(verify_lean))]
struct KnownBase<'a, F, C> {
    witness: &'a F,
    direct: Option<C>,
}

#[cfg(not(verify_lean))]
impl<F: super::FieldIdentity, C: PresentationCoordinates<F>> PresentationCoordinates<F>
    for KnownBase<'_, F, C>
{
    fn resolve(
        self,
    ) -> ResolvedCoordinates<impl PresentationCoordinates<F>, impl PresentationCoordinates<F>> {
        if let Some(codec) = self.direct {
            if let ResolvedCoordinates::Direct(direct) = codec.resolve() {
                return ResolvedCoordinates::Direct(direct);
            }
        }
        ResolvedCoordinates::FromIdentity(KnownBase {
            witness: self.witness,
            direct: None::<std::convert::Infallible>,
        })
    }

    fn field_id(&self) -> FieldId {
        self.witness.field_id()
    }
    fn degree(&self) -> usize {
        self.witness.extension_degree()
    }
    fn characteristic(&self) -> u64 {
        self.witness.characteristic()
    }
    fn layout(&self) -> CoordinateLayout {
        self.direct
            .as_ref()
            .map_or(CoordinateLayout::Extension, PresentationCoordinates::layout)
    }
    fn encode(&self, value: &F, digits: &mut [u64]) -> Option<()> {
        if let Some(codec) = &self.direct {
            return codec.encode(value, digits);
        }
        if !F::has_field_id_hint() && value.field_id() != self.witness.field_id() {
            return None;
        }
        write_identity_digits(value, digits);
        Some(())
    }
    #[inline]
    fn encode_prime<const P: u64, const D: usize>(
        &self,
        value: &F,
        out: &mut [crate::gfp::Fp<P>],
    ) -> Option<()> {
        if let Some(codec) = &self.direct {
            codec.encode_prime::<P, D>(value, out)
        } else {
            encode_canonical_prime::<F, P, D>(self, value, out)
        }
    }
    #[inline]
    fn decode_prime<const P: u64>(&self, value: &mut F, digits: &[crate::gfp::Fp<P>]) {
        if let Some(codec) = &self.direct {
            codec.decode_prime(value, digits);
        } else {
            self.decode_residues(value, |i| digits[i].value());
        }
    }
    fn encode_u16_unchecked(&self, value: &F) -> Option<u16> {
        if let Some(codec) = &self.direct {
            return codec.encode_u16_unchecked(value);
        }
        index_from_digits(self, value)
    }
    fn encode_u16_same_field_unchecked(&self, value: &F) -> u16 {
        if let Some(codec) = &self.direct {
            return codec.encode_u16_same_field_unchecked(value);
        }
        index_from_digits(self, value).expect("the value belongs to this presentation")
    }
    fn encode_same_field_unchecked(&self, value: &F, digits: &mut [u64]) {
        if let Some(codec) = &self.direct {
            return codec.encode_same_field_unchecked(value, digits);
        }
        write_identity_digits(value, digits);
    }
    fn decode(&self, value: &mut F, digits: &[u64]) {
        if let Some(codec) = &self.direct {
            codec.decode(value, digits);
        } else {
            *value = self
                .witness
                .from_prime_coords(digits)
                .expect("canonical coordinates");
        }
    }
    fn decode_residues(&self, value: &mut F, digit: impl Fn(usize) -> u64) {
        if let Some(codec) = &self.direct {
            return codec.decode_residues(value, digit);
        }
        let digits: Vec<_> = (0..self.degree())
            .map(|i| digit(i) % self.characteristic())
            .collect();
        *value = self
            .witness
            .from_prime_coords(&digits)
            .expect("reduced coordinates");
    }
}

fn write_identity_digits<F: super::FieldIdentity>(value: &F, digits: &mut [u64]) {
    let mut buffer = Vec::with_capacity(digits.len());
    value.write_prime_coords(&mut buffer);
    digits.copy_from_slice(&buffer);
}

pub(crate) struct BinaryCoordinates<'a, F, C, E> {
    pub witness: &'a F,
    pub compatible: C,
    pub index: E,
}

impl<F, C, E> PresentationCoordinates<F> for BinaryCoordinates<'_, F, C, E>
where
    F: super::FieldIdentity,
    C: Fn(&F, &F) -> bool + Sync,
    E: Fn(&F) -> u16 + Sync,
{
    fn field_id(&self) -> FieldId {
        self.witness.field_id()
    }
    fn degree(&self) -> usize {
        self.witness.extension_degree()
    }
    fn characteristic(&self) -> u64 {
        2
    }
    fn layout(&self) -> CoordinateLayout {
        CoordinateLayout::Binary
    }
    fn encode(&self, value: &F, digits: &mut [u64]) -> Option<()> {
        if !(self.compatible)(self.witness, value) {
            return None;
        }
        write_identity_digits(value, digits);
        Some(())
    }
    fn decode_residues(&self, value: &mut F, digit: impl Fn(usize) -> u64) {
        let bits: Vec<_> = (0..self.degree()).map(|i| digit(i) & 1).collect();
        self.decode(value, &bits);
    }
    fn decode(&self, value: &mut F, digits: &[u64]) {
        *value = self
            .witness
            .from_prime_coords(digits)
            .expect("canonical binary coordinates");
    }
    fn encode_u16_unchecked(&self, value: &F) -> Option<u16> {
        (self.compatible)(self.witness, value).then(|| (self.index)(value))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::field::{ConstField, FiniteField};
    use crate::gfp::Fp;
    use crate::gfpn::quotient::Gf9;

    #[test]
    fn quotient_base_with_only_identity_round_trips_its_indices() {
        let witness = Gf9::one();
        let base = KnownBase {
            witness: &witness,
            direct: None::<std::convert::Infallible>,
        };
        let ResolvedCoordinates::FromIdentity(codec) = base.resolve() else {
            panic!("declining coefficient codec must select the identity conversion")
        };
        for index in 0..9 {
            let digits = [index % 3, index / 3];
            let mut element = witness.zero_like();
            codec.decode(&mut element, &digits);
            assert_eq!(element, Gf9::new(Fp::new(digits[0]), Fp::new(digits[1])));
            assert_eq!(codec.encode_u16_unchecked(&element), Some(index as u16));
        }
    }
}

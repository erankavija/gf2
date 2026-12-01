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

/// Conversion between elements of one presentation and its prime-field digits.
///
/// The identity includes the defining moduli and bases. Digits are constant
/// coefficient first, with the innermost base varying fastest. Encoding and
/// decoding each take O(absolute degree) digit operations. A runtime carrier
/// can additionally compare presentation identities for distinct descriptors.
pub trait PresentationCoordinates<F> {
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

    /// Sets an element of this presentation from its canonical digits.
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
    /// the digit source.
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

    /// Whether this carrier uses packed powers for an admitted small product.
    fn admits_packed_powers(&self) -> bool {
        matches!(
            self.layout(),
            CoordinateLayout::Extension | CoordinateLayout::FixedPrimeQuotient
        ) && self.degree() >= 2
            && self.small_order().is_some()
    }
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

/// Composition in the coefficient order shared by all polynomial carriers.
#[cfg(not(verify_lean))]
struct ExtensionCoordinates<'a, F, B, I, M, T> {
    witness: &'a F,
    base: B,
    identity: I,
    coefficient_mut: M,
    compatible: T,
    // Used only when the complete index fits u16.
    base_radix: u32,
    layout: CoordinateLayout,
}

#[cfg(not(verify_lean))]
impl<F, B, I, M, T> PresentationCoordinates<F> for ExtensionCoordinates<'_, F, B, I, M, T>
where
    F: PanelCarrier,
    B: PresentationCoordinates<F::Base>,
    I: Fn(&B) -> FieldId,
    M: Fn(&mut F, usize) -> &mut F::Base,
    T: Fn(&F, &F) -> bool,
{
    fn field_id(&self) -> FieldId {
        (self.identity)(&self.base)
    }
    fn degree(&self) -> usize {
        self.witness.extension_degree()
    }
    fn characteristic(&self) -> u64 {
        self.base.characteristic()
    }
    fn layout(&self) -> CoordinateLayout {
        self.layout
    }

    fn encode(&self, value: &F, digits: &mut [u64]) -> Option<()> {
        if !(self.compatible)(self.witness, value) {
            return None;
        }
        assert_eq!(digits.len(), self.degree());
        for (i, chunk) in digits.chunks_exact_mut(self.base.degree()).enumerate() {
            self.base.encode(value.coefficient(i), chunk)?;
        }
        Some(())
    }

    #[inline]
    fn encode_u16_unchecked(&self, value: &F) -> Option<u16> {
        if !(self.compatible)(self.witness, value) {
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
    fn decode(&self, value: &mut F, digits: &[u64]) {
        assert_eq!(digits.len(), self.degree());
        for (i, chunk) in digits.chunks_exact(self.base.degree()).enumerate() {
            self.base.decode((self.coefficient_mut)(value, i), chunk);
        }
    }

    #[inline]
    fn decode_residues(&self, value: &mut F, digit: impl Fn(usize) -> u64) {
        let width = self.base.degree();
        for i in 0..value.relative_degree() {
            self.base
                .decode_residues((self.coefficient_mut)(value, i), |j| digit(i * width + j));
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
    I: Fn(&B) -> FieldId + 'a,
    M: Fn(&mut F, usize) -> &mut F::Base + 'a,
    T: Fn(&F, &F) -> bool + 'a,
{
    ExtensionCoordinates {
        base_radix: base.small_order().unwrap_or_default(),
        witness,
        base,
        identity,
        coefficient_mut,
        compatible,
        layout,
    }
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
    fn encode_u16_unchecked(&self, value: &F) -> Option<u16> {
        if let Some(codec) = &self.direct {
            return codec.encode_u16_unchecked(value);
        }
        index_from_digits(self, value)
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

impl<F: super::FieldIdentity, C: Fn(&F, &F) -> bool, E: Fn(&F) -> u16> PresentationCoordinates<F>
    for BinaryCoordinates<'_, F, C, E>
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

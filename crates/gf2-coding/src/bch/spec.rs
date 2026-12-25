//! The BCH construction model: a [`BchSpec`] carries the independent inputs of
//! a code, and [`BchCode::construct`] derives the generator, the dimension $k$,
//! the defining set, the distance bound and the correction radius from them.
//!
//! # Coordinate convention
//!
//! Coordinate $i$ of a codeword is the coefficient of $x^i$, so a codeword is
//! the coefficient vector of a multiple of $g$ modulo $x^n - 1$ in ascending
//! degree order. A systematic user layout is a separate coordinate map applied
//! above this convention; it never changes the polynomial the construction
//! derives.

use core::marker::PhantomData;
use core::num::NonZeroU64;
use std::sync::Arc;

use gf2_core::field::extension::{
    canonical_generator, cyclotomic_closure, element_of_exact_order, minimal_polynomial,
    BinaryPrimeExt, CosetPartition, FieldError, FieldExtension, FieldId, FieldIdentity,
};
use gf2_core::field::matrix::FieldMatrix;
use gf2_core::field::modulus_select::SelectExtension;
use gf2_core::field::{ConstField, FieldPoly, FieldVec, FiniteField, FiniteFieldExt};
use gf2_core::{gcd_u64, BitMatrix, BitVec};

use crate::bch::encode::BchEncodePreparation;
use crate::bch::error::BchError;
use crate::error::CodeError;
use crate::traits::block::{BlockCode, SymbolMatrix, SymbolSequence};
use crate::CodeFingerprint;

/// A nonzero caller-supplied cyclic-code length.
///
/// The underlying `u64` participates in modular and multiplicative-order
/// arithmetic, which is the width the core order helpers use. Conversion to an
/// in-memory dimension happens once, during construction.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(transparent)]
pub struct BchLength(NonZeroU64);

impl BchLength {
    /// Returns the length as a `u64`.
    pub const fn get(self) -> u64 {
        self.0.get()
    }
}

impl TryFrom<u64> for BchLength {
    type Error = BchError;

    /// Converts a raw length.
    ///
    /// # Errors
    ///
    /// Returns [`BchError::InvalidLength`] when `value` is zero, because no
    /// cyclic code has length zero.
    fn try_from(value: u64) -> Result<Self, Self::Error> {
        NonZeroU64::new(value)
            .map(Self)
            .ok_or(BchError::InvalidLength { length: value })
    }
}

/// A nonzero requested classical BCH bound $\delta$.
///
/// A spec requests $\delta$ consecutive roots starting at its first root
/// exponent, which contributes $\delta - 1$ seeds. The value $\delta = 1$
/// therefore requests no roots and denotes the full-space code.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(transparent)]
pub struct DesignedDistance(NonZeroU64);

impl DesignedDistance {
    /// Returns the designed distance as a `u64`.
    pub const fn get(self) -> u64 {
        self.0.get()
    }
}

impl TryFrom<u64> for DesignedDistance {
    type Error = BchError;

    /// Converts a raw designed distance.
    ///
    /// # Errors
    ///
    /// Returns [`BchError::InvalidDesignedDistance`] when `value` is zero. The
    /// contextual upper bound $\delta \le n + 1$ depends on the construction's
    /// length and is decided by [`BchCode::construct`].
    fn try_from(value: u64) -> Result<Self, Self::Error> {
        NonZeroU64::new(value)
            .map(Self)
            .ok_or(BchError::InvalidDesignedDistance {
                designed_distance: value,
            })
    }
}

/// An exponent of the selected order-$n$ root, naming the element $\beta^i$.
///
/// The type cannot validate its contextual upper bound alone. Construction
/// requires $0 \le i < n$ for a first-root parameter; seed-set parameters
/// interpret the exponent modulo $n$ instead.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(transparent)]
pub struct RootExponent(u64);

impl RootExponent {
    /// Returns the exponent as a `u64`.
    pub const fn get(self) -> u64 {
        self.0
    }
}

impl From<u64> for RootExponent {
    /// Names the exponent without deciding its range, which only a
    /// construction's length can settle.
    fn from(value: u64) -> Self {
        Self(value)
    }
}

/// How a construction obtains the element whose exact order is the length.
#[derive(Clone, PartialEq, Eq)]
pub enum RootSelection<E> {
    /// Derive the reproducible element of exact multiplicative order $n$.
    Canonical,
    /// Validate this supplied element as an element of the splitting field
    /// with exact multiplicative order $n$.
    Explicit(E),
}

// An extension element can carry its field's tables, so only the field it
// belongs to is printed.
impl<E: FieldIdentity> std::fmt::Debug for RootSelection<E> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Canonical => f.write_str("Canonical"),
            Self::Explicit(root) => f
                .debug_struct("Explicit")
                .field("field_id", &root.field_id())
                .finish_non_exhaustive(),
        }
    }
}

/// Independent inputs for one BCH construction over `X::Base`.
///
/// No variant accepts a dimension, a correction radius, a closed defining set,
/// a generator beside its roots, a length beside a primitive splitting field,
/// or a field order beside the extension witness. Each of those is dependent
/// and has exactly one derivation inside [`BchCode::construct`].
///
/// The primitive variants derive their length as $|E^{*}|$ and their root as
/// the canonical element of that exact order, so neither is an input.
#[derive(Clone, PartialEq, Eq)]
pub enum BchSpec<X>
where
    X: FieldExtension,
{
    /// Primitive narrow-sense BCH code.
    ///
    /// The length is $|E^{*}|$, the root is the canonical element of that
    /// exact order, and the first root exponent is the residue of one modulo
    /// the derived length.
    PrimitiveNarrowSense {
        /// Witness relating the code-symbol field to the splitting field.
        extension: X,
        /// Requested classical BCH bound $\delta$.
        designed_distance: DesignedDistance,
    },

    /// Primitive BCH code with a caller-selected first consecutive root.
    ///
    /// The length and root are derived as in
    /// [`PrimitiveNarrowSense`](Self::PrimitiveNarrowSense); only the start of
    /// the consecutive run differs.
    PrimitiveFirstRoot {
        /// Witness relating the code-symbol field to the splitting field.
        extension: X,
        /// Exponent $b$ of the first requested consecutive root.
        first_root: RootExponent,
        /// Requested classical BCH bound $\delta$.
        designed_distance: DesignedDistance,
    },

    /// Consecutive roots at a proper non-primitive length.
    ///
    /// The length is an independent input: it is a proper divisor of
    /// $|E^{*}|$ coprime to the characteristic, so the code is cyclic of that
    /// shorter length inside the same splitting field. A primitive length
    /// belongs to the two primitive variants, which derive it instead of
    /// accepting it, so this variant rejects $n = |E^{*}|$ with
    /// [`BchError::LengthNotProperlyNonPrimitive`].
    ///
    /// [`RootSelection`] chooses between the derived canonical element of
    /// exact order $n$ and a caller-supplied $n$-th root of unity. Supplying
    /// the canonical element explicitly constructs the same code as deriving
    /// it.
    NonPrimitiveConsecutive {
        /// Witness relating the code-symbol field to the splitting field.
        extension: X,
        /// Code length, a proper divisor of the splitting field's unit group.
        length: BchLength,
        /// Canonical or explicitly validated order-`length` root.
        root: RootSelection<X::Ext>,
        /// Exponent $b$ of the first requested consecutive root.
        first_root: RootExponent,
        /// Requested classical BCH bound $\delta$.
        designed_distance: DesignedDistance,
    },

    /// BCH code from an arbitrary root seed set.
    ///
    /// The seeds need not be closed under multiplication by the base-field
    /// order: [`BchCode::construct`] derives that cyclotomic closure before
    /// deriving the generator. Each exponent is interpreted modulo `length`,
    /// so duplicate and out-of-range representatives have no special effect.
    /// The selected root may be derived canonically or supplied explicitly
    /// through [`RootSelection`].
    RootSeeds {
        /// Witness relating the code-symbol field to the splitting field.
        extension: X,
        /// Code length, which must divide the splitting field's unit group.
        length: BchLength,
        /// Canonical or explicitly validated order-`length` root.
        root: RootSelection<X::Ext>,
        /// Seed exponents; construction derives and stores their closed set.
        seeds: Box<[RootExponent]>,
    },

    /// BCH code from an explicitly supplied generator polynomial.
    ///
    /// The polynomial is presented in the splitting-field carrier so
    /// construction can check both its field identity and coefficient
    /// membership in the base field. It must be nonzero and monic. The
    /// canonical order-`length` root is evaluated at every exponent; the
    /// resulting defining set, closure, dimension, and witnessed bound all
    /// go through the same derivation pipeline as [`Self::RootSeeds`].
    ///
    /// # Example
    ///
    /// A generator from a binary narrow-sense construction can be supplied
    /// again in the splitting-field carrier and reconstructs the same code:
    ///
    /// ```
    /// use gf2_coding::bch::spec::{
    ///     BchLength, BchSpec, BinaryBchCode, DesignedDistance,
    /// };
    /// use gf2_core::field::extension::{BinaryPrimeExt, FieldExtension};
    /// use gf2_core::field::FieldPoly;
    /// use gf2_core::gf2m::Gf2mField;
    ///
    /// let extension = BinaryPrimeExt::new(Gf2mField::new(4, 0b10011))?;
    /// let original = BinaryBchCode::construct(BchSpec::PrimitiveNarrowSense {
    ///     extension: extension.clone(),
    ///     designed_distance: DesignedDistance::try_from(5)?,
    /// })?;
    /// let generator = FieldPoly::new(
    ///     original
    ///         .generator()
    ///         .iter()
    ///         .map(|coefficient| extension.embed(coefficient))
    ///         .collect(),
    /// );
    /// let rebuilt = BinaryBchCode::construct(BchSpec::GeneratorPolynomial {
    ///     extension,
    ///     length: BchLength::try_from(15)?,
    ///     generator,
    /// })?;
    ///
    /// assert_eq!(rebuilt, original);
    /// # Ok::<(), gf2_coding::bch::error::BchError>(())
    /// ```
    GeneratorPolynomial {
        /// Witness relating the code-symbol field to the splitting field.
        extension: X,
        /// Code length, which must divide the splitting field's unit group.
        length: BchLength,
        /// Candidate generator in the splitting-field carrier.
        generator: FieldPoly<X::Ext>,
    },
}

impl<X: FieldExtension> std::fmt::Debug for BchSpec<X> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The extension witness holds log and antilog tables, so only its
        // degree, defining-field identity and unit-group order are printed.
        let (name, extension) = match self {
            Self::PrimitiveNarrowSense { extension, .. } => ("PrimitiveNarrowSense", extension),
            Self::PrimitiveFirstRoot { extension, .. } => ("PrimitiveFirstRoot", extension),
            Self::NonPrimitiveConsecutive { extension, .. } => {
                ("NonPrimitiveConsecutive", extension)
            }
            Self::GeneratorPolynomial { extension, .. } => ("GeneratorPolynomial", extension),
            Self::RootSeeds { extension, .. } => ("RootSeeds", extension),
        };
        let mut out = f.debug_struct(name);
        out.field("ext_degree", &extension.ext_degree())
            .field("ext_id", extension.ext_id())
            .field("ext_unit_group_order", &extension.ext_unit_group_order());
        match self {
            Self::PrimitiveNarrowSense {
                designed_distance, ..
            } => {
                out.field("designed_distance", designed_distance);
            }
            Self::PrimitiveFirstRoot {
                first_root,
                designed_distance,
                ..
            } => {
                out.field("first_root", first_root)
                    .field("designed_distance", designed_distance);
            }
            Self::NonPrimitiveConsecutive {
                length,
                first_root,
                designed_distance,
                ..
            } => {
                out.field("length", length)
                    .field("first_root", first_root)
                    .field("designed_distance", designed_distance);
            }
            Self::GeneratorPolynomial { length, .. } => {
                out.field("length", length);
            }
            Self::RootSeeds { length, seeds, .. } => {
                out.field("length", length).field("seeds", &seeds.len());
            }
        }
        out.finish_non_exhaustive()
    }
}

/// A witnessed classical lower bound on the minimum distance.
///
/// The witness is the canonical longest cyclic run of consecutive exponents in
/// the defining set: the run with the greatest length, and among those the one
/// with the least starting exponent. A run of length $r$ witnesses
/// $d_{\min} \ge r + 1$ and implies the correction radius
/// $\lfloor r/2 \rfloor$. The empty defining set records no start and
/// $r = 0$; a defining set covering every exponent records start $0$ and
/// $r = n$.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BchDistanceBound {
    first_root: Option<RootExponent>,
    consecutive_root_count: usize,
    minimum_distance_lower_bound: usize,
}

impl BchDistanceBound {
    /// Returns the start of the witnessing run.
    ///
    /// `None` occurs exactly for the empty defining set, which witnesses no
    /// run at all.
    pub fn first_root(&self) -> Option<RootExponent> {
        self.first_root
    }

    /// Returns the length $r$ of the witnessing run.
    pub fn consecutive_root_count(&self) -> usize {
        self.consecutive_root_count
    }

    /// Returns the bound $r + 1$ the run witnesses.
    ///
    /// This is a lower bound on the minimum distance. For a defining set
    /// covering every exponent the code contains no nonzero word, so the
    /// statement is vacuous but remains a valid bound.
    pub fn minimum_distance_lower_bound(&self) -> usize {
        self.minimum_distance_lower_bound
    }
}

/// A BCH code over `X::Base` with static symbol and matrix representations.
///
/// `X` fixes the base/splitting-field relation, `S` fixes the symbol-sequence
/// storage, and `M` fixes the matrix storage. The representation parameters
/// carry no runtime data. Use [`DenseBchCode`] for the
/// field-generic reference representation and [`BinaryBchCode`] for packed
/// binary storage.
///
/// A value of this type is always the result of a completed
/// [`construct`](Self::construct), so its stored parameters are mutually
/// consistent by construction; no accessor accepts a replacement value.
#[derive(Clone, PartialEq, Eq)]
pub struct BchCode<X, S, M>
where
    X: FieldExtension,
    S: SymbolSequence<X::Base>,
    M: SymbolMatrix<X::Base>,
{
    extension: X,
    root: X::Ext,
    /// The extension's base zero, held so an encode borrows it instead of
    /// building one per call.
    symbol_zero: X::Base,
    length: usize,
    dimension: usize,
    generator: FieldPoly<X::Base>,
    /// Encode preparation shared with clones, layout views and shortenings,
    /// as `LdpcCode`'s `prepared_encoder` shares its encoder.
    preparation: Arc<BchEncodePreparation>,
    /// Content identity shared by BCH encoder and decoder workspaces.
    fingerprint: CodeFingerprint,
    defining_set: Box<[RootExponent]>,
    distance_bound: BchDistanceBound,
    correction_radius: usize,
    /// Holds this code's encodes on the portable kernel bundle; set through
    /// [`crate::test_support::force_scalar_encode_kernels`].
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) scalar_encode_kernels: bool,
    representation: PhantomData<fn() -> (S, M)>,
}

impl<X, S, M> std::fmt::Debug for BchCode<X, S, M>
where
    X: FieldExtension,
    S: SymbolSequence<X::Base>,
    M: SymbolMatrix<X::Base>,
{
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BchCode")
            .field("ext_id", self.extension.ext_id())
            .field("length", &self.length)
            .field("dimension", &self.dimension)
            .field("distance_bound", &self.distance_bound)
            .field("correction_radius", &self.correction_radius)
            .finish_non_exhaustive()
    }
}

/// A BCH code in the field-generic reference representation.
pub type DenseBchCode<X> =
    BchCode<X, FieldVec<<X as FieldExtension>::Base>, FieldMatrix<<X as FieldExtension>::Base>>;

/// A binary BCH code in packed representation.
///
/// Symbols are [`BitVec`] bits and matrices are [`BitMatrix`] rows, with no
/// unpacked intermediate.
///
/// # Examples
///
/// ```
/// use gf2_coding::bch::{BchDecodeOutcome, BinaryBchCode, BinaryBchDecoder, DesignedDistance};
/// use gf2_coding::traits::block::BlockEncoder;
/// use gf2_core::BitVec;
///
/// let code = BinaryBchCode::<u64>::primitive_narrow_sense_auto(6, DesignedDistance::try_from(7)?)?;
/// assert_eq!((code.n(), code.k()), (63, 45));
/// let codeword = code.encode(&BitVec::random_seeded(code.k(), 1))?;
/// let mut received = codeword.clone();
/// received.set(3, !received.get(3));
///
/// let decoder = BinaryBchDecoder::new(&code);
/// assert_eq!(decoder.correct_in_place(&mut received)?, BchDecodeOutcome::Corrected { count: 1 });
/// assert_eq!(received, codeword);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
///
/// # Factoring the generator
///
/// The binary cyclotomic cosets represented by 1, 3 and 5 modulo 63
/// cover the six consecutive defining exponents. Each coset gives a
/// degree-six minimal polynomial over GF(2). Factoring over the extension
/// GF(2^6) would split these into linear factors.
///
/// ```
/// use gf2_coding::bch::{BinaryBchCode, DesignedDistance};
/// use gf2_core::field::{extension::minimal_polynomial, factor, FieldPoly, FiniteFieldExt};
/// use gf2_core::gfp::Fp;
///
/// let code = BinaryBchCode::<u64>::primitive_narrow_sense_auto(6, DesignedDistance::try_from(7)?)?;
/// let result = factor(code.generator())?;
/// let mut expected = Vec::new();
/// for i in [1, 3, 5] {
///     let polynomial = minimal_polynomial(code.extension(), &code.root().pow(i))?;
///     assert_eq!(polynomial.degree(), Some(6));
///     expected.push(polynomial);
/// }
/// expected.sort_by_key(|f| f.iter().map(|x| x.value()).collect::<Vec<_>>());
///
/// assert_eq!(result.unit, Fp::<2>::new(1));
/// assert_eq!(result.factors.len(), expected.len());
/// let mut product = FieldPoly::constant(result.unit);
/// for (term, minimal) in result.factors.iter().zip(expected) {
///     assert_eq!(term.multiplicity.get(), 1);
///     assert_eq!(term.polynomial, minimal);
///     product = &product * &term.polynomial;
/// }
/// assert_eq!(&product, code.generator());
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub type BinaryBchCode<V = u64> = BchCode<BinaryPrimeExt<V>, BitVec, BitMatrix>;

impl<X, S, M> BchCode<X, S, M>
where
    X: FieldExtension,
    S: SymbolSequence<X::Base>,
    M: SymbolMatrix<X::Base>,
{
    /// Validates a spec and derives the code it names.
    ///
    /// The only construction path.
    ///
    /// Mathematically valid boundary results are constructed rather than
    /// rejected: a spec requesting no roots yields the full-space code with
    /// $k = n$ and $g = 1$, and one whose closure covers every exponent yields
    /// the zero-dimensional code with $k = 0$ and $g = x^n - 1$.
    ///
    /// # Errors
    ///
    /// - [`BchError::Field`] wrapping [`FieldError::UnsupportedSize`] when
    ///   $|E^{*}|$ exceeds the representable range of the core order helpers.
    /// - [`BchError::Code`] wrapping [`CodeError::UnsupportedSize`] when the
    ///   derived length does not fit a `u64` or an in-memory `usize`.
    /// - [`BchError::InvalidLength`] when the derived length is zero.
    /// - [`BchError::LengthNotCoprimeToCharacteristic`] when
    ///   $\gcd(n, q) \ne 1$, which would define a repeated-root cyclic code.
    /// - [`BchError::LengthDoesNotDivideUnitGroup`] when $n \nmid |E^{*}|$, so
    ///   no element of exact order $n$ exists.
    /// - [`BchError::LengthNotProperlyNonPrimitive`] when
    ///   [`BchSpec::NonPrimitiveConsecutive`] receives the primitive length
    ///   $n = |E^{*}|$ rather than a proper divisor of it.
    /// - [`BchError::RootOrderMismatch`] when an explicitly supplied root does
    ///   not have exact multiplicative order $n$.
    /// - [`BchError::RootExponentOutOfRange`] when a supplied first root
    ///   exponent is not in `0..n`.
    /// - [`BchError::DesignedDistanceOutOfRange`] when $\delta > n + 1$.
    /// - [`BchError::GeneratorPolynomialZero`] when an explicit generator is
    ///   the zero polynomial.
    /// - [`BchError::GeneratorPolynomialNotMonic`] when an explicit generator
    ///   is not monic.
    /// - [`BchError::GeneratorCoefficientNotInBase`] when an explicit
    ///   coefficient does not restrict to the code-symbol field.
    /// - [`BchError::Field`] wrapping [`FieldError::IdentityMismatch`] when an
    ///   explicit coefficient comes from another splitting-field presentation.
    /// - [`BchError::GeneratorNotDivisorOfCyclicPolynomial`] when a supplied
    ///   or derived generator does not divide $x^n - 1$.
    /// - [`BchError::Field`] wrapping the failure reported by the extension
    ///   surface while deriving the root or the cyclotomic closure.
    ///
    /// # Complexity
    ///
    /// For length $n$, relative degree $r = \[E:B\]$ and $N = |E^{*}|$:
    /// deriving the root searches $O(N)$ candidates at $O(\log N)$ field
    /// multiplications each, plus one bounded factorization of $N$; the
    /// closure costs $O(n)$ time and memory; each coset contributes one
    /// minimal polynomial at $O(r^2)$ extension-field operations; the
    /// least-common-multiple fold and the divisibility check are quadratic
    /// in $\deg g \le n$ base-field operations; the bound witness costs
    /// $O(n)$. Explicit-generator root discovery adds $O(n \deg g)$
    /// extension-field operations and $O(n)$ storage.
    pub fn construct(spec: BchSpec<X>) -> Result<Self, BchError> {
        let derived = normalize(spec)?;
        let closure = cyclotomic_closure(&derived.extension, derived.length.get(), &derived.seeds)?;
        if derived.explicit_generator.is_some() {
            assert_eq!(
                derived.seeds.as_slice(),
                closure.defining_set(),
                "a base-field generator must have a Frobenius-closed root set"
            );
        }
        let generator =
            derive_generator(&derived.extension, &derived.root, &closure, derived.length)?;
        if let Some(candidate) = derived.explicit_generator.as_ref() {
            assert_eq!(
                candidate, &generator,
                "a validated explicit generator must equal its root-derived generator"
            );
        }
        assemble(derived, &closure, generator)
    }

    /// Constructs a primitive narrow-sense BCH code from an extension witness
    /// and a designed distance.
    ///
    /// # Errors
    ///
    /// See [`Self::construct`] for the complete construction error list.
    pub fn primitive_narrow_sense(
        extension: X,
        designed_distance: DesignedDistance,
    ) -> Result<Self, BchError> {
        Self::construct(BchSpec::PrimitiveNarrowSense {
            extension,
            designed_distance,
        })
    }

    /// Constructs a primitive BCH code from an extension witness, first-root
    /// exponent, and designed distance.
    ///
    /// # Errors
    ///
    /// See [`Self::construct`] for the complete construction error list.
    pub fn primitive(
        extension: X,
        first_root: RootExponent,
        designed_distance: DesignedDistance,
    ) -> Result<Self, BchError> {
        Self::construct(BchSpec::PrimitiveFirstRoot {
            extension,
            first_root,
            designed_distance,
        })
    }

    /// Constructs a non-primitive consecutive-root BCH code.
    ///
    /// # Errors
    ///
    /// See [`Self::construct`] for the complete construction error list.
    pub fn consecutive_roots(
        extension: X,
        length: BchLength,
        root: RootSelection<X::Ext>,
        first_root: RootExponent,
        designed_distance: DesignedDistance,
    ) -> Result<Self, BchError> {
        Self::construct(BchSpec::NonPrimitiveConsecutive {
            extension,
            length,
            root,
            first_root,
            designed_distance,
        })
    }

    /// Constructs a BCH code from root exponents that need not be closed.
    ///
    /// # Errors
    ///
    /// See [`Self::construct`] for the complete construction error list.
    pub fn from_root_seeds(
        extension: X,
        length: BchLength,
        root: RootSelection<X::Ext>,
        seeds: impl Into<Box<[RootExponent]>>,
    ) -> Result<Self, BchError> {
        Self::construct(BchSpec::RootSeeds {
            extension,
            length,
            root,
            seeds: seeds.into(),
        })
    }

    /// Constructs a BCH code from a monic generator in the splitting-field
    /// carrier.
    ///
    /// It has no `_auto` counterpart because the generator coefficients
    /// already live in the splitting-field carrier; compose
    /// [`SelectExtension::select`] with this method instead.
    ///
    /// # Errors
    ///
    /// See [`Self::construct`] for the complete construction error list.
    pub fn from_generator(
        extension: X,
        length: BchLength,
        generator: FieldPoly<X::Ext>,
    ) -> Result<Self, BchError> {
        Self::construct(BchSpec::GeneratorPolynomial {
            extension,
            length,
            generator,
        })
    }

    /// Constructs a primitive narrow-sense BCH code from the extension degree
    /// and designed distance when the base field is fixed by its type.
    ///
    /// For a runtime base field, pass the extension from [`SelectExtension::select`]
    /// to [`Self::primitive_narrow_sense`].
    ///
    /// # Errors
    ///
    /// Returns [`BchError::ModulusSelection`] when extension selection fails;
    /// otherwise see [`Self::construct`] for the complete construction error
    /// list.
    pub fn primitive_narrow_sense_auto(
        degree: usize,
        designed_distance: DesignedDistance,
    ) -> Result<Self, BchError>
    where
        X: SelectExtension,
        X::Base: ConstField,
    {
        Self::primitive_narrow_sense(X::select(X::Base::zero(), degree)?, designed_distance)
    }

    /// Constructs a primitive BCH code after automatic extension selection.
    ///
    /// # Errors
    ///
    /// Returns [`BchError::ModulusSelection`] when extension selection fails;
    /// otherwise see [`Self::construct`] for the complete construction error
    /// list.
    pub fn primitive_auto(
        base: X::Base,
        degree: usize,
        first_root: RootExponent,
        designed_distance: DesignedDistance,
    ) -> Result<Self, BchError>
    where
        X: SelectExtension,
    {
        Self::primitive(X::select(base, degree)?, first_root, designed_distance)
    }

    /// Constructs a consecutive-root BCH code after automatic extension
    /// selection, using the canonical order-`length` root.
    ///
    /// # Errors
    ///
    /// Returns [`BchError::ModulusSelection`] when extension selection fails;
    /// otherwise see [`Self::construct`] for the complete construction error
    /// list.
    pub fn consecutive_roots_auto(
        base: X::Base,
        degree: usize,
        length: BchLength,
        first_root: RootExponent,
        designed_distance: DesignedDistance,
    ) -> Result<Self, BchError>
    where
        X: SelectExtension,
    {
        Self::consecutive_roots(
            X::select(base, degree)?,
            length,
            RootSelection::Canonical,
            first_root,
            designed_distance,
        )
    }

    /// Constructs a BCH code from root seeds after automatic extension
    /// selection, using the canonical order-`length` root.
    ///
    /// # Errors
    ///
    /// Returns [`BchError::ModulusSelection`] when extension selection fails;
    /// otherwise see [`Self::construct`] for the complete construction error
    /// list.
    pub fn from_root_seeds_auto(
        base: X::Base,
        degree: usize,
        length: BchLength,
        seeds: impl Into<Box<[RootExponent]>>,
    ) -> Result<Self, BchError>
    where
        X: SelectExtension,
    {
        Self::from_root_seeds(
            X::select(base, degree)?,
            length,
            RootSelection::Canonical,
            seeds,
        )
    }

    /// Returns the extension witness the code was constructed with.
    pub fn extension(&self) -> &X {
        &self.extension
    }

    /// Returns the validated root of exact multiplicative order `n`.
    pub fn root(&self) -> &X::Ext {
        &self.root
    }

    /// Returns the codeword length `n`.
    pub fn n(&self) -> usize {
        self.length
    }

    /// Returns the message dimension `k`.
    pub fn k(&self) -> usize {
        self.dimension
    }

    /// Returns the code rate k/n.
    #[must_use]
    pub fn rate(&self) -> f64 {
        self.k() as f64 / self.n() as f64
    }

    /// Returns the monic generator polynomial over the base field.
    pub fn generator(&self) -> &FieldPoly<X::Base> {
        &self.generator
    }

    /// The encode preparation this code and its clones share.
    pub(crate) fn encode_preparation(&self) -> &BchEncodePreparation {
        &self.preparation
    }

    /// The code-symbol zero, borrowed.
    pub(crate) fn symbol_zero_ref(&self) -> &X::Base {
        &self.symbol_zero
    }

    pub(crate) fn fingerprint(&self) -> CodeFingerprint {
        self.fingerprint
    }

    /// Returns the closed defining set in ascending exponent order.
    pub fn defining_set(&self) -> &[RootExponent] {
        &self.defining_set
    }

    /// Returns the witnessed classical distance bound.
    pub fn distance_bound(&self) -> &BchDistanceBound {
        &self.distance_bound
    }

    /// Returns the correction radius the witnessed bound implies.
    pub fn correction_radius(&self) -> usize {
        self.correction_radius
    }

    /// Returns the identity of the code-symbol field $B$.
    pub fn base_field_id(&self) -> &FieldId {
        self.extension.base_id()
    }

    /// Returns the identity of the splitting field $E$.
    pub fn splitting_field_id(&self) -> &FieldId {
        self.extension.ext_id()
    }
}

impl<X, S, M> BlockCode for BchCode<X, S, M>
where
    X: FieldExtension,
    S: SymbolSequence<X::Base>,
    M: SymbolMatrix<X::Base>,
{
    type Symbol = X::Base;
    type Symbols = S;

    fn symbol_zero(&self) -> Self::Symbol {
        self.symbol_zero.clone()
    }

    fn k(&self) -> usize {
        self.dimension
    }

    fn n(&self) -> usize {
        self.length
    }
}

struct DerivedInputs<X: FieldExtension> {
    extension: X,
    length: BchLength,
    root: X::Ext,
    seeds: Vec<u64>,
    explicit_generator: Option<FieldPoly<X::Base>>,
}

fn normalize<X: FieldExtension>(spec: BchSpec<X>) -> Result<DerivedInputs<X>, BchError> {
    match spec {
        BchSpec::PrimitiveNarrowSense {
            extension,
            designed_distance,
        } => normalize_primitive(extension, None, designed_distance),
        BchSpec::PrimitiveFirstRoot {
            extension,
            first_root,
            designed_distance,
        } => normalize_primitive(extension, Some(first_root), designed_distance),
        BchSpec::NonPrimitiveConsecutive {
            extension,
            length,
            root,
            first_root,
            designed_distance,
        } => normalize_non_primitive(extension, length, root, first_root, designed_distance),
        BchSpec::RootSeeds {
            extension,
            length,
            root,
            seeds,
        } => normalize_root_seeds(extension, length, root, seeds),
        BchSpec::GeneratorPolynomial {
            extension,
            length,
            generator,
        } => normalize_generator_polynomial(extension, length, generator),
    }
}

fn normalize_primitive<X: FieldExtension>(
    extension: X,
    first_root: Option<RootExponent>,
    designed_distance: DesignedDistance,
) -> Result<DerivedInputs<X>, BchError> {
    let length = primitive_length(&extension)?;
    validate_length_coprime_to_characteristic(extension.characteristic(), length)?;
    validate_length_divides_unit_group(&extension, length)?;
    normalize_consecutive(
        extension,
        length,
        &RootSelection::Canonical,
        first_root,
        designed_distance,
    )
}

fn normalize_non_primitive<X: FieldExtension>(
    extension: X,
    length: BchLength,
    root_selection: RootSelection<X::Ext>,
    first_root: RootExponent,
    designed_distance: DesignedDistance,
) -> Result<DerivedInputs<X>, BchError> {
    validate_length_coprime_to_characteristic(extension.characteristic(), length)?;
    validate_length_divides_unit_group(&extension, length)?;
    validate_length_is_proper_divisor(&extension, length)?;
    normalize_consecutive(
        extension,
        length,
        &root_selection,
        Some(first_root),
        designed_distance,
    )
}

/// Resolves the root and expands a consecutive-root request into its seeds.
/// `first_root` of `None` selects the narrow-sense first exponent
/// $1 \bmod n$.
fn normalize_consecutive<X: FieldExtension>(
    extension: X,
    length: BchLength,
    root_selection: &RootSelection<X::Ext>,
    first_root: Option<RootExponent>,
    designed_distance: DesignedDistance,
) -> Result<DerivedInputs<X>, BchError> {
    let root = resolve_root(&extension, length, root_selection)?;
    let first_root = match first_root {
        Some(exponent) => validate_root_exponent(exponent, length)?,
        None => RootExponent(1 % length.get()),
    };
    validate_designed_distance(designed_distance, length)?;
    let seeds = consecutive_seeds(first_root, designed_distance, length);

    Ok(DerivedInputs {
        extension,
        length,
        root,
        seeds,
        explicit_generator: None,
    })
}

/// Reduces seed exponents modulo the length, so duplicate and out-of-range
/// representatives are equivalent to their residues.
fn normalize_root_seeds<X: FieldExtension>(
    extension: X,
    length: BchLength,
    root_selection: RootSelection<X::Ext>,
    seeds: Box<[RootExponent]>,
) -> Result<DerivedInputs<X>, BchError> {
    validate_length_coprime_to_characteristic(extension.characteristic(), length)?;
    validate_length_divides_unit_group(&extension, length)?;

    let root = resolve_root(&extension, length, &root_selection)?;
    let modulus = length.get();
    let seeds = seeds
        .into_vec()
        .into_iter()
        .map(|seed| seed.get() % modulus)
        .collect();

    Ok(DerivedInputs {
        extension,
        length,
        root,
        seeds,
        explicit_generator: None,
    })
}

fn normalize_generator_polynomial<X: FieldExtension>(
    extension: X,
    length: BchLength,
    generator: FieldPoly<X::Ext>,
) -> Result<DerivedInputs<X>, BchError> {
    validate_length_coprime_to_characteristic(extension.characteristic(), length)?;
    validate_length_divides_unit_group(&extension, length)?;

    let root = resolve_root(&extension, length, &RootSelection::Canonical)?;
    let in_memory_length =
        usize::try_from(length.get()).map_err(|_| CodeError::UnsupportedSize {
            size: u128::from(length.get()),
        })?;
    let restricted = restrict_generator_polynomial(&extension, &generator)?;
    let cyclic = FieldPoly::x_pow_minus_one(&extension.base_zero(), in_memory_length);
    let (_, remainder) = cyclic.div_rem(&restricted);
    if !remainder.is_zero() {
        return Err(BchError::GeneratorNotDivisorOfCyclicPolynomial {
            length: length.get(),
        });
    }

    let seeds = generator_root_exponents(&generator, &root, length, in_memory_length);

    Ok(DerivedInputs {
        extension,
        length,
        root,
        seeds,
        explicit_generator: Some(restricted),
    })
}

fn restrict_generator_polynomial<X: FieldExtension>(
    extension: &X,
    generator: &FieldPoly<X::Ext>,
) -> Result<FieldPoly<X::Base>, BchError> {
    if generator.is_zero() {
        return Err(BchError::GeneratorPolynomialZero);
    }

    let expected = extension.ext_id().clone();
    let mut restricted = Vec::with_capacity(generator.len());
    for (index, coefficient) in generator.iter().enumerate() {
        let found = coefficient.field_id();
        if expected != found {
            return Err(FieldError::IdentityMismatch { expected, found }.into());
        }
        let coefficient = extension
            .try_restrict(coefficient)
            .ok_or(BchError::GeneratorCoefficientNotInBase { index })?;
        restricted.push(coefficient);
    }

    if !generator.leading_coeff().is_some_and(FiniteField::is_one) {
        return Err(BchError::GeneratorPolynomialNotMonic);
    }

    Ok(FieldPoly::new(restricted))
}

/// Returns the exponents whose powers of `root` are roots of `generator`.
///
/// Starting at one and multiplying by `root` visits every power in one pass.
/// Each visit performs one `O(deg(g))` Horner evaluation, so the complete scan
/// costs `O(n * deg(g))` extension-field operations and `O(n)` storage.
fn generator_root_exponents<E: FieldIdentity>(
    generator: &FieldPoly<E>,
    root: &E,
    length: BchLength,
    in_memory_length: usize,
) -> Vec<u64> {
    let mut exponents = Vec::with_capacity(in_memory_length);
    let mut power = root.one_like();
    for exponent in 0..length.get() {
        if generator.eval(&power).is_zero() {
            exponents.push(exponent);
        }
        power = power * root.clone();
    }
    exponents
}

fn primitive_length<X: FieldExtension>(extension: &X) -> Result<BchLength, BchError> {
    let unit_group_order =
        extension
            .ext_unit_group_order()
            .ok_or_else(|| FieldError::UnsupportedSize {
                degree: extension.ext_degree(),
                characteristic: extension.characteristic(),
            })?;
    let length = u64::try_from(unit_group_order).map_err(|_| CodeError::UnsupportedSize {
        size: unit_group_order,
    })?;
    BchLength::try_from(length)
}

/// Decides $\gcd(n, q) = 1$.
///
/// The base-field order $q$ is a power of the characteristic $p$, so the
/// condition is equivalent to $\gcd(n, p) = 1$ and needs no representation of
/// $q$ itself.
fn validate_length_coprime_to_characteristic(
    characteristic: u64,
    length: BchLength,
) -> Result<(), BchError> {
    let n = length.get();
    if gcd_u64(characteristic, n) == 1 {
        Ok(())
    } else {
        Err(BchError::LengthNotCoprimeToCharacteristic {
            length: n,
            characteristic,
        })
    }
}

/// Decides $n \mid |E^{*}|$, the condition for an element of exact order $n$.
fn validate_length_divides_unit_group<X: FieldExtension>(
    extension: &X,
    length: BchLength,
) -> Result<(), BchError> {
    let unit_group_order =
        extension
            .ext_unit_group_order()
            .ok_or_else(|| FieldError::UnsupportedSize {
                degree: extension.ext_degree(),
                characteristic: extension.characteristic(),
            })?;
    if unit_group_order % u128::from(length.get()) == 0 {
        Ok(())
    } else {
        Err(BchError::LengthDoesNotDivideUnitGroup {
            length: length.get(),
            unit_group_order,
        })
    }
}

/// Decides $n < |E^{*}|$, the condition separating a non-primitive length
/// from the primitive one.
fn validate_length_is_proper_divisor<X: FieldExtension>(
    extension: &X,
    length: BchLength,
) -> Result<(), BchError> {
    let unit_group_order =
        extension
            .ext_unit_group_order()
            .ok_or_else(|| FieldError::UnsupportedSize {
                degree: extension.ext_degree(),
                characteristic: extension.characteristic(),
            })?;
    if u128::from(length.get()) < unit_group_order {
        Ok(())
    } else {
        Err(BchError::LengthNotProperlyNonPrimitive {
            length: length.get(),
            unit_group_order,
        })
    }
}

fn resolve_root<X: FieldExtension>(
    extension: &X,
    length: BchLength,
    selection: &RootSelection<X::Ext>,
) -> Result<X::Ext, BchError> {
    match selection {
        RootSelection::Canonical => {
            let (root, _certificate) = element_of_exact_order(extension, length.get())?;
            Ok(root)
        }
        RootSelection::Explicit(candidate) => {
            let expected = extension.ext_id().clone();
            let found = candidate.field_id();
            if expected != found {
                return Err(FieldError::IdentityMismatch { expected, found }.into());
            }
            let order = multiplicative_order(extension, candidate)?;
            if order == u128::from(length.get()) {
                Ok(candidate.clone())
            } else {
                Err(BchError::RootOrderMismatch {
                    expected: length.get(),
                    actual: order,
                })
            }
        }
    }
}

/// Returns the exact multiplicative order of `element`, or zero for the zero
/// element, which has no multiplicative order.
///
/// The order is reduced from $|E^{*}|$ by the primes of its factorization,
/// which the canonical generator's certificate supplies.
fn multiplicative_order<X: FieldExtension>(
    extension: &X,
    element: &X::Ext,
) -> Result<u128, BchError> {
    if element.is_zero() {
        return Ok(0);
    }
    let (_, certificate) = canonical_generator(extension)?;
    let mut order = certificate.order();
    for &prime in certificate.prime_factors() {
        while order % prime == 0 && element.pow(order / prime).is_one() {
            order /= prime;
        }
    }
    Ok(u128::from(order))
}

/// Decides $0 \le b < n$ for a caller-supplied exponent.
fn validate_root_exponent(
    exponent: RootExponent,
    length: BchLength,
) -> Result<RootExponent, BchError> {
    if exponent.get() < length.get() {
        Ok(exponent)
    } else {
        Err(BchError::RootExponentOutOfRange {
            exponent: exponent.get(),
            length: length.get(),
        })
    }
}

/// Decides $\delta \le n + 1$; the lower bound holds by construction of
/// [`DesignedDistance`].
fn validate_designed_distance(
    designed_distance: DesignedDistance,
    length: BchLength,
) -> Result<(), BchError> {
    if u128::from(designed_distance.get()) <= u128::from(length.get()) + 1 {
        Ok(())
    } else {
        Err(BchError::DesignedDistanceOutOfRange {
            designed_distance: designed_distance.get(),
            length: length.get(),
        })
    }
}

/// Expands a consecutive request into its unclosed seed sequence
/// $b, b+1, \ldots, b + \delta - 2$ modulo $n$.
///
/// The addition is performed in `u128`, so no intermediate overflows even for
/// a length near `u64::MAX`.
fn consecutive_seeds(
    first_root: RootExponent,
    designed_distance: DesignedDistance,
    length: BchLength,
) -> Vec<u64> {
    let n = u128::from(length.get());
    let start = u128::from(first_root.get());
    (0..u128::from(designed_distance.get() - 1))
        .map(|offset| ((start + offset) % n) as u64)
        .collect()
}

/// Forms the monic generator from the closure's coset minimal polynomials and
/// validates that it divides $x^n - 1$.
fn derive_generator<X: FieldExtension>(
    extension: &X,
    root: &X::Ext,
    closure: &CosetPartition,
    length: BchLength,
) -> Result<FieldPoly<X::Base>, BchError> {
    let mut generator = FieldPoly::one_like(&extension.base_zero());
    for coset in closure.cosets() {
        let representative = *coset
            .first()
            .expect("a cyclotomic coset contains its representative");
        let factor = minimal_polynomial(extension, &root.pow(representative))?;
        generator = FieldPoly::lcm(&generator, &factor);
    }

    let in_memory_length =
        usize::try_from(length.get()).map_err(|_| CodeError::UnsupportedSize {
            size: u128::from(length.get()),
        })?;
    let cyclic = FieldPoly::x_pow_minus_one(&extension.base_zero(), in_memory_length);
    let (_, remainder) = cyclic.div_rem(&generator);
    if remainder.is_zero() {
        Ok(generator)
    } else {
        Err(BchError::GeneratorNotDivisorOfCyclicPolynomial {
            length: length.get(),
        })
    }
}

/// Derives the dimension, the sorted defining set, the bound witness and the
/// correction radius, and stores them beside the inputs they came from.
///
/// The two `expect` conditions restate what [`derive_generator`] validated, so
/// either one firing means an internal invariant broke rather than that a
/// caller supplied bad input.
fn assemble<X, S, M>(
    derived: DerivedInputs<X>,
    closure: &CosetPartition,
    generator: FieldPoly<X::Base>,
) -> Result<BchCode<X, S, M>, BchError>
where
    X: FieldExtension,
    S: SymbolSequence<X::Base>,
    M: SymbolMatrix<X::Base>,
{
    let length = usize::try_from(derived.length.get()).map_err(|_| CodeError::UnsupportedSize {
        size: u128::from(derived.length.get()),
    })?;
    let degree = generator
        .degree()
        .expect("the derived generator is monic and therefore nonzero");
    let dimension = length
        .checked_sub(degree)
        .expect("a validated divisor of x^n - 1 has degree at most n");

    let defining_set: Box<[RootExponent]> = closure
        .defining_set()
        .into_iter()
        .map(RootExponent)
        .collect();
    let distance_bound = witness_longest_run(&defining_set, length);
    let correction_radius = distance_bound.consecutive_root_count / 2;

    let preparation = Arc::new(BchEncodePreparation::new(&generator, degree));
    let fingerprint = code_fingerprint(
        length,
        dimension,
        &derived.extension,
        &derived.root,
        &defining_set,
        &generator,
    );
    Ok(BchCode {
        symbol_zero: derived.extension.base_zero(),
        extension: derived.extension,
        root: derived.root,
        length,
        dimension,
        generator,
        preparation,
        fingerprint,
        defining_set,
        distance_bound,
        correction_radius,
        #[cfg(any(test, feature = "test-support"))]
        scalar_encode_kernels: false,
        representation: PhantomData,
    })
}

fn code_fingerprint<X: FieldExtension>(
    length: usize,
    dimension: usize,
    extension: &X,
    root: &X::Ext,
    defining_set: &[RootExponent],
    generator: &FieldPoly<X::Base>,
) -> CodeFingerprint {
    let mut fingerprint = CodeFingerprint::new();
    fingerprint.mix(length as u64);
    fingerprint.mix(dimension as u64);
    fingerprint.field(extension.base_id());
    fingerprint.field(extension.ext_id());
    // The decoder interprets the defining exponents relative to this root.
    let mut coordinates = Vec::new();
    root.write_prime_coords(&mut coordinates);
    fingerprint.coordinates(&coordinates);
    fingerprint.mix(defining_set.len() as u64);
    for exponent in defining_set {
        fingerprint.mix(exponent.get());
    }
    fingerprint.mix(generator.len() as u64);
    for coefficient in generator.iter() {
        coefficient.write_prime_coords(&mut coordinates);
        fingerprint.coordinates(&coordinates);
    }
    fingerprint
}

/// Finds the canonical longest cyclic run of consecutive exponents.
///
/// Ties select the least starting exponent, which makes the witness
/// reproducible. `defining_set` holds distinct exponents below `length`.
fn witness_longest_run(defining_set: &[RootExponent], length: usize) -> BchDistanceBound {
    if defining_set.is_empty() {
        return BchDistanceBound {
            first_root: None,
            consecutive_root_count: 0,
            minimum_distance_lower_bound: 1,
        };
    }
    if defining_set.len() == length {
        return BchDistanceBound {
            first_root: Some(RootExponent(0)),
            consecutive_root_count: length,
            minimum_distance_lower_bound: length + 1,
        };
    }

    let mut present = vec![false; length];
    for exponent in defining_set {
        present[exponent.get() as usize] = true;
    }

    let mut best_start = 0usize;
    let mut best_run = 0usize;
    for start in 0..length {
        if !present[start] || present[(start + length - 1) % length] {
            continue;
        }
        let mut run = 0usize;
        while run < length && present[(start + run) % length] {
            run += 1;
        }
        if run > best_run {
            best_run = run;
            best_start = start;
        }
    }

    BchDistanceBound {
        first_root: Some(RootExponent(best_start as u64)),
        consecutive_root_count: best_run,
        minimum_distance_lower_bound: best_run + 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gf2_core::field::modulus_select::select_modulus;
    use gf2_core::field::resources::ResourcePolicy;
    use gf2_core::field::ConstField;
    use gf2_core::gf2m::{Gf2mElement, Gf2mField};
    use gf2_core::gfp::Fp;
    use gf2_core::gfpn::{QuotientElement, QuotientField};
    use proptest::prelude::*;

    /// Binary parameter points as `(m, primitive polynomial, n, k, t)`.
    const BINARY_POINTS: &[(usize, u64, usize, usize, usize)] = &[
        (3, 0b1011, 7, 4, 1),
        (4, 0b10011, 15, 11, 1),
        (4, 0b10011, 15, 7, 2),
        (5, 0b100101, 31, 26, 1),
        (6, 0b1000011, 63, 57, 1),
        (7, 0b10000011, 127, 64, 10),
    ];

    fn binary_extension(m: usize, modulus: u64) -> BinaryPrimeExt {
        BinaryPrimeExt::new(Gf2mField::new(m, modulus)).expect("a primitive modulus")
    }

    fn binary_narrow_sense(m: usize, modulus: u64, designed_distance: u64) -> BinaryBchCode {
        BinaryBchCode::construct(BchSpec::PrimitiveNarrowSense {
            extension: binary_extension(m, modulus),
            designed_distance: DesignedDistance::try_from(designed_distance)
                .expect("a positive designed distance"),
        })
        .expect("a valid primitive narrow-sense spec")
    }

    fn root_seeds(values: impl IntoIterator<Item = u64>) -> Box<[RootExponent]> {
        values
            .into_iter()
            .map(RootExponent::from)
            .collect::<Vec<_>>()
            .into_boxed_slice()
    }

    fn lift_generator<X: FieldExtension>(
        extension: &X,
        generator: &FieldPoly<X::Base>,
    ) -> FieldPoly<X::Ext> {
        FieldPoly::new(
            generator
                .iter()
                .map(|coefficient| extension.embed(coefficient))
                .collect(),
        )
    }

    fn assert_same_code_observables<X, S, M>(actual: &BchCode<X, S, M>, expected: &BchCode<X, S, M>)
    where
        X: FieldExtension,
        S: SymbolSequence<X::Base>,
        M: SymbolMatrix<X::Base>,
    {
        assert_eq!(actual.generator(), expected.generator());
        assert_eq!(actual.n(), expected.n());
        assert_eq!(actual.k(), expected.k());
        assert_eq!(actual.defining_set(), expected.defining_set());
        assert_eq!(actual.distance_bound(), expected.distance_bound());
        assert_eq!(actual.correction_radius(), expected.correction_radius());
    }

    /// GF(25) = GF(5)[x] / (x^2 + x + 1).
    fn gf25() -> QuotientField<Fp<5>> {
        let modulus = FieldPoly::new(vec![Fp::<5>::new(1), Fp::new(1), Fp::new(1)]);
        QuotientField::new(Fp::<5>::zero(), modulus).expect("an irreducible modulus")
    }

    /// GF(81) presented as a degree-two extension of GF(9).
    fn gf81_over_gf9() -> QuotientField<QuotientElement<Fp<3>>> {
        let gf9_modulus = select_modulus(&Fp::<3>::zero(), 2).expect("a GF(9) modulus");
        let gf9 = QuotientField::new(Fp::<3>::zero(), gf9_modulus).expect("GF(9)");
        let gf9_zero = gf9.ext_zero();
        let gf81_modulus = select_modulus(&gf9_zero, 2).expect("a relative GF(81) modulus");
        QuotientField::new(gf9_zero, gf81_modulus).expect("GF(81) over GF(9)")
    }

    #[test]
    fn convenience_constructors_equal_explicit_spec_construction() {
        let extension = binary_extension(4, 0b10011);
        let designed_distance = DesignedDistance::try_from(5).expect("positive");
        let actual = BinaryBchCode::primitive_narrow_sense(extension.clone(), designed_distance)
            .expect("a valid primitive narrow-sense code");
        let expected = BinaryBchCode::construct(BchSpec::PrimitiveNarrowSense {
            extension: extension.clone(),
            designed_distance,
        })
        .expect("the equivalent primitive narrow-sense spec");
        assert_same_code_observables(&actual, &expected);

        let first_root = RootExponent::from(2);
        let actual = BinaryBchCode::primitive(extension.clone(), first_root, designed_distance)
            .expect("a valid primitive code");
        let expected = BinaryBchCode::construct(BchSpec::PrimitiveFirstRoot {
            extension: extension.clone(),
            first_root,
            designed_distance,
        })
        .expect("the equivalent primitive spec");
        assert_same_code_observables(&actual, &expected);

        let length = BchLength::try_from(5).expect("positive");
        let first_root = RootExponent::from(1);
        let designed_distance = DesignedDistance::try_from(3).expect("positive");
        let actual = BinaryBchCode::consecutive_roots(
            extension.clone(),
            length,
            RootSelection::Canonical,
            first_root,
            designed_distance,
        )
        .expect("a valid consecutive-root code");
        let expected = BinaryBchCode::construct(BchSpec::NonPrimitiveConsecutive {
            extension: extension.clone(),
            length,
            root: RootSelection::Canonical,
            first_root,
            designed_distance,
        })
        .expect("the equivalent consecutive-root spec");
        assert_same_code_observables(&actual, &expected);

        let length = BchLength::try_from(15).expect("positive");
        let seeds = root_seeds([1, 3]);
        let actual = BinaryBchCode::from_root_seeds(
            extension.clone(),
            length,
            RootSelection::Canonical,
            seeds.clone(),
        )
        .expect("a valid seed-set code");
        let expected = BinaryBchCode::construct(BchSpec::RootSeeds {
            extension: extension.clone(),
            length,
            root: RootSelection::Canonical,
            seeds,
        })
        .expect("the equivalent seed-set spec");
        assert_same_code_observables(&actual, &expected);

        let source = BinaryBchCode::from_root_seeds(
            extension.clone(),
            length,
            RootSelection::Canonical,
            root_seeds([1, 3]),
        )
        .expect("a generator source code");
        let generator = lift_generator(&extension, source.generator());
        let actual = BinaryBchCode::from_generator(extension.clone(), length, generator.clone())
            .expect("a valid explicit generator code");
        let expected = BinaryBchCode::construct(BchSpec::GeneratorPolynomial {
            extension,
            length,
            generator,
        })
        .expect("the equivalent generator spec");
        assert_same_code_observables(&actual, &expected);

        let extension = gf81_over_gf9();
        let designed_distance = DesignedDistance::try_from(4).expect("positive");
        let actual = DenseBchCode::primitive_narrow_sense(extension.clone(), designed_distance)
            .expect("a valid tower primitive narrow-sense code");
        let expected = DenseBchCode::construct(BchSpec::PrimitiveNarrowSense {
            extension: extension.clone(),
            designed_distance,
        })
        .expect("the equivalent tower primitive narrow-sense spec");
        assert_same_code_observables(&actual, &expected);

        let first_root = RootExponent::from(2);
        let actual = DenseBchCode::primitive(extension.clone(), first_root, designed_distance)
            .expect("a valid tower primitive code");
        let expected = DenseBchCode::construct(BchSpec::PrimitiveFirstRoot {
            extension: extension.clone(),
            first_root,
            designed_distance,
        })
        .expect("the equivalent tower primitive spec");
        assert_same_code_observables(&actual, &expected);

        let length = BchLength::try_from(16).expect("positive");
        let first_root = RootExponent::from(1);
        let designed_distance = DesignedDistance::try_from(3).expect("positive");
        let actual = DenseBchCode::consecutive_roots(
            extension.clone(),
            length,
            RootSelection::Canonical,
            first_root,
            designed_distance,
        )
        .expect("a valid tower consecutive-root code");
        let expected = DenseBchCode::construct(BchSpec::NonPrimitiveConsecutive {
            extension: extension.clone(),
            length,
            root: RootSelection::Canonical,
            first_root,
            designed_distance,
        })
        .expect("the equivalent tower consecutive-root spec");
        assert_same_code_observables(&actual, &expected);

        let seeds = root_seeds([1, 3]);
        let actual = DenseBchCode::from_root_seeds(
            extension.clone(),
            length,
            RootSelection::Canonical,
            seeds.clone(),
        )
        .expect("a valid tower seed-set code");
        let expected = DenseBchCode::construct(BchSpec::RootSeeds {
            extension: extension.clone(),
            length,
            root: RootSelection::Canonical,
            seeds,
        })
        .expect("the equivalent tower seed-set spec");
        assert_same_code_observables(&actual, &expected);

        let source = DenseBchCode::from_root_seeds(
            extension.clone(),
            length,
            RootSelection::Canonical,
            root_seeds([1, 3]),
        )
        .expect("a tower generator source code");
        let generator = lift_generator(&extension, source.generator());
        let actual = DenseBchCode::from_generator(extension.clone(), length, generator.clone())
            .expect("a valid tower explicit generator code");
        let expected = DenseBchCode::construct(BchSpec::GeneratorPolynomial {
            extension,
            length,
            generator,
        })
        .expect("the equivalent tower generator spec");
        assert_same_code_observables(&actual, &expected);
    }

    #[test]
    fn automatic_selection_equals_explicit_construction_on_the_registry_field() {
        let designed_distance = DesignedDistance::try_from(9).expect("positive");
        let automatic = BinaryBchCode::primitive_narrow_sense_auto(8, designed_distance)
            .expect("automatic GF(256) selection");
        let explicit = BinaryBchCode::primitive_narrow_sense(
            BinaryPrimeExt::new(Gf2mField::gf256()).expect("a primitive modulus"),
            designed_distance,
        )
        .expect("explicit GF(256) selection");
        assert_same_code_observables(&automatic, &explicit);

        let designed_distance = DesignedDistance::try_from(5).expect("positive");
        let base = Fp::<5>::zero();
        let automatic = DenseBchCode::primitive_narrow_sense_auto(2, designed_distance)
            .expect("automatic GF(25) selection");
        let modulus = select_modulus(&base, 2).expect("the selected GF(25) modulus");
        let extension = QuotientField::new(base, modulus).expect("explicit GF(25) extension");
        let explicit = DenseBchCode::primitive_narrow_sense(extension, designed_distance)
            .expect("explicit GF(25) selection");
        assert_same_code_observables(&automatic, &explicit);
    }

    #[test]
    fn automatic_selection_is_deterministic() {
        let first = BinaryBchCode::<u64>::primitive_narrow_sense_auto(
            8,
            DesignedDistance::try_from(9).expect("positive"),
        )
        .expect("the first automatic construction");
        let second = BinaryBchCode::<u64>::primitive_narrow_sense_auto(
            8,
            DesignedDistance::try_from(9).expect("positive"),
        )
        .expect("the second automatic construction");
        assert_eq!(first.splitting_field_id(), second.splitting_field_id());
    }

    #[test]
    fn automatic_selection_errors_are_typed() {
        let zero_degree = BinaryBchCode::<u64>::primitive_narrow_sense_auto(
            0,
            DesignedDistance::try_from(1).expect("positive"),
        )
        .expect_err("degree zero must fail during selection");
        assert!(matches!(zero_degree, BchError::ModulusSelection(_)));

        let explicit = BinaryBchCode::primitive_narrow_sense(
            binary_extension(4, 0b10011),
            DesignedDistance::try_from(17).expect("positive"),
        )
        .expect_err("the explicit path must reject an oversized bound");
        let automatic = BinaryBchCode::<u64>::primitive_narrow_sense_auto(
            4,
            DesignedDistance::try_from(17).expect("positive"),
        )
        .expect_err("the automatic path must use the same construction validation");
        assert!(matches!(
            explicit,
            BchError::DesignedDistanceOutOfRange { .. }
        ));
        assert!(matches!(
            automatic,
            BchError::DesignedDistanceOutOfRange { .. }
        ));
    }

    fn generator_divides_cyclic_polynomial<X, S, M>(code: &BchCode<X, S, M>) -> bool
    where
        X: FieldExtension,
        S: SymbolSequence<X::Base>,
        M: SymbolMatrix<X::Base>,
    {
        let cyclic = FieldPoly::x_pow_minus_one(&code.extension().base_zero(), code.n());
        cyclic.div_rem(code.generator()).1.is_zero()
    }

    fn membership<X, S, M>(code: &BchCode<X, S, M>) -> Vec<bool>
    where
        X: FieldExtension,
        S: SymbolSequence<X::Base>,
        M: SymbolMatrix<X::Base>,
    {
        let mut present = vec![false; code.n()];
        for exponent in code.defining_set() {
            present[exponent.get() as usize] = true;
        }
        present
    }

    fn assert_construction_is_consistent<X, S, M>(code: &BchCode<X, S, M>, base_order: u64)
    where
        X: FieldExtension,
        S: SymbolSequence<X::Base>,
        M: SymbolMatrix<X::Base>,
    {
        let n = code.n();
        let degree = code.generator().degree().expect("a nonzero generator");
        assert_eq!(code.k(), n - degree, "k must be n - deg(g)");
        assert!(
            generator_divides_cyclic_polynomial(code),
            "g must divide x^n - 1"
        );

        let exponents: Vec<u64> = code
            .defining_set()
            .iter()
            .map(|exponent| exponent.get())
            .collect();
        assert_eq!(exponents.len(), degree, "one root per generator degree");
        for window in exponents.windows(2) {
            assert!(
                window[0] < window[1],
                "the defining set is sorted and distinct"
            );
        }
        let modulus = u128::from(n as u64);
        for &exponent in &exponents {
            let image = (u128::from(exponent) * u128::from(base_order) % modulus) as u64;
            assert!(
                exponents.contains(&image),
                "the defining set must be closed under multiplication by q"
            );
        }

        assert_witnessed_run_is_maximal(code);
    }

    fn assert_witnessed_run_is_maximal<X, S, M>(code: &BchCode<X, S, M>)
    where
        X: FieldExtension,
        S: SymbolSequence<X::Base>,
        M: SymbolMatrix<X::Base>,
    {
        let n = code.n();
        let present = membership(code);
        let bound = code.distance_bound();
        let run = bound.consecutive_root_count();
        assert_eq!(bound.minimum_distance_lower_bound(), run + 1);
        assert_eq!(code.correction_radius(), run / 2);

        let Some(start) = bound.first_root() else {
            assert_eq!(run, 0);
            assert!(code.defining_set().is_empty());
            return;
        };
        let start = start.get() as usize;
        for offset in 0..run {
            let exponent = (start + offset) % n;
            assert!(present[exponent], "witnessed exponent {exponent} is absent");
        }
        if run < n {
            assert!(
                !present[(start + run) % n],
                "the witnessed run is not maximal"
            );
            assert!(
                !present[(start + n - 1) % n],
                "the witnessed run does not start where it claims"
            );
        }

        for candidate in 0..n {
            if !present[candidate] {
                continue;
            }
            let mut length = 0usize;
            while length < n && present[(candidate + length) % n] {
                length += 1;
            }
            assert!(length <= run, "a longer run starts at exponent {candidate}");
        }
    }

    /// The binary narrow-sense generator `lcm(m_1, ..., m_{2t})`, where `m_i`
    /// is the minimal polynomial of `α^i` for the field's primitive element,
    /// taken element by element instead of through cyclotomic cosets.
    fn minimal_polynomial_lcm(field: &Gf2mField, t: usize) -> gf2_core::gf2m::Gf2mPoly {
        let alpha = field.primitive_element().expect("a field with tables");
        let mut power = alpha.clone();
        let mut generator = power.minimal_polynomial();
        for _ in 2..=2 * t {
            power = &power * &alpha;
            generator = gf2_core::gf2m::Gf2mPoly::lcm(&generator, &power.minimal_polynomial());
        }
        generator
    }

    #[test]
    fn primitive_narrow_sense_generator_is_the_minimal_polynomial_lcm() {
        for &(m, modulus, n, k, t) in BINARY_POINTS {
            let code = binary_narrow_sense(m, modulus, 2 * t as u64 + 1);

            assert_eq!(code.n(), n, "length for BCH({n}, {k}, {t})");
            assert_eq!(code.k(), k, "dimension for BCH({n}, {k}, {t})");
            assert_eq!(code.correction_radius(), t, "radius for BCH({n}, {k}, {t})");
            assert_eq!(
                code.distance_bound().minimum_distance_lower_bound(),
                2 * t + 1,
                "bound for BCH({n}, {k}, {t})"
            );

            let expected = minimal_polynomial_lcm(
                &Gf2mField::new(m, modulus).with_resources(ResourcePolicy::Prepare),
                t,
            );
            let degree = code.generator().degree().expect("a nonzero generator");
            assert_eq!(
                expected.degree(),
                Some(degree),
                "generator degree for BCH({n}, {k}, {t})"
            );
            for index in 0..=degree {
                assert_eq!(
                    code.generator().coeff(index).is_one(),
                    expected.coeff(index).is_one(),
                    "generator coefficient {index} for BCH({n}, {k}, {t})"
                );
            }
        }
    }

    #[test]
    fn binary_generators_divide_the_cyclic_polynomial() {
        for &(m, modulus, _, _, t) in BINARY_POINTS {
            let code = binary_narrow_sense(m, modulus, 2 * t as u64 + 1);
            assert!(generator_divides_cyclic_polynomial(&code));
        }
    }

    #[test]
    fn prime_base_primitive_construction_derives_a_base_field_generator() {
        let code = DenseBchCode::construct(BchSpec::PrimitiveNarrowSense {
            extension: gf25(),
            designed_distance: DesignedDistance::try_from(5).expect("positive"),
        })
        .expect("a valid GF(5) primitive spec");

        // The 5-cyclotomic closure of {1, 2, 3, 4} modulo 24 also contains 5,
        // 10, 15 and 20, so the generator has degree eight.
        assert_eq!(code.n(), 24);
        assert_eq!(code.k(), 16);
        assert_eq!(code.generator().degree(), Some(8));
        assert_eq!(code.base_field_id(), &Fp::<5>::new(0).field_id());
        assert_eq!(code.distance_bound().consecutive_root_count(), 5);
        assert_eq!(code.distance_bound().minimum_distance_lower_bound(), 6);
        assert_eq!(code.correction_radius(), 2);
        assert_construction_is_consistent(&code, 5);
    }

    #[test]
    fn extension_base_primitive_construction_derives_a_base_field_generator() {
        let extension = gf81_over_gf9();
        let base_id = extension.base_id().clone();
        let code = DenseBchCode::construct(BchSpec::PrimitiveNarrowSense {
            extension,
            designed_distance: DesignedDistance::try_from(4).expect("positive"),
        })
        .expect("a valid GF(9) primitive spec");

        // The 9-cyclotomic cosets of 1, 2 and 3 modulo 80 are {1, 9}, {2, 18}
        // and {3, 27}, so the defining set holds six exponents.
        assert_eq!(code.n(), 80);
        assert_eq!(code.generator().degree(), Some(6));
        assert_eq!(code.k(), 74);
        assert_eq!(code.base_field_id(), &base_id);
        assert_eq!(code.distance_bound().consecutive_root_count(), 3);
        assert_eq!(code.correction_radius(), 1);
        assert_construction_is_consistent(&code, 9);
    }

    /// Decides root correctness on one constructed code: the generator, lifted
    /// coefficientwise into the extension field, vanishes at `root^j` exactly
    /// for the exponents `j` the defining set holds.
    ///
    /// The forward half is the root-correctness property itself. The converse
    /// half is what separates the generator from the zero polynomial and from
    /// any multiple carrying extra roots, so both directions are asserted over
    /// the whole exponent range, and the two nonvacuity checks keep either
    /// direction from passing on an empty quantifier.
    fn assert_generator_vanishes_exactly_on_the_defining_set<X, S, M>(code: &BchCode<X, S, M>)
    where
        X: FieldExtension,
        S: SymbolSequence<X::Base>,
        M: SymbolMatrix<X::Base>,
    {
        let lifted = lift_generator(code.extension(), code.generator());
        let present = membership(code);
        assert!(
            present.iter().any(|member| *member),
            "the defining set must be nonempty for the vanishing claim to bite"
        );
        assert!(
            present.iter().any(|member| !*member),
            "an exponent outside the defining set must exist for the converse to bite"
        );
        for (exponent, in_defining_set) in present.iter().enumerate() {
            let value = lifted.eval(&code.root().pow(exponent as u64));
            assert_eq!(
                value.is_zero(),
                *in_defining_set,
                "g(root^{exponent}) vanishes exactly on the defining set"
            );
        }
    }

    /// Decides the BCH bound on `code`: for every support `S` of `run` exponents, the residues
    /// `X^s mod g` for `s ∈ S` are linearly independent, so no nonzero word of weight at most
    /// `run` is a multiple of the generator and every nonzero codeword has weight at least
    /// `minimum_distance_lower_bound`.
    fn assert_no_nonzero_codeword_below_the_bound<X, S, M>(code: &BchCode<X, S, M>)
    where
        X: FieldExtension,
        S: SymbolSequence<X::Base>,
        M: SymbolMatrix<X::Base>,
    {
        let n = code.n();
        let run = code.distance_bound().consecutive_root_count();
        assert!(
            1 <= run && run < n && code.k() >= 1,
            "the bound must be nontrivial on a code with nonzero words"
        );
        let generator = code.generator();
        let redundancy = generator.degree().expect("the generator is monic");
        let one = generator.coeff(redundancy);
        let zero = one.zero_like();
        let residues: Vec<FieldPoly<X::Base>> = (0..n)
            .map(|s| FieldPoly::monomial(one.clone(), s).div_rem(generator).1)
            .collect();

        let mut support: Vec<usize> = (0..run).collect();
        loop {
            let mut matrix = FieldMatrix::new(redundancy, run, zero.clone());
            for (column, &s) in support.iter().enumerate() {
                for row in 0..redundancy {
                    matrix.set(row, column, residues[s].coeff_or_zero(row, &zero));
                }
            }
            assert_eq!(
                matrix.rank(),
                run,
                "a nonzero word supported on {support:?} is a multiple of the generator"
            );
            // Advance to the next `run`-subset of `0..n` in lexicographic order.
            let Some(i) = (0..run).rev().find(|&i| support[i] < n - run + i) else {
                break;
            };
            support[i] += 1;
            for j in i + 1..run {
                support[j] = support[j - 1] + 1;
            }
        }
    }

    #[test]
    fn the_generator_vanishes_at_every_defining_set_root() {
        assert_generator_vanishes_exactly_on_the_defining_set(&binary_narrow_sense(4, 0b10011, 5));

        let prime_base = DenseBchCode::construct(BchSpec::PrimitiveNarrowSense {
            extension: gf25(),
            designed_distance: DesignedDistance::try_from(5).expect("positive"),
        })
        .expect("a valid GF(5) primitive spec");
        assert_generator_vanishes_exactly_on_the_defining_set(&prime_base);

        let extension_base = DenseBchCode::construct(BchSpec::PrimitiveNarrowSense {
            extension: gf81_over_gf9(),
            designed_distance: DesignedDistance::try_from(4).expect("positive"),
        })
        .expect("a valid GF(9) primitive spec");
        assert_generator_vanishes_exactly_on_the_defining_set(&extension_base);
    }

    #[test]
    fn the_witnessed_bound_admits_no_lighter_nonzero_codeword() {
        assert_no_nonzero_codeword_below_the_bound(&binary_narrow_sense(4, 0b10011, 5));

        let prime_base = DenseBchCode::construct(BchSpec::PrimitiveNarrowSense {
            extension: gf25(),
            designed_distance: DesignedDistance::try_from(5).expect("positive"),
        })
        .expect("a valid GF(5) primitive spec");
        assert_no_nonzero_codeword_below_the_bound(&prime_base);

        let extension_base = DenseBchCode::construct(BchSpec::PrimitiveNarrowSense {
            extension: gf81_over_gf9(),
            designed_distance: DesignedDistance::try_from(4).expect("positive"),
        })
        .expect("a valid GF(9) primitive spec");
        assert_no_nonzero_codeword_below_the_bound(&extension_base);
    }

    #[test]
    fn first_root_flavor_witnesses_the_run_it_actually_has() {
        let code = BinaryBchCode::construct(BchSpec::PrimitiveFirstRoot {
            extension: binary_extension(4, 0b10011),
            first_root: RootExponent::from(2),
            designed_distance: DesignedDistance::try_from(5).expect("positive"),
        })
        .expect("a valid primitive first-root spec");

        // Seeds {2, 3, 4, 5} close to {1, 2, 3, 4, 5, 6, 8, 9, 10, 12}, whose
        // longest run starts one exponent below the requested first root.
        let exponents: Vec<u64> = code
            .defining_set()
            .iter()
            .map(|exponent| exponent.get())
            .collect();
        assert_eq!(exponents, vec![1, 2, 3, 4, 5, 6, 8, 9, 10, 12]);
        assert_eq!(code.k(), 5);
        assert_eq!(code.distance_bound().first_root(), Some(RootExponent(1)));
        assert_eq!(code.distance_bound().consecutive_root_count(), 6);
        assert_eq!(code.distance_bound().minimum_distance_lower_bound(), 7);
        assert_eq!(code.correction_radius(), 3);
        assert_construction_is_consistent(&code, 2);
    }

    #[test]
    fn narrow_sense_is_the_first_root_flavor_at_exponent_one() {
        let narrow = binary_narrow_sense(4, 0b10011, 5);
        let explicit = BinaryBchCode::construct(BchSpec::PrimitiveFirstRoot {
            extension: binary_extension(4, 0b10011),
            first_root: RootExponent::from(1),
            designed_distance: DesignedDistance::try_from(5).expect("positive"),
        })
        .expect("a valid primitive first-root spec");

        assert_eq!(narrow, explicit);
    }

    fn binary_non_primitive(
        m: usize,
        modulus: u64,
        length: u64,
        root: RootSelection<Gf2mElement>,
        first_root: u64,
        designed_distance: u64,
    ) -> Result<BinaryBchCode, BchError> {
        BinaryBchCode::construct(BchSpec::NonPrimitiveConsecutive {
            extension: binary_extension(m, modulus),
            length: BchLength::try_from(length)?,
            root,
            first_root: RootExponent::from(first_root),
            designed_distance: DesignedDistance::try_from(designed_distance)?,
        })
    }

    #[test]
    fn non_primitive_construction_derives_the_canonical_order_n_root() {
        // 23 divides |GF(2^11)*| = 2047, and the 2-cyclotomic coset of one
        // modulo 23 holds eleven exponents, so this is the (23, 12) binary
        // Golay code. Its longest run of consecutive exponents is 1, 2, 3, 4.
        let code = binary_non_primitive(11, 0b100000000101, 23, RootSelection::Canonical, 1, 5)
            .expect("a valid non-primitive spec");

        assert_eq!(code.n(), 23);
        assert_eq!(code.k(), 12);
        assert_eq!(code.generator().degree(), Some(11));
        assert_eq!(
            code.defining_set(),
            &root_seeds([1, 2, 3, 4, 6, 8, 9, 12, 13, 16, 18])[..]
        );
        assert_eq!(
            code.distance_bound().first_root(),
            Some(RootExponent::from(1))
        );
        assert_eq!(code.distance_bound().consecutive_root_count(), 4);
        assert_eq!(code.distance_bound().minimum_distance_lower_bound(), 5);
        assert_eq!(code.correction_radius(), 2);
        assert_construction_is_consistent(&code, 2);
    }

    #[test]
    fn the_derived_non_primitive_root_has_exact_order_n() {
        let extension = binary_extension(11, 0b100000000101);
        let length = BchLength::try_from(23).expect("positive");
        let code = binary_non_primitive(11, 0b100000000101, 23, RootSelection::Canonical, 1, 5)
            .expect("a valid non-primitive spec");

        assert_eq!(
            multiplicative_order(&extension, code.root()).expect("a factorable unit group"),
            u128::from(length.get())
        );
    }

    #[test]
    fn a_derived_and_an_explicitly_supplied_canonical_root_agree_over_a_binary_field() {
        for (m, modulus, length) in [(4usize, 0b10011u64, 5u64), (11, 0b100000000101, 23)] {
            let extension = binary_extension(m, modulus);
            let canonical = resolve_root(
                &extension,
                BchLength::try_from(length).expect("positive"),
                &RootSelection::Canonical,
            )
            .expect("a canonical root of exact order n");

            let derived = binary_non_primitive(m, modulus, length, RootSelection::Canonical, 1, 3)
                .expect("a valid derived-root spec");
            let explicit =
                binary_non_primitive(m, modulus, length, RootSelection::Explicit(canonical), 1, 3)
                    .expect("a valid explicit-root spec");

            assert_eq!(derived, explicit, "agreement at length {length}");
        }
    }

    #[test]
    fn a_derived_and_an_explicitly_supplied_canonical_root_agree_over_a_prime_field() {
        let length = BchLength::try_from(12).expect("positive");
        let canonical = resolve_root(&gf25(), length, &RootSelection::Canonical)
            .expect("a canonical order-12 root");

        let derived = DenseBchCode::construct(BchSpec::NonPrimitiveConsecutive {
            extension: gf25(),
            length,
            root: RootSelection::Canonical,
            first_root: RootExponent::from(1),
            designed_distance: DesignedDistance::try_from(5).expect("positive"),
        })
        .expect("a valid derived-root spec");
        let explicit = DenseBchCode::construct(BchSpec::NonPrimitiveConsecutive {
            extension: gf25(),
            length,
            root: RootSelection::Explicit(canonical),
            first_root: RootExponent::from(1),
            designed_distance: DesignedDistance::try_from(5).expect("positive"),
        })
        .expect("a valid explicit-root spec");

        assert_eq!(derived, explicit);
    }

    #[test]
    fn an_explicit_root_outside_the_canonical_frobenius_orbit_builds_its_own_code() {
        // The 22 elements of order 23 in GF(2^11) form two Frobenius orbits.
        // Exponent 5 lies outside the canonical root's orbit, so it names a
        // 23rd root of unity that is not a power of the canonical root under
        // the base-field Frobenius. It builds the other (23, 12) code: the
        // same exponent bookkeeping over a different generator polynomial.
        let extension = binary_extension(11, 0b100000000101);
        let canonical = resolve_root(
            &extension,
            BchLength::try_from(23).expect("positive"),
            &RootSelection::Canonical,
        )
        .expect("a canonical order-23 root");

        let derived = binary_non_primitive(11, 0b100000000101, 23, RootSelection::Canonical, 1, 5)
            .expect("a valid derived-root spec");
        let other = binary_non_primitive(
            11,
            0b100000000101,
            23,
            RootSelection::Explicit(canonical.pow(5)),
            1,
            5,
        )
        .expect("a valid explicit-root spec");

        assert_eq!(other.n(), 23);
        assert_eq!(other.k(), 12);
        assert_eq!(other.defining_set(), derived.defining_set());
        assert_eq!(other.distance_bound(), derived.distance_bound());
        assert_ne!(other.generator(), derived.generator());
        assert_construction_is_consistent(&other, 2);
    }

    #[test]
    fn non_primitive_prime_base_construction_uses_the_shorter_cyclic_length() {
        // The 5-cyclotomic cosets meeting {1, 2, 3, 4} modulo 12 are {1, 5},
        // {2, 10}, {3} and {4, 8}, so the generator has degree seven and the
        // closure extends the requested run to 1..=5.
        let code = DenseBchCode::construct(BchSpec::NonPrimitiveConsecutive {
            extension: gf25(),
            length: BchLength::try_from(12).expect("positive"),
            root: RootSelection::Canonical,
            first_root: RootExponent::from(1),
            designed_distance: DesignedDistance::try_from(5).expect("positive"),
        })
        .expect("a valid GF(5) non-primitive spec");

        assert_eq!(code.n(), 12);
        assert_eq!(code.k(), 5);
        assert_eq!(code.defining_set(), &root_seeds([1, 2, 3, 4, 5, 8, 10])[..]);
        assert_eq!(code.base_field_id(), &Fp::<5>::new(0).field_id());
        assert_eq!(code.distance_bound().consecutive_root_count(), 5);
        assert_eq!(code.distance_bound().minimum_distance_lower_bound(), 6);
        assert_eq!(code.correction_radius(), 2);
        assert_construction_is_consistent(&code, 5);
    }

    #[test]
    fn non_primitive_construction_spans_the_word_boundary_lengths() {
        // 63 and 65 both divide |GF(2^12)*| = 4095. The 2-cyclotomic cosets
        // meeting {1, 2, 3, 4} have six members modulo 63 and twelve modulo
        // 65, so the generators have degree 12 and 24.
        for (length, dimension) in [(63u64, 51usize), (65, 41)] {
            let code =
                binary_non_primitive(12, 0b1000001010011, length, RootSelection::Canonical, 1, 5)
                    .expect("a valid non-primitive spec");

            assert_eq!(code.n(), length as usize, "length {length}");
            assert_eq!(code.k(), dimension, "dimension at length {length}");
            assert_eq!(code.distance_bound().consecutive_root_count(), 4);
            assert_construction_is_consistent(&code, 2);
        }
    }

    #[test]
    fn the_unit_length_is_a_valid_non_primitive_construction() {
        let full_space = binary_non_primitive(4, 0b10011, 1, RootSelection::Canonical, 0, 1)
            .expect("length one requesting no roots is the full-space code");
        assert_eq!(full_space.n(), 1);
        assert_eq!(full_space.k(), 1);
        assert!(full_space.defining_set().is_empty());
        assert_eq!(full_space.distance_bound().first_root(), None);

        let zero_dimensional = binary_non_primitive(4, 0b10011, 1, RootSelection::Canonical, 0, 2)
            .expect("length one requesting its single root is the zero-dimensional code");
        assert_eq!(zero_dimensional.k(), 0);
        assert_eq!(zero_dimensional.generator().degree(), Some(1));
        assert_eq!(zero_dimensional.defining_set(), &root_seeds([0])[..]);
        assert_eq!(
            zero_dimensional.distance_bound().consecutive_root_count(),
            1
        );
    }

    #[test]
    fn non_primitive_boundary_codes_are_constructed_rather_than_rejected() {
        let full_space = binary_non_primitive(4, 0b10011, 5, RootSelection::Canonical, 0, 1)
            .expect("a designed distance of one requests no roots");
        assert_eq!(full_space.n(), 5);
        assert_eq!(full_space.k(), 5);
        assert_eq!(full_space.generator().degree(), Some(0));
        assert!(full_space.defining_set().is_empty());
        assert_eq!(
            full_space.distance_bound().minimum_distance_lower_bound(),
            1
        );

        let zero_dimensional = binary_non_primitive(4, 0b10011, 5, RootSelection::Canonical, 0, 6)
            .expect("a run covering every exponent is the zero-dimensional code");
        assert_eq!(zero_dimensional.k(), 0);
        assert_eq!(zero_dimensional.generator().degree(), Some(5));
        assert!(generator_divides_cyclic_polynomial(&zero_dimensional));
        assert_eq!(zero_dimensional.defining_set().len(), 5);
        assert_eq!(
            zero_dimensional
                .distance_bound()
                .minimum_distance_lower_bound(),
            6
        );
    }

    #[test]
    fn a_non_primitive_length_shortens_the_primitive_code_of_the_same_field() {
        let primitive = binary_narrow_sense(4, 0b10011, 3);
        let non_primitive = binary_non_primitive(4, 0b10011, 5, RootSelection::Canonical, 1, 3)
            .expect("a valid non-primitive spec");

        assert_eq!(primitive.n(), 15);
        assert_eq!(non_primitive.n(), 5);
        assert_ne!(primitive.generator(), non_primitive.generator());
        assert_construction_is_consistent(&non_primitive, 2);
    }

    #[test]
    fn root_seed_sets_derive_the_same_code_from_unclosed_and_closed_input() {
        let unclosed = DenseBchCode::construct(BchSpec::RootSeeds {
            extension: gf25(),
            length: BchLength::try_from(24).expect("positive"),
            root: RootSelection::Canonical,
            seeds: root_seeds([1, 2, 3, 4]),
        })
        .expect("a valid unclosed seed set");
        let closed = DenseBchCode::construct(BchSpec::RootSeeds {
            extension: gf25(),
            length: BchLength::try_from(24).expect("positive"),
            root: RootSelection::Canonical,
            seeds: root_seeds([1, 2, 3, 4, 5, 10, 15, 20]),
        })
        .expect("a valid closed seed set");

        assert_eq!(unclosed, closed);
        assert_construction_is_consistent(&unclosed, 5);
    }

    #[test]
    fn root_seed_witness_uses_the_longest_run_created_by_closure() {
        let code = DenseBchCode::construct(BchSpec::RootSeeds {
            extension: gf25(),
            length: BchLength::try_from(24).expect("positive"),
            root: RootSelection::Canonical,
            seeds: root_seeds(1..=4),
        })
        .expect("a valid GF(5) seed-set spec");

        assert_eq!(
            code.defining_set(),
            &root_seeds([1, 2, 3, 4, 5, 10, 15, 20])[..]
        );
        assert_eq!(
            code.distance_bound().first_root(),
            Some(RootExponent::from(1))
        );
        assert_eq!(code.distance_bound().consecutive_root_count(), 5);
        assert_eq!(code.distance_bound().minimum_distance_lower_bound(), 6);
        assert_eq!(code.correction_radius(), 2);
    }

    #[test]
    fn root_seed_sets_reduce_duplicate_and_out_of_range_representatives() {
        let represented = BinaryBchCode::construct(BchSpec::RootSeeds {
            extension: binary_extension(4, 0b10011),
            length: BchLength::try_from(15).expect("positive"),
            root: RootSelection::Canonical,
            seeds: root_seeds([0, 15, 16, 15]),
        })
        .expect("out-of-range representatives are reduced modulo n");
        let residues = BinaryBchCode::construct(BchSpec::RootSeeds {
            extension: binary_extension(4, 0b10011),
            length: BchLength::try_from(15).expect("positive"),
            root: RootSelection::Canonical,
            seeds: root_seeds([0, 1]),
        })
        .expect("the residue representatives are valid");

        assert_eq!(represented, residues);
    }

    #[test]
    fn root_seed_set_with_the_narrow_sense_range_has_the_same_generator() {
        let narrow = binary_narrow_sense(4, 0b10011, 6);
        let seeded = BinaryBchCode::construct(BchSpec::RootSeeds {
            extension: binary_extension(4, 0b10011),
            length: BchLength::try_from(15).expect("positive"),
            root: RootSelection::Canonical,
            seeds: root_seeds(1..=5),
        })
        .expect("a valid narrow-sense seed range");

        assert_eq!(seeded.generator(), narrow.generator());
        assert_eq!(seeded.defining_set(), narrow.defining_set());
    }

    #[test]
    fn explicit_generator_round_trips_binary_narrow_sense() {
        let extension = binary_extension(4, 0b10011);
        let original = BinaryBchCode::construct(BchSpec::PrimitiveNarrowSense {
            extension: extension.clone(),
            designed_distance: DesignedDistance::try_from(5).expect("positive"),
        })
        .expect("a valid narrow-sense spec");
        let rebuilt = BinaryBchCode::construct(BchSpec::GeneratorPolynomial {
            extension: extension.clone(),
            length: BchLength::try_from(15).expect("positive"),
            generator: lift_generator(&extension, original.generator()),
        })
        .expect("the generated polynomial is valid");

        assert_eq!(rebuilt.generator(), original.generator());
        assert_eq!(rebuilt.defining_set(), original.defining_set());
        assert_eq!(rebuilt.distance_bound(), original.distance_bound());
        assert_eq!(rebuilt, original);
    }

    #[test]
    fn explicit_generator_round_trips_binary_first_root() {
        let extension = binary_extension(4, 0b10011);
        let original = BinaryBchCode::construct(BchSpec::PrimitiveFirstRoot {
            extension: extension.clone(),
            first_root: RootExponent::from(4),
            designed_distance: DesignedDistance::try_from(5).expect("positive"),
        })
        .expect("a valid first-root spec");
        let rebuilt = BinaryBchCode::construct(BchSpec::GeneratorPolynomial {
            extension: extension.clone(),
            length: BchLength::try_from(15).expect("positive"),
            generator: lift_generator(&extension, original.generator()),
        })
        .expect("the generated polynomial is valid");

        assert_eq!(rebuilt, original);
    }

    #[test]
    fn explicit_generator_round_trips_binary_seed_set() {
        let extension = binary_extension(5, 0b100101);
        let original = BinaryBchCode::construct(BchSpec::RootSeeds {
            extension: extension.clone(),
            length: BchLength::try_from(31).expect("positive"),
            root: RootSelection::Canonical,
            seeds: root_seeds([1, 4, 9]),
        })
        .expect("a valid binary seed-set spec");
        let rebuilt = BinaryBchCode::construct(BchSpec::GeneratorPolynomial {
            extension: extension.clone(),
            length: BchLength::try_from(31).expect("positive"),
            generator: lift_generator(&extension, original.generator()),
        })
        .expect("the generated polynomial is valid");

        assert_eq!(rebuilt, original);
    }

    #[test]
    fn explicit_generator_round_trips_nonbinary_narrow_sense() {
        let extension = gf25();
        let original = DenseBchCode::construct(BchSpec::PrimitiveNarrowSense {
            extension: extension.clone(),
            designed_distance: DesignedDistance::try_from(5).expect("positive"),
        })
        .expect("a valid GF(5) narrow-sense spec");
        let rebuilt = DenseBchCode::construct(BchSpec::GeneratorPolynomial {
            extension: extension.clone(),
            length: BchLength::try_from(24).expect("positive"),
            generator: lift_generator(&extension, original.generator()),
        })
        .expect("the generated polynomial is valid");

        assert_eq!(rebuilt, original);
    }

    #[test]
    fn explicit_generator_round_trips_nonbinary_seed_set() {
        let extension = gf25();
        let original = DenseBchCode::construct(BchSpec::RootSeeds {
            extension: extension.clone(),
            length: BchLength::try_from(24).expect("positive"),
            root: RootSelection::Canonical,
            seeds: root_seeds([1, 3, 7]),
        })
        .expect("a valid GF(5) seed-set spec");
        let generator = lift_generator(&extension, original.generator());
        let rebuilt = DenseBchCode::construct(BchSpec::GeneratorPolynomial {
            extension: extension.clone(),
            length: BchLength::try_from(24).expect("positive"),
            generator,
        })
        .expect("the generated polynomial is valid");

        assert_eq!(rebuilt, original);
    }

    #[test]
    fn explicit_generator_accepts_the_full_space_and_zero_dimensional_boundaries() {
        let extension = binary_extension(4, 0b10011);
        let full_space = BinaryBchCode::construct(BchSpec::GeneratorPolynomial {
            extension: extension.clone(),
            length: BchLength::try_from(15).expect("positive"),
            generator: FieldPoly::one_like(&extension.ext_zero()),
        })
        .expect("one is the full-space generator");
        assert_eq!(full_space.k(), 15);
        assert!(full_space.defining_set().is_empty());
        assert_eq!(full_space.distance_bound().first_root(), None);

        let cyclic = FieldPoly::x_pow_minus_one(&extension.ext_zero(), 15);
        let zero_dimensional = BinaryBchCode::construct(BchSpec::GeneratorPolynomial {
            extension,
            length: BchLength::try_from(15).expect("positive"),
            generator: cyclic,
        })
        .expect("x^n - 1 is the zero-dimensional generator");
        assert_eq!(zero_dimensional.k(), 0);
        assert_eq!(zero_dimensional.defining_set().len(), 15);
        assert_eq!(
            zero_dimensional.distance_bound().consecutive_root_count(),
            15
        );
        assert_eq!(
            zero_dimensional.distance_bound().first_root(),
            Some(RootExponent(0))
        );
    }

    #[test]
    fn the_witnessed_run_is_present_and_maximal_in_the_defining_set() {
        for (m, modulus, designed_distance) in [
            (4usize, 0b10011u64, 3u64),
            (4, 0b10011, 5),
            (5, 0b100101, 7),
        ] {
            assert_witnessed_run_is_maximal(&binary_narrow_sense(m, modulus, designed_distance));
        }
    }

    #[test]
    fn a_designed_distance_of_one_yields_the_full_space_code() {
        let code = binary_narrow_sense(4, 0b10011, 1);

        assert_eq!(code.n(), 15);
        assert_eq!(code.k(), 15);
        assert_eq!(code.generator().degree(), Some(0));
        assert!(code.defining_set().is_empty());
        assert_eq!(code.distance_bound().first_root(), None);
        assert_eq!(code.distance_bound().consecutive_root_count(), 0);
        assert_eq!(code.distance_bound().minimum_distance_lower_bound(), 1);
        assert_eq!(code.correction_radius(), 0);
    }

    #[test]
    fn a_full_defining_set_yields_the_zero_dimensional_code() {
        let code = binary_narrow_sense(4, 0b10011, 16);

        assert_eq!(code.k(), 0);
        assert_eq!(code.generator().degree(), Some(15));
        assert!(generator_divides_cyclic_polynomial(&code));
        assert_eq!(code.defining_set().len(), 15);
        assert_eq!(code.distance_bound().first_root(), Some(RootExponent(0)));
        assert_eq!(code.distance_bound().consecutive_root_count(), 15);
        assert_eq!(code.distance_bound().minimum_distance_lower_bound(), 16);
        assert_eq!(code.correction_radius(), 7);
    }

    #[test]
    fn an_empty_root_seed_set_yields_the_full_space_code() {
        let code = BinaryBchCode::construct(BchSpec::RootSeeds {
            extension: binary_extension(4, 0b10011),
            length: BchLength::try_from(15).expect("positive"),
            root: RootSelection::Canonical,
            seeds: root_seeds(Vec::<u64>::new()),
        })
        .expect("an empty seed set is the full-space code");

        assert_eq!(code.n(), 15);
        assert_eq!(code.k(), 15);
        assert_eq!(code.generator().degree(), Some(0));
        assert!(code.defining_set().is_empty());
        assert_eq!(code.distance_bound().first_root(), None);
        assert_eq!(code.distance_bound().consecutive_root_count(), 0);
        assert_eq!(code.distance_bound().minimum_distance_lower_bound(), 1);
        assert_eq!(code.correction_radius(), 0);
    }

    #[test]
    fn a_complete_root_seed_set_yields_the_zero_dimensional_code() {
        let code = BinaryBchCode::construct(BchSpec::RootSeeds {
            extension: binary_extension(4, 0b10011),
            length: BchLength::try_from(15).expect("positive"),
            root: RootSelection::Canonical,
            seeds: root_seeds(0..15),
        })
        .expect("a complete seed set is the zero-dimensional code");

        assert_eq!(code.n(), 15);
        assert_eq!(code.k(), 0);
        assert_eq!(code.generator().degree(), Some(15));
        assert_eq!(
            code.defining_set(),
            &(0..15).map(RootExponent::from).collect::<Vec<_>>()[..]
        );
        assert!(generator_divides_cyclic_polynomial(&code));
        assert_eq!(
            code.distance_bound().first_root(),
            Some(RootExponent::from(0))
        );
        assert_eq!(code.distance_bound().consecutive_root_count(), 15);
        assert_eq!(code.distance_bound().minimum_distance_lower_bound(), 16);
        assert_eq!(code.correction_radius(), 7);
    }

    #[test]
    fn an_explicit_generator_from_another_field_presentation_is_rejected() {
        let extension = binary_extension(4, 0b10011);
        let wrong_field = Gf2mField::new(4, 0b11001).element(1);
        let error = BinaryBchCode::construct(BchSpec::GeneratorPolynomial {
            extension,
            length: BchLength::try_from(15).expect("positive"),
            generator: FieldPoly::new(vec![wrong_field]),
        })
        .expect_err("the generator must use the extension presentation");

        assert!(matches!(
            error,
            BchError::Field(FieldError::IdentityMismatch { .. })
        ));
    }

    #[test]
    fn an_explicit_generator_with_a_nonbase_coefficient_is_rejected() {
        let extension = binary_extension(4, 0b10011);
        let length = BchLength::try_from(15).expect("positive");
        let root = resolve_root(&extension, length, &RootSelection::Canonical)
            .expect("a canonical order-15 root");
        let error = BinaryBchCode::construct(BchSpec::GeneratorPolynomial {
            extension: extension.clone(),
            length,
            generator: FieldPoly::new(vec![root, extension.ext_one()]),
        })
        .expect_err("the constant coefficient is outside GF(2)");

        assert_eq!(error, BchError::GeneratorCoefficientNotInBase { index: 0 });
    }

    #[test]
    fn an_explicit_generator_that_is_not_a_cyclic_divisor_is_rejected() {
        let extension = binary_extension(4, 0b10011);
        let error = BinaryBchCode::construct(BchSpec::GeneratorPolynomial {
            extension: extension.clone(),
            length: BchLength::try_from(15).expect("positive"),
            generator: FieldPoly::new(vec![extension.ext_zero(), extension.ext_one()]),
        })
        .expect_err("x does not divide x^15 - 1");

        assert_eq!(
            error,
            BchError::GeneratorNotDivisorOfCyclicPolynomial { length: 15 }
        );
    }

    #[test]
    fn degenerate_explicit_generators_are_rejected_with_typed_errors() {
        let extension = binary_extension(4, 0b10011);
        let length = BchLength::try_from(15).expect("positive");
        let zero = BinaryBchCode::construct(BchSpec::GeneratorPolynomial {
            extension: extension.clone(),
            length,
            generator: FieldPoly::zero_like(&extension.ext_zero()),
        })
        .expect_err("the zero polynomial is not a generator");
        assert_eq!(zero, BchError::GeneratorPolynomialZero);

        let nonmonic = BinaryBchCode::construct(BchSpec::GeneratorPolynomial {
            extension: extension.clone(),
            length,
            generator: FieldPoly::constant(extension.ext_zero()),
        })
        .expect_err("a zero leading coefficient is not a monic generator");
        assert_eq!(nonmonic, BchError::GeneratorPolynomialZero);

        let extension = gf25();
        let nonmonic_lead = extension.ext_one() + extension.ext_one();
        let nonmonic = DenseBchCode::construct(BchSpec::GeneratorPolynomial {
            extension: extension.clone(),
            length: BchLength::try_from(24).expect("positive"),
            generator: FieldPoly::new(vec![extension.ext_one(), nonmonic_lead]),
        })
        .expect_err("a nonzero leading coefficient must still be one");
        assert_eq!(nonmonic, BchError::GeneratorPolynomialNotMonic);
    }

    #[test]
    fn a_designed_distance_above_the_length_bound_is_rejected() {
        let error = BinaryBchCode::construct(BchSpec::PrimitiveNarrowSense {
            extension: binary_extension(4, 0b10011),
            designed_distance: DesignedDistance::try_from(17).expect("positive"),
        })
        .expect_err("delta must not exceed n + 1");

        assert_eq!(
            error,
            BchError::DesignedDistanceOutOfRange {
                designed_distance: 17,
                length: 15,
            }
        );
    }

    #[test]
    fn a_first_root_outside_the_residue_range_is_rejected() {
        let error = BinaryBchCode::construct(BchSpec::PrimitiveFirstRoot {
            extension: binary_extension(4, 0b10011),
            first_root: RootExponent::from(15),
            designed_distance: DesignedDistance::try_from(3).expect("positive"),
        })
        .expect_err("the exponent range is 0..n");

        assert_eq!(
            error,
            BchError::RootExponentOutOfRange {
                exponent: 15,
                length: 15,
            }
        );
    }

    #[test]
    fn zero_valued_semantic_inputs_are_rejected_at_conversion() {
        assert_eq!(
            BchLength::try_from(0).expect_err("zero is not a length"),
            BchError::InvalidLength { length: 0 }
        );
        assert_eq!(
            DesignedDistance::try_from(0).expect_err("zero is not a designed distance"),
            BchError::InvalidDesignedDistance {
                designed_distance: 0
            }
        );
    }

    #[test]
    fn a_length_sharing_a_factor_with_the_characteristic_is_rejected() {
        let six = BchLength::try_from(6).expect("positive");
        assert_eq!(
            validate_length_coprime_to_characteristic(2, six).expect_err("gcd(6, 2) is two"),
            BchError::LengthNotCoprimeToCharacteristic {
                length: 6,
                characteristic: 2,
            }
        );

        let fifteen = BchLength::try_from(15).expect("positive");
        assert!(validate_length_coprime_to_characteristic(2, fifteen).is_ok());
    }

    #[test]
    fn a_length_that_does_not_divide_the_unit_group_is_rejected() {
        let extension = binary_extension(4, 0b10011);
        let seven = BchLength::try_from(7).expect("positive");

        assert_eq!(
            validate_length_divides_unit_group(&extension, seven)
                .expect_err("7 does not divide 15"),
            BchError::LengthDoesNotDivideUnitGroup {
                length: 7,
                unit_group_order: 15,
            }
        );
    }

    #[test]
    fn an_explicit_root_of_the_wrong_order_is_rejected() {
        let extension = binary_extension(4, 0b10011);
        let length = BchLength::try_from(15).expect("positive");
        let generator = resolve_root(&extension, length, &RootSelection::Canonical)
            .expect("a canonical order-15 root");

        let error = resolve_root(
            &extension,
            length,
            &RootSelection::Explicit(generator.pow(3)),
        )
        .expect_err("the cube of a primitive element has order five");

        assert_eq!(
            error,
            BchError::RootOrderMismatch {
                expected: 15,
                actual: 5,
            }
        );

        let extension = binary_extension(4, 0b10011);
        let other: Gf2mElement = Gf2mField::new(4, 0b11001).element(2);
        let error = BinaryBchCode::construct(BchSpec::RootSeeds {
            extension,
            length,
            root: RootSelection::Explicit(other),
            seeds: root_seeds([1]),
        })
        .expect_err("the seed-set root must belong to the extension witness");

        assert!(matches!(
            error,
            BchError::Field(FieldError::IdentityMismatch { .. })
        ));
    }

    #[test]
    fn an_explicit_root_from_another_presentation_is_rejected() {
        let extension = binary_extension(4, 0b10011);
        let other: Gf2mElement = Gf2mField::new(4, 0b11001).element(2);
        let length = BchLength::try_from(15).expect("positive");

        let error = resolve_root(&extension, length, &RootSelection::Explicit(other))
            .expect_err("a different defining polynomial is a different field");

        assert!(matches!(
            error,
            BchError::Field(FieldError::IdentityMismatch { .. })
        ));
    }

    #[test]
    fn an_explicit_canonical_root_resolves_to_the_derived_one() {
        let extension = binary_extension(4, 0b10011);
        let length = BchLength::try_from(15).expect("positive");
        let canonical = resolve_root(&extension, length, &RootSelection::Canonical)
            .expect("a canonical order-15 root");
        let explicit = resolve_root(
            &extension,
            length,
            &RootSelection::Explicit(canonical.clone()),
        )
        .expect("the canonical root has exact order 15");

        assert_eq!(canonical, explicit);
    }

    #[test]
    fn a_non_primitive_root_of_the_wrong_order_is_rejected() {
        let extension = binary_extension(4, 0b10011);
        let primitive_root = resolve_root(
            &extension,
            BchLength::try_from(15).expect("positive"),
            &RootSelection::Canonical,
        )
        .expect("a canonical order-15 root");

        let error = binary_non_primitive(
            4,
            0b10011,
            5,
            RootSelection::Explicit(primitive_root.clone()),
            1,
            3,
        )
        .expect_err("a primitive element does not have order five");
        assert_eq!(
            error,
            BchError::RootOrderMismatch {
                expected: 5,
                actual: 15,
            }
        );

        let error = binary_non_primitive(
            4,
            0b10011,
            5,
            RootSelection::Explicit(primitive_root.pow(5)),
            1,
            3,
        )
        .expect_err("the fifth power of a primitive element has order three");
        assert_eq!(
            error,
            BchError::RootOrderMismatch {
                expected: 5,
                actual: 3,
            }
        );
    }

    #[test]
    fn a_non_primitive_root_from_another_presentation_is_rejected() {
        let other: Gf2mElement = Gf2mField::new(4, 0b11001).element(2);
        let error = binary_non_primitive(4, 0b10011, 5, RootSelection::Explicit(other), 1, 3)
            .expect_err("a different defining polynomial is a different field");

        assert!(matches!(
            error,
            BchError::Field(FieldError::IdentityMismatch { .. })
        ));
    }

    #[test]
    fn a_non_primitive_length_sharing_a_factor_with_the_characteristic_is_rejected() {
        let error = binary_non_primitive(12, 0b1000001010011, 64, RootSelection::Canonical, 1, 3)
            .expect_err("gcd(64, 2) is not one");
        assert_eq!(
            error,
            BchError::LengthNotCoprimeToCharacteristic {
                length: 64,
                characteristic: 2,
            }
        );

        let error = DenseBchCode::construct(BchSpec::NonPrimitiveConsecutive {
            extension: gf25(),
            length: BchLength::try_from(10).expect("positive"),
            root: RootSelection::Canonical,
            first_root: RootExponent::from(1),
            designed_distance: DesignedDistance::try_from(3).expect("positive"),
        })
        .expect_err("gcd(10, 5) is not one");
        assert_eq!(
            error,
            BchError::LengthNotCoprimeToCharacteristic {
                length: 10,
                characteristic: 5,
            }
        );
    }

    #[test]
    fn a_non_primitive_length_that_does_not_divide_the_unit_group_is_rejected() {
        let error = binary_non_primitive(4, 0b10011, 7, RootSelection::Canonical, 1, 3)
            .expect_err("7 does not divide 15");

        assert_eq!(
            error,
            BchError::LengthDoesNotDivideUnitGroup {
                length: 7,
                unit_group_order: 15,
            }
        );
    }

    #[test]
    fn the_primitive_length_is_rejected_by_the_non_primitive_variant() {
        let error = binary_non_primitive(4, 0b10011, 15, RootSelection::Canonical, 1, 3)
            .expect_err("15 is the primitive length of GF(2^4)");

        assert_eq!(
            error,
            BchError::LengthNotProperlyNonPrimitive {
                length: 15,
                unit_group_order: 15,
            }
        );
    }

    #[test]
    fn non_primitive_exponent_and_designed_distance_ranges_use_the_shorter_length() {
        let error = binary_non_primitive(4, 0b10011, 5, RootSelection::Canonical, 5, 3)
            .expect_err("the exponent range is 0..n");
        assert_eq!(
            error,
            BchError::RootExponentOutOfRange {
                exponent: 5,
                length: 5,
            }
        );

        let error = binary_non_primitive(4, 0b10011, 5, RootSelection::Canonical, 1, 7)
            .expect_err("delta must not exceed n + 1");
        assert_eq!(
            error,
            BchError::DesignedDistanceOutOfRange {
                designed_distance: 7,
                length: 5,
            }
        );
    }

    #[test]
    fn root_seed_sets_reuse_typed_explicit_root_validation() {
        let extension = binary_extension(4, 0b10011);
        let length = BchLength::try_from(15).expect("positive");
        let canonical = resolve_root(&extension, length, &RootSelection::Canonical)
            .expect("a canonical order-15 root");

        let error = BinaryBchCode::construct(BchSpec::RootSeeds {
            extension,
            length,
            root: RootSelection::Explicit(canonical.pow(3)),
            seeds: root_seeds([1]),
        })
        .expect_err("the explicit seed-set root must have exact order n");

        assert_eq!(
            error,
            BchError::RootOrderMismatch {
                expected: 15,
                actual: 5,
            }
        );
    }

    #[test]
    fn constructed_codes_satisfy_the_block_code_laws() {
        let packed = binary_narrow_sense(4, 0b10011, 5);
        assert!(BlockCode::k(&packed) <= BlockCode::n(&packed));
        assert_eq!(
            BlockCode::redundancy(&packed),
            packed.generator().degree().expect("a nonzero generator")
        );
        assert_eq!(packed.symbol_field_id(), *packed.base_field_id());

        let dense = DenseBchCode::construct(BchSpec::PrimitiveNarrowSense {
            extension: gf25(),
            designed_distance: DesignedDistance::try_from(3).expect("positive"),
        })
        .expect("a valid GF(5) primitive spec");
        assert!(BlockCode::k(&dense) <= BlockCode::n(&dense));
        assert_eq!(
            BlockCode::redundancy(&dense),
            dense.generator().degree().expect("a nonzero generator")
        );
        assert_eq!(dense.symbol_field_id(), *dense.base_field_id());
    }

    /// Draws a valid binary primitive request as
    /// `(m, primitive polynomial, first root, designed distance)`.
    ///
    /// The exponent and the designed distance are drawn inside the ranges the
    /// derived length admits, so every generated triple is accepted and the
    /// suite tests derivation rather than rejection. Both boundary requests,
    /// `delta = 1` and `delta = n + 1`, are inside the drawn range.
    fn binary_requests() -> impl Strategy<Value = (usize, u64, u64, u64)> {
        prop_oneof![
            Just((3usize, 0b1011u64)),
            Just((4, 0b10011)),
            Just((5, 0b100101)),
            Just((6, 0b1000011)),
        ]
        .prop_flat_map(|(m, modulus)| {
            let length = (1u64 << m) - 1;
            (Just(m), Just(modulus), 0..length, 1..=length + 1)
        })
    }

    /// Draws arbitrary binary seed sets, including duplicates and
    /// out-of-range representatives, for small valid cyclic lengths.
    fn binary_seed_requests() -> impl Strategy<Value = (usize, u64, Vec<u64>)> {
        prop_oneof![
            Just((3usize, 0b1011u64)),
            Just((4, 0b10011)),
            Just((5, 0b100101)),
        ]
        .prop_flat_map(|(m, modulus)| {
            let length = (1u64 << m) - 1;
            (
                Just(m),
                Just(modulus),
                prop::collection::vec(0u64..(2 * length), 0..=2 * length as usize),
            )
        })
    }

    /// Draws a valid binary non-primitive request as
    /// `(m, primitive polynomial, length, first root, designed distance)`.
    ///
    /// Each drawn length is a proper divisor of the field's primitive length,
    /// and the exponent and designed distance stay inside the ranges that
    /// length admits, so every generated request is accepted.
    fn binary_non_primitive_requests() -> impl Strategy<Value = (usize, u64, u64, u64, u64)> {
        prop_oneof![
            Just((4usize, 0b10011u64, 3u64)),
            Just((4, 0b10011, 5)),
            Just((6, 0b1000011, 7)),
            Just((6, 0b1000011, 9)),
            Just((6, 0b1000011, 21)),
        ]
        .prop_flat_map(|(m, modulus, length)| {
            (
                Just(m),
                Just(modulus),
                Just(length),
                0..length,
                1..=length + 1,
            )
        })
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(24))]

        #[test]
        fn prop_non_primitive_construction_is_internally_consistent(
            (m, modulus, length, first_root, designed_distance)
                in binary_non_primitive_requests(),
        ) {
            let code = binary_non_primitive(
                m,
                modulus,
                length,
                RootSelection::Canonical,
                first_root,
                designed_distance,
            )
            .expect("a valid non-primitive spec");

            prop_assert_eq!(code.n(), length as usize);
            assert_construction_is_consistent(&code, 2);
        }

        #[test]
        fn prop_non_primitive_root_conventions_agree_on_the_canonical_root(
            (m, modulus, length, first_root, designed_distance)
                in binary_non_primitive_requests(),
        ) {
            let canonical = resolve_root(
                &binary_extension(m, modulus),
                BchLength::try_from(length).expect("positive"),
                &RootSelection::Canonical,
            )
            .expect("a canonical root of exact order n");

            let derived = binary_non_primitive(
                m,
                modulus,
                length,
                RootSelection::Canonical,
                first_root,
                designed_distance,
            )
            .expect("a valid derived-root spec");
            let explicit = binary_non_primitive(
                m,
                modulus,
                length,
                RootSelection::Explicit(canonical),
                first_root,
                designed_distance,
            )
            .expect("a valid explicit-root spec");

            prop_assert_eq!(derived, explicit);
        }

        #[test]
        fn prop_binary_construction_is_internally_consistent(
            (m, modulus, first_root, designed_distance) in binary_requests(),
        ) {
            let code = BinaryBchCode::construct(BchSpec::PrimitiveFirstRoot {
                extension: binary_extension(m, modulus),
                first_root: RootExponent::from(first_root),
                designed_distance: DesignedDistance::try_from(designed_distance)
                    .expect("positive"),
            })
            .expect("a valid primitive first-root spec");

            assert_construction_is_consistent(&code, 2);
        }

        #[test]
        fn prop_prime_base_construction_is_internally_consistent(
            first_root in 0u64..24,
            designed_distance in 1u64..=25,
        ) {
            let code = DenseBchCode::construct(BchSpec::PrimitiveFirstRoot {
                extension: gf25(),
                first_root: RootExponent::from(first_root),
                designed_distance: DesignedDistance::try_from(designed_distance)
                    .expect("positive"),
            })
            .expect("a valid GF(5) primitive first-root spec");

            assert_construction_is_consistent(&code, 5);
        }

        #[test]
        fn prop_root_seed_construction_is_internally_consistent(
            (m, modulus, seeds) in binary_seed_requests(),
        ) {
            let code = BinaryBchCode::construct(BchSpec::RootSeeds {
                extension: binary_extension(m, modulus),
                length: BchLength::try_from((1u64 << m) - 1).expect("positive"),
                root: RootSelection::Canonical,
                seeds: root_seeds(seeds),
            })
            .expect("a valid binary seed-set spec");

            assert_construction_is_consistent(&code, 2);
        }

        #[test]
        fn prop_explicit_generators_round_trip_random_seed_sets(
            (m, modulus, seeds) in binary_seed_requests(),
        ) {
            let extension = binary_extension(m, modulus);
            let code = BinaryBchCode::construct(BchSpec::RootSeeds {
                extension: extension.clone(),
                length: BchLength::try_from((1u64 << m) - 1).expect("positive"),
                root: RootSelection::Canonical,
                seeds: root_seeds(seeds),
            })
            .expect("a valid binary seed-set spec");
            let rebuilt = BinaryBchCode::construct(BchSpec::GeneratorPolynomial {
                extension: extension.clone(),
                length: BchLength::try_from((1u64 << m) - 1).expect("positive"),
                generator: lift_generator(&extension, code.generator()),
            })
            .expect("a generated polynomial is valid");

            prop_assert_eq!(rebuilt, code);
        }
    }
}

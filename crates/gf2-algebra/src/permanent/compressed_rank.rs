//! Exact compressed-state propagation for three-column permanental rank.
//!
//! # Compressed state
//!
//! With the symmetric bilinear contraction
//! `phi(u, v) = (u2*v3 + u3*v2, u1*v3 + u3*v1, u1*v2 + u2*v1)`, the identity
//! `per(u, v, x) = phi(u, v) dot x` holds. A valid row prefix is summarised by
//! its row span `U` and the span `V` of contractions of distinct prefix rows:
//! an appended row `x` is valid exactly when it lies in `V`'s orthogonal
//! complement, and the successor is `U' = U + <x>`, `V' = V + phi(U, x)`.
//! [`CompressedTransitionTable`] groups the admissible rows by successor and
//! propagates exact prefix counts along those edges.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::hash::{Hash, Hasher};
use std::marker::PhantomData;

use gf2_core::field::ConstField;
use gf2_core::gfp::Fp;
use num_bigint::BigUint;

use super::ExactProbability;

/// Version byte for canonical subspace and state encodings.
pub const CANONICAL_ENCODING_VERSION: u8 = 1;

/// Domain-separation byte fed before a canonical subspace hash key.
pub const CANONICAL_SUBSPACE_HASH_DOMAIN: u8 = b'S';

const SUBSPACE_KEY_LEN: usize = 10;
const SUBSPACE_ENCODING_LEN: usize = 12;
const STATE_ENCODING_LEN: usize = 22;

mod sealed {
    pub trait Sealed {}

    impl Sealed for gf2_core::gfp::Fp<3> {}
    impl Sealed for gf2_core::gfp::Fp<5> {}
    impl Sealed for gf2_core::gfp::Fp<7> {}
}

/// A prime field supported by the compressed three-column recurrence.
///
/// The trait is sealed: its complete implementation set is `Fp<3>`, `Fp<5>`,
/// and `Fp<7>`. This keeps the state encoding's one-byte field identity and
/// the exhaustive validation domain closed.
pub trait SupportedPrimeField: sealed::Sealed + ConstField {
    /// Prime field order as its canonical one-byte identity.
    const ORDER: u8;

    /// Constructs a field element from a canonical residue.
    ///
    /// Returns `None` rather than reducing when `residue >= Self::ORDER`.
    fn from_residue(residue: u8) -> Option<Self>;

    /// Returns the canonical residue in `0..Self::ORDER`.
    fn residue(self) -> u8;
}

macro_rules! impl_supported_field {
    ($order:literal) => {
        impl SupportedPrimeField for Fp<$order> {
            const ORDER: u8 = $order;

            fn from_residue(residue: u8) -> Option<Self> {
                (residue < Self::ORDER).then(|| Self::new(u64::from(residue)))
            }

            fn residue(self) -> u8 {
                self.value() as u8
            }
        }
    };
}

impl_supported_field!(3);
impl_supported_field!(5);
impl_supported_field!(7);

/// A residue byte that is no element of the field.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ResidueOutOfField {
    /// The rejected byte.
    pub residue: u8,
    /// The field order, which exceeds every canonical residue.
    pub order: u8,
}

impl fmt::Display for ResidueOutOfField {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "residue {} is outside the field of order {}",
            self.residue, self.order
        )
    }
}

impl std::error::Error for ResidueOutOfField {}

/// A canonical three-coordinate vector over a supported prime field.
///
/// Coordinates are stored as their unique residues. Construction rejects an
/// out-of-field byte rather than silently reducing it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Vector3<F: SupportedPrimeField> {
    residues: [u8; 3],
    field: PhantomData<F>,
}

impl<F: SupportedPrimeField> PartialOrd for Vector3<F> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl<F: SupportedPrimeField> Ord for Vector3<F> {
    fn cmp(&self, other: &Self) -> Ordering {
        self.residues.cmp(&other.residues)
    }
}

impl<F: SupportedPrimeField> Hash for Vector3<F> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        state.write(&self.residues);
    }
}

impl<F: SupportedPrimeField> Vector3<F> {
    /// Constructs a vector from canonical residues.
    ///
    /// # Errors
    ///
    /// Returns [`ResidueOutOfField`] with the first residue that is at least
    /// the field order.
    pub fn from_residues(residues: [u8; 3]) -> Result<Self, ResidueOutOfField> {
        if let Some(&invalid) = residues.iter().find(|&&residue| residue >= F::ORDER) {
            return Err(ResidueOutOfField {
                residue: invalid,
                order: F::ORDER,
            });
        }
        Ok(Self::from_canonical(residues))
    }

    const fn from_canonical(residues: [u8; 3]) -> Self {
        Self {
            residues,
            field: PhantomData,
        }
    }

    /// Constructs a vector from field elements.
    #[must_use]
    pub fn from_elements(elements: [F; 3]) -> Self {
        Self::from_canonical(elements.map(F::residue))
    }

    /// Returns the canonical residue coordinates.
    #[must_use]
    pub const fn residues(self) -> [u8; 3] {
        self.residues
    }

    /// Returns the coordinates as field elements.
    #[must_use]
    pub fn elements(self) -> [F; 3] {
        self.residues
            .map(|residue| F::from_residue(residue).expect("stored residues are canonical"))
    }
}

/// Failure to decode a canonical subspace byte representation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CanonicalSubspaceDecodeError {
    /// The byte slice is not the exact 12-byte representation.
    WrongLength {
        /// Required byte length.
        expected: usize,
        /// Supplied byte length.
        actual: usize,
    },
    /// The representation uses an unknown version byte.
    UnsupportedVersion(u8),
    /// The encoded field does not match the type-level field.
    WrongField {
        /// Type-level field order.
        expected: u8,
        /// Encoded field-order byte.
        actual: u8,
    },
    /// The encoded dimension is greater than three.
    InvalidDimension(u8),
    /// One basis entry is not a canonical field residue.
    InvalidResidue(u8),
    /// A row after the declared dimension is not all zero.
    NonzeroPadding,
    /// The encoded basis is not already the unique RREF basis.
    NonCanonicalBasis,
}

impl fmt::Display for CanonicalSubspaceDecodeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WrongLength { expected, actual } => {
                write!(formatter, "expected {expected} bytes, received {actual}")
            }
            Self::UnsupportedVersion(version) => {
                write!(
                    formatter,
                    "unsupported canonical encoding version {version}"
                )
            }
            Self::WrongField { expected, actual } => {
                write!(
                    formatter,
                    "expected field order {expected}, received {actual}"
                )
            }
            Self::InvalidDimension(dimension) => {
                write!(formatter, "subspace dimension {dimension} exceeds three")
            }
            Self::InvalidResidue(residue) => {
                write!(formatter, "basis residue {residue} is outside the field")
            }
            Self::NonzeroPadding => formatter.write_str("unused basis rows must be zero"),
            Self::NonCanonicalBasis => formatter.write_str("basis is not canonical RREF"),
        }
    }
}

impl std::error::Error for CanonicalSubspaceDecodeError {}

/// A subspace of `F^3` in its unique reduced-row-echelon representation.
///
/// Identity, ordering, hashing, and encoding all use the key consisting of the
/// dimension followed by the row-major padded `3 x 3` RREF basis.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CanonicalSubspace<F: SupportedPrimeField> {
    dimension: u8,
    basis: [[u8; 3]; 3],
    field: PhantomData<F>,
}

impl<F: SupportedPrimeField> PartialOrd for CanonicalSubspace<F> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl<F: SupportedPrimeField> Ord for CanonicalSubspace<F> {
    fn cmp(&self, other: &Self) -> Ordering {
        self.dimension
            .cmp(&other.dimension)
            .then_with(|| self.basis.as_flattened().cmp(other.basis.as_flattened()))
    }
}

impl<F: SupportedPrimeField> Hash for CanonicalSubspace<F> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        state.write_u8(CANONICAL_SUBSPACE_HASH_DOMAIN);
        state.write_u8(F::ORDER);
        state.write(&self.key_bytes());
    }
}

impl<F: SupportedPrimeField> CanonicalSubspace<F> {
    /// Returns the zero subspace.
    #[must_use]
    pub const fn zero() -> Self {
        Self {
            dimension: 0,
            basis: [[0; 3]; 3],
            field: PhantomData,
        }
    }

    /// Returns the span of `vectors`, normalized to unique RREF.
    ///
    /// # Complexity
    ///
    /// `O(v)` storage and `O(v)` fixed-width row operations for `v` input
    /// vectors; the ambient dimension is the constant three.
    #[must_use]
    pub fn from_vectors(vectors: &[Vector3<F>]) -> Self {
        Self::zero().extended(vectors.iter().map(|vector| vector.elements()))
    }

    /// Returns the subspace dimension.
    #[must_use]
    pub const fn dimension(&self) -> usize {
        self.dimension as usize
    }

    /// Returns the padded row-major canonical RREF basis residues.
    #[must_use]
    pub const fn basis_residues(&self) -> [[u8; 3]; 3] {
        self.basis
    }

    /// Returns the unpadded canonical RREF basis as field vectors.
    #[must_use]
    pub fn basis_vectors(&self) -> Vec<Vector3<F>> {
        self.rows().collect()
    }

    /// The pivot column of each basis row.
    fn pivots(&self) -> impl Iterator<Item = usize> + '_ {
        self.basis[..self.dimension()].iter().map(|row| {
            row.iter()
                .position(|&residue| residue != 0)
                .expect("canonical basis rows are nonzero")
        })
    }

    fn rows(&self) -> impl Iterator<Item = Vector3<F>> + '_ {
        self.basis[..self.dimension()]
            .iter()
            .map(|&row| Vector3::from_canonical(row))
    }

    /// Returns the stable key: dimension followed by nine padded basis bytes.
    #[must_use]
    pub fn key_bytes(&self) -> [u8; SUBSPACE_KEY_LEN] {
        let mut key = [0; SUBSPACE_KEY_LEN];
        key[0] = self.dimension;
        key[1..].copy_from_slice(self.basis.as_flattened());
        key
    }

    /// Returns version, field order, and the stable subspace key.
    #[must_use]
    pub fn to_canonical_bytes(&self) -> [u8; SUBSPACE_ENCODING_LEN] {
        let mut bytes = [0; SUBSPACE_ENCODING_LEN];
        bytes[0] = CANONICAL_ENCODING_VERSION;
        bytes[1] = F::ORDER;
        bytes[2..].copy_from_slice(&self.key_bytes());
        bytes
    }

    /// Decodes and validates a canonical subspace representation.
    ///
    /// Wrong versions and fields, noncanonical residues, nonzero padding, and
    /// any basis that would change under RREF normalization are rejected.
    pub fn from_canonical_bytes(bytes: &[u8]) -> Result<Self, CanonicalSubspaceDecodeError> {
        if bytes.len() != SUBSPACE_ENCODING_LEN {
            return Err(CanonicalSubspaceDecodeError::WrongLength {
                expected: SUBSPACE_ENCODING_LEN,
                actual: bytes.len(),
            });
        }
        if bytes[0] != CANONICAL_ENCODING_VERSION {
            return Err(CanonicalSubspaceDecodeError::UnsupportedVersion(bytes[0]));
        }
        if bytes[1] != F::ORDER {
            return Err(CanonicalSubspaceDecodeError::WrongField {
                expected: F::ORDER,
                actual: bytes[1],
            });
        }
        let key: [u8; SUBSPACE_KEY_LEN] = bytes[2..]
            .try_into()
            .expect("length was checked before extracting the key");
        Self::from_key_bytes(key)
    }

    /// Returns whether `vector` lies in this subspace.
    #[must_use]
    pub fn contains(&self, vector: Vector3<F>) -> bool {
        self.extended([vector.elements()]) == *self
    }

    /// Returns the canonical orthogonal complement under the standard dot
    /// product.
    #[must_use]
    pub fn orthogonal_complement(&self) -> Self {
        let free_columns = (0..3).filter(|&column| self.pivots().all(|pivot| pivot != column));
        Self::zero().extended(free_columns.map(|free_column| {
            let mut vector = [F::zero(); 3];
            vector[free_column] = F::one();
            for (row, pivot) in self.rows().zip(self.pivots()) {
                vector[pivot] = -row.elements()[free_column];
            }
            vector
        }))
    }

    fn from_key_bytes(key: [u8; SUBSPACE_KEY_LEN]) -> Result<Self, CanonicalSubspaceDecodeError> {
        let dimension = key[0];
        if dimension > 3 {
            return Err(CanonicalSubspaceDecodeError::InvalidDimension(dimension));
        }
        if let Some(&residue) = key[1..].iter().find(|&&residue| residue >= F::ORDER) {
            return Err(CanonicalSubspaceDecodeError::InvalidResidue(residue));
        }
        let mut basis = [[0; 3]; 3];
        basis.as_flattened_mut().copy_from_slice(&key[1..]);
        if basis[usize::from(dimension)..] != [[0; 3]; 3][usize::from(dimension)..] {
            return Err(CanonicalSubspaceDecodeError::NonzeroPadding);
        }
        let candidate = Self {
            dimension,
            basis,
            field: PhantomData,
        };
        let normalized = Self::zero().extended(candidate.rows().map(Vector3::elements));
        if normalized != candidate {
            return Err(CanonicalSubspaceDecodeError::NonCanonicalBasis);
        }
        Ok(candidate)
    }

    /// The span of this subspace and `rows`, reduced one row at a time.
    fn extended(&self, rows: impl IntoIterator<Item = [F; 3]>) -> Self {
        // Row `c` is zero, or has its pivot in column `c`.
        let mut reduced = [[F::zero(); 3]; 3];
        for (row, pivot) in self.rows().zip(self.pivots()) {
            reduced[pivot] = row.elements();
        }
        for mut row in rows {
            for (column, basis_row) in reduced.iter().enumerate() {
                if !basis_row[column].is_zero() {
                    clear_column(&mut row, column, basis_row);
                }
            }
            let Some(pivot) = row.iter().position(|entry| !entry.is_zero()) else {
                continue;
            };
            let inverse = row[pivot].inv().expect("pivots are nonzero");
            row = row.map(|entry| entry * inverse);
            for basis_row in &mut reduced {
                clear_column(basis_row, pivot, &row);
            }
            reduced[pivot] = row;
        }
        let mut subspace = Self::zero();
        for row in reduced.iter().filter(|row| **row != [F::zero(); 3]) {
            subspace.basis[subspace.dimension()] = row.map(F::residue);
            subspace.dimension += 1;
        }
        subspace
    }
}

/// Enumerates every canonical subspace of `F^3` for downstream conformance tests.
///
/// This test-support-only helper uses the production canonicalizer; it is not
/// the independent explicit-set oracle owned by this crate's exhaustive
/// transition suite. It lets consumers cover their own laws over the fixed
/// state domain without copying subspace-enumeration algebra.
#[cfg(feature = "test-support")]
#[doc(hidden)]
#[must_use]
pub fn canonical_subspaces_for_test<F: SupportedPrimeField>() -> Vec<CanonicalSubspace<F>> {
    let mut known = BTreeSet::from([CanonicalSubspace::zero()]);
    loop {
        let prior: Vec<_> = known.iter().copied().collect();
        for subspace in prior {
            for vector in all_vectors::<F>() {
                known.insert(subspace.extended([vector.elements()]));
            }
        }
        let expected = 2 * (usize::from(F::ORDER).pow(2) + usize::from(F::ORDER) + 1) + 2;
        if known.len() == expected {
            return known.into_iter().collect();
        }
    }
}

/// Failure to reconstruct a compressed state from canonical bytes and rows.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CompressedStateDecodeError {
    /// The byte slice is not the exact 22-byte state representation.
    WrongLength {
        /// Required byte length.
        expected: usize,
        /// Supplied byte length.
        actual: usize,
    },
    /// The representation uses an unknown version byte.
    UnsupportedVersion(u8),
    /// The encoded field does not match the type-level field.
    WrongField {
        /// Type-level field order.
        expected: u8,
        /// Encoded field-order byte.
        actual: u8,
    },
    /// The row-span key is malformed.
    InvalidRowSpan(CanonicalSubspaceDecodeError),
    /// The contraction-span key is malformed.
    InvalidContractionSpan(CanonicalSubspaceDecodeError),
    /// A replay row is inadmissible at the indicated zero-based prefix index.
    InadmissibleReplayRow(usize),
    /// Canonical row replay does not reconstruct the encoded state.
    ReplayMismatch,
}

impl fmt::Display for CompressedStateDecodeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WrongLength { expected, actual } => {
                write!(formatter, "expected {expected} bytes, received {actual}")
            }
            Self::UnsupportedVersion(version) => {
                write!(
                    formatter,
                    "unsupported canonical encoding version {version}"
                )
            }
            Self::WrongField { expected, actual } => {
                write!(
                    formatter,
                    "expected field order {expected}, received {actual}"
                )
            }
            Self::InvalidRowSpan(error) => write!(formatter, "invalid row span: {error}"),
            Self::InvalidContractionSpan(error) => {
                write!(formatter, "invalid contraction span: {error}")
            }
            Self::InadmissibleReplayRow(index) => {
                write!(formatter, "row {index} is inadmissible during replay")
            }
            Self::ReplayMismatch => formatter.write_str("replayed rows do not match encoded state"),
        }
    }
}

impl std::error::Error for CompressedStateDecodeError {}

/// Canonical row-span and contraction-span state for a valid row prefix.
///
/// The fields are private. Production construction begins at [`Self::initial`]
/// and proceeds through [`Self::successor`], or validates persisted identity by
/// replaying rows with [`Self::from_replayed_bytes`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompressedRankState<F: SupportedPrimeField> {
    row_span: CanonicalSubspace<F>,
    contraction_span: CanonicalSubspace<F>,
}

impl<F: SupportedPrimeField> PartialOrd for CompressedRankState<F> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl<F: SupportedPrimeField> Ord for CompressedRankState<F> {
    fn cmp(&self, other: &Self) -> Ordering {
        (&self.row_span, &self.contraction_span).cmp(&(&other.row_span, &other.contraction_span))
    }
}

impl<F: SupportedPrimeField> Hash for CompressedRankState<F> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        state.write(&self.row_span.key_bytes());
        state.write(&self.contraction_span.key_bytes());
    }
}

impl<F: SupportedPrimeField> CompressedRankState<F> {
    /// Returns the empty-prefix state `(0, 0)`.
    #[must_use]
    pub const fn initial() -> Self {
        Self {
            row_span: CanonicalSubspace::zero(),
            contraction_span: CanonicalSubspace::zero(),
        }
    }

    /// Returns the canonical row span `U`.
    #[must_use]
    pub const fn row_span(&self) -> &CanonicalSubspace<F> {
        &self.row_span
    }

    /// Returns the canonical contraction span `V`.
    #[must_use]
    pub const fn contraction_span(&self) -> &CanonicalSubspace<F> {
        &self.contraction_span
    }

    /// Returns exactly whether `row` lies in `V`'s orthogonal complement.
    #[must_use]
    pub fn is_admissible(&self, row: Vector3<F>) -> bool {
        let row = row.elements();
        self.contraction_span.rows().all(|basis| {
            let basis = basis.elements();
            (basis[0] * row[0] + basis[1] * row[1] + basis[2] * row[2]).is_zero()
        })
    }

    /// Returns the canonical image subspace `phi(U, row)`.
    ///
    /// The result is basis-independent because contraction with a fixed second
    /// argument is linear in its first argument.
    #[must_use]
    pub fn contraction_image(&self, row: Vector3<F>) -> CanonicalSubspace<F> {
        let row = row.elements();
        CanonicalSubspace::zero().extended(
            self.row_span
                .rows()
                .map(|basis| contraction(basis.elements(), row)),
        )
    }

    /// Returns the canonical successor, or `None` when the row would create a
    /// nonzero three-row permanent.
    #[must_use]
    pub fn successor(&self, row: Vector3<F>) -> Option<Self> {
        if !self.is_admissible(row) {
            return None;
        }
        let image = self.contraction_image(row);
        Some(Self {
            row_span: self.row_span.extended([row.elements()]),
            contraction_span: self
                .contraction_span
                .extended(image.rows().map(Vector3::elements)),
        })
    }

    /// Groups every admissible row, including zero, by canonical successor.
    ///
    /// The returned transitions are in state order. Their multiplicities sum
    /// to `q^(3-dim(V))`.
    ///
    /// # Complexity
    ///
    /// Visits exactly `q^3` rows and stores at most that many distinct edges.
    #[must_use]
    pub fn transition_multiplicities(&self) -> Vec<CompressedTransition<F>> {
        let mut multiplicities = BTreeMap::new();
        for row in all_vectors::<F>() {
            if let Some(successor) = self.successor(row) {
                *multiplicities.entry(successor).or_insert(0_u64) += 1;
            }
        }
        let expected = u64::from(F::ORDER).pow((3 - self.contraction_span.dimension()) as u32);
        let observed: u64 = multiplicities.values().sum();
        assert_eq!(
            observed, expected,
            "compressed transition mass must equal |V^perp|"
        );
        multiplicities
            .into_iter()
            .map(|(successor, multiplicity)| CompressedTransition {
                successor,
                multiplicity,
            })
            .collect()
    }

    /// Returns version, field order, the row-span key, and the contraction-span
    /// key in that order.
    #[must_use]
    pub fn to_canonical_bytes(&self) -> [u8; STATE_ENCODING_LEN] {
        let mut bytes = [0; STATE_ENCODING_LEN];
        bytes[0] = CANONICAL_ENCODING_VERSION;
        bytes[1] = F::ORDER;
        bytes[2..12].copy_from_slice(&self.row_span.key_bytes());
        bytes[12..22].copy_from_slice(&self.contraction_span.key_bytes());
        bytes
    }

    /// Validates a persisted state by canonical decoding and transition replay.
    ///
    /// Replay is part of validation: callers cannot introduce an arbitrary
    /// canonical pair that is unrelated to the supplied valid prefix.
    pub fn from_replayed_bytes(
        bytes: &[u8],
        rows: &[Vector3<F>],
    ) -> Result<Self, CompressedStateDecodeError> {
        let decoded = Self::decode_canonical(bytes)?;
        let mut replayed = Self::initial();
        for (index, &row) in rows.iter().enumerate() {
            replayed = replayed
                .successor(row)
                .ok_or(CompressedStateDecodeError::InadmissibleReplayRow(index))?;
        }
        if replayed != decoded {
            return Err(CompressedStateDecodeError::ReplayMismatch);
        }
        Ok(decoded)
    }

    /// Constructs a raw canonical pair for exhaustive transition validation.
    ///
    /// This bypass is available only with the crate's `test-support` feature;
    /// scientific callers construct reachable states by transition replay.
    #[cfg(feature = "test-support")]
    #[doc(hidden)]
    #[must_use]
    pub const fn from_subspaces_for_test(
        row_span: CanonicalSubspace<F>,
        contraction_span: CanonicalSubspace<F>,
    ) -> Self {
        Self {
            row_span,
            contraction_span,
        }
    }

    fn decode_canonical(bytes: &[u8]) -> Result<Self, CompressedStateDecodeError> {
        if bytes.len() != STATE_ENCODING_LEN {
            return Err(CompressedStateDecodeError::WrongLength {
                expected: STATE_ENCODING_LEN,
                actual: bytes.len(),
            });
        }
        if bytes[0] != CANONICAL_ENCODING_VERSION {
            return Err(CompressedStateDecodeError::UnsupportedVersion(bytes[0]));
        }
        if bytes[1] != F::ORDER {
            return Err(CompressedStateDecodeError::WrongField {
                expected: F::ORDER,
                actual: bytes[1],
            });
        }
        let row_key = bytes[2..12]
            .try_into()
            .expect("state length was checked before extracting the row key");
        let contraction_key = bytes[12..22]
            .try_into()
            .expect("state length was checked before extracting the contraction key");
        Ok(Self {
            row_span: CanonicalSubspace::from_key_bytes(row_key)
                .map_err(CompressedStateDecodeError::InvalidRowSpan)?,
            contraction_span: CanonicalSubspace::from_key_bytes(contraction_key)
                .map_err(CompressedStateDecodeError::InvalidContractionSpan)?,
        })
    }
}

/// One nonzero-multiplicity edge in the compressed state graph.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CompressedTransition<F: SupportedPrimeField> {
    successor: CompressedRankState<F>,
    multiplicity: u64,
}

impl<F: SupportedPrimeField> CompressedTransition<F> {
    /// Returns the edge's canonical successor state.
    #[must_use]
    pub const fn successor(&self) -> &CompressedRankState<F> {
        &self.successor
    }

    /// Returns the number of admissible rows producing the successor.
    #[must_use]
    pub const fn multiplicity(&self) -> u64 {
        self.multiplicity
    }
}

/// Precomputed reachable compressed-state graph for one supported field.
///
/// Construction explores the finite graph once and caches each state's exact
/// transition multiplicities. Repeated propagations reuse those edges.
#[derive(Clone, Debug)]
pub struct CompressedTransitionTable<F: SupportedPrimeField> {
    initial: CompressedRankState<F>,
    transitions: BTreeMap<CompressedRankState<F>, Vec<CompressedTransition<F>>>,
}

impl<F: SupportedPrimeField> Default for CompressedTransitionTable<F> {
    fn default() -> Self {
        Self::new()
    }
}

impl<F: SupportedPrimeField> CompressedTransitionTable<F> {
    /// Precomputes all reachable states and exact transition multiplicities.
    ///
    /// # Complexity
    ///
    /// Visits `q^3` candidate rows for every reachable state and retains only
    /// nonzero-multiplicity edges. Storage is linear in the retained graph.
    #[must_use]
    pub fn new() -> Self {
        let initial = CompressedRankState::initial();
        let mut pending = BTreeSet::from([initial]);
        let mut transitions = BTreeMap::new();
        while let Some(state) = pending.pop_first() {
            if transitions.contains_key(&state) {
                continue;
            }
            let edges = state.transition_multiplicities();
            for edge in &edges {
                if !transitions.contains_key(edge.successor()) {
                    pending.insert(*edge.successor());
                }
            }
            transitions.insert(state, edges);
        }
        Self {
            initial,
            transitions,
        }
    }

    /// Returns the empty-prefix state.
    #[must_use]
    pub const fn initial_state(&self) -> &CompressedRankState<F> {
        &self.initial
    }

    /// Returns the number of reachable canonical states.
    #[must_use]
    pub fn state_count(&self) -> usize {
        self.transitions.len()
    }

    /// Returns the cached ordered outgoing transitions for `state`.
    ///
    /// # Panics
    ///
    /// Panics when `state` is not reachable from the empty prefix. This cannot
    /// occur for a state obtained from [`Self::initial_state`], an edge in this
    /// table, or validated transition replay.
    #[must_use]
    pub fn transitions(&self, state: &CompressedRankState<F>) -> &[CompressedTransition<F>] {
        self.transitions
            .get(state)
            .expect("compressed state is not reachable from the empty prefix")
    }

    /// Propagates exact arbitrary-precision counts through `rows` steps.
    ///
    /// The returned `BTreeMap` uses canonical state order, so iteration and
    /// reduction are deterministic.
    ///
    /// # Complexity
    ///
    /// `O(rows * |E|)` arbitrary-precision additions in the retained graph and
    /// `O(|S|)` count storage.
    #[must_use]
    pub fn counts_after_rows(&self, rows: usize) -> BTreeMap<CompressedRankState<F>, BigUint> {
        let mut counts = BTreeMap::from([(self.initial, BigUint::from(1_u8))]);
        for _ in 0..rows {
            let mut next = BTreeMap::new();
            for (state, count) in counts {
                for edge in self.transitions(&state) {
                    let contribution = &count * edge.multiplicity;
                    *next
                        .entry(edge.successor)
                        .or_insert_with(|| BigUint::from(0_u8)) += contribution;
                }
            }
            counts = next;
        }
        counts
    }

    /// Returns the exact three-column permanental-rank-deficiency probability.
    ///
    /// The raw numerator is the sum of valid terminal state counts and the raw
    /// denominator is exactly `q^(3*rows)`. Reduced values remain exact base-ten
    /// integers through [`ExactProbability::reduced_decimal`]; no floating-point
    /// conversion occurs here.
    ///
    /// # Panics
    ///
    /// Panics if `3 * rows` overflows `u32`.
    #[must_use]
    pub fn deficiency_probability(&self, rows: usize) -> ExactProbability {
        let counts = self.counts_after_rows(rows);
        let valid_count: BigUint = counts.into_values().sum();
        let exponent = rows
            .checked_mul(3)
            .and_then(|exponent| u32::try_from(exponent).ok())
            .expect("three-column matrix exponent overflows u32");
        let matrix_count = BigUint::from(F::ORDER).pow(exponent);
        ExactProbability::from_big_counts(valid_count, matrix_count)
    }
}

/// Computes the exact three-column deficiency probability with a freshly
/// precomputed transition table.
///
/// Reuse [`CompressedTransitionTable`] directly when evaluating more than one
/// row count over the same field.
///
/// # Panics
///
/// Panics if `3 * rows` overflows `u32`, as specified by
/// [`CompressedTransitionTable::deficiency_probability`].
#[must_use]
pub fn exact_permanental_rank_deficiency<F: SupportedPrimeField>(rows: usize) -> ExactProbability {
    CompressedTransitionTable::<F>::new().deficiency_probability(rows)
}

fn all_vectors<F: SupportedPrimeField>() -> impl Iterator<Item = Vector3<F>> {
    (0..F::ORDER).flat_map(|first| {
        (0..F::ORDER).flat_map(move |second| {
            (0..F::ORDER).map(move |third| Vector3::from_canonical([first, second, third]))
        })
    })
}

/// Clears `row[column]` with the row whose pivot, one, is in that column.
fn clear_column<F: SupportedPrimeField>(row: &mut [F; 3], column: usize, pivot_row: &[F; 3]) {
    let factor = row[column];
    if factor.is_zero() {
        return;
    }
    for (entry, &value) in row.iter_mut().zip(pivot_row) {
        *entry = *entry - factor * value;
    }
}

fn contraction<F: SupportedPrimeField>(left: [F; 3], right: [F; 3]) -> [F; 3] {
    [
        left[1] * right[2] + left[2] * right[1],
        left[0] * right[2] + left[2] * right[0],
        left[0] * right[1] + left[1] * right[0],
    ]
}

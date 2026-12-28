//! Typed execution tuning: [`PreparedEnvelope`] is the one installable
//! container for crate-owned [`TuningSection`] values. Installation and first
//! access race through one process-wide authority: installation wins once,
//! while access before install permanently resolves missing sections to their
//! owner defaults. With the `tuning-profile` feature, an explicit
//! `ProfileRegistry` strictly decodes or encodes canonical format-2 envelopes.
//!
//! # Examples
//!
//! ```
//! use gf2_core::tuning::{
//!     self, CompiledProfileProvenance, CoreSelectors,
//!     CoreTuning, PreparedEnvelope, ProfileId,
//! };
//!
//! let mut selectors = CoreSelectors::CONSERVATIVE.clone();
//! selectors.gemm = selectors.gemm.with_panel_workspace_retention_bytes(Some(0));
//! let id = ProfileId::parse("example").unwrap();
//! let prepared = PreparedEnvelope::compiled(
//!     id.clone(),
//!     CompiledProfileProvenance { artifact_id: id },
//! )
//! .insert(CoreTuning::from_selectors(selectors))
//! .unwrap()
//! .build()
//! .unwrap();
//! tuning::install(prepared).expect("tuning has not been resolved");
//! assert_eq!(tuning::active().gemm().panel_workspace_retention_bytes(), Some(0));
//! ```

use std::fmt;
use std::num::NonZeroUsize;

mod mechanism;
pub use mechanism::*;

#[cfg(feature = "tuning-profile")]
mod profile;
#[cfg(feature = "tuning-profile")]
pub use profile::*;

#[cfg(feature = "tuning-profile")]
use serde::Deserialize;

/// A logical tuning configuration or campaign label in lowercase kebab case.
///
/// The label is not a globally unique identity for artifact bytes. An exact
/// serialized artifact is identified by its explicit path, verified content
/// digest, and provenance; owner and complete envelopes may share one label.
#[derive(Clone, Debug)]
pub struct ProfileId(ProfileText);

impl ProfileId {
    /// Parses a non-empty lowercase kebab-case token.
    ///
    /// # Errors
    ///
    /// Returns [`ProfileError::Malformed`] if `value` is not shaped like
    /// `[a-z0-9]+(-[a-z0-9]+)*`.
    pub fn parse(value: &str) -> Result<Self, ProfileError> {
        if is_kebab_case(value) {
            Ok(Self(ProfileText::Owned(value.to_owned())))
        } else {
            Err(ProfileError::Malformed)
        }
    }

    /// Returns the validated profile token.
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

impl PartialEq for ProfileId {
    fn eq(&self, other: &Self) -> bool {
        self.as_str() == other.as_str()
    }
}

impl Eq for ProfileId {}

impl fmt::Display for ProfileId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// A 40-character lowercase hexadecimal Git revision.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitRevision(String);

impl GitRevision {
    /// Parses exactly 40 lowercase hexadecimal characters.
    ///
    /// # Errors
    ///
    /// Returns [`ProfileError::Malformed`] for any other form.
    pub fn parse(value: &str) -> Result<Self, ProfileError> {
        if is_lower_hex(value, 40) {
            Ok(Self(value.to_owned()))
        } else {
            Err(ProfileError::Malformed)
        }
    }

    /// Returns the validated revision.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A 64-character lowercase hexadecimal SHA-256 digest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sha256(String);

impl Sha256 {
    /// Parses exactly 64 lowercase hexadecimal characters.
    ///
    /// # Errors
    ///
    /// Returns [`ProfileError::Malformed`] for any other form.
    pub fn parse(value: &str) -> Result<Self, ProfileError> {
        if is_lower_hex(value, 64) {
            Ok(Self(value.to_owned()))
        } else {
            Err(ProfileError::Malformed)
        }
    }

    /// Returns the validated digest.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// An RFC 3339 (`@/citation/KlyneNewman2002`) UTC instant written with a `Z` suffix.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rfc3339Utc(String);

impl Rfc3339Utc {
    /// Parses the structural form `YYYY-MM-DDTHH:MM:SS[.fraction]Z`.
    ///
    /// # Errors
    ///
    /// Returns [`ProfileError::Malformed`] if the UTC timestamp is not in that
    /// RFC 3339 form or contains an out-of-range clock or calendar component.
    pub fn parse(value: &str) -> Result<Self, ProfileError> {
        if is_rfc3339_utc(value) {
            Ok(Self(value.to_owned()))
        } else {
            Err(ProfileError::Malformed)
        }
    }

    /// Returns the validated timestamp.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A lexically validated calibration-harness behavior identity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HarnessSchema(String);

impl HarnessSchema {
    /// Parses a non-empty lowercase kebab-case harness schema token.
    ///
    /// # Errors
    ///
    /// Returns [`ProfileError::Malformed`] for any other lexical form. The
    /// owning section codec decides which valid tokens it supports.
    pub fn parse(value: &str) -> Result<Self, ProfileError> {
        if is_kebab_case(value) {
            Ok(Self(value.to_owned()))
        } else {
            Err(ProfileError::Malformed)
        }
    }

    /// Returns the validated harness schema token.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A non-empty repository-relative path with no `..` component.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepoRelPath(String);

impl RepoRelPath {
    /// Parses a non-empty path that has no leading `/` and no `..` component.
    ///
    /// # Errors
    ///
    /// Returns [`ProfileError::Malformed`] for an absolute, empty, or parent-
    /// traversing path.
    pub fn parse(value: &str) -> Result<Self, ProfileError> {
        if !value.is_empty()
            && !value.starts_with('/')
            && !value.split('/').any(|part| part == "..")
        {
            Ok(Self(value.to_owned()))
        } else {
            Err(ProfileError::Malformed)
        }
    }

    /// Returns the validated repository-relative path.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The core selector family named by a validation error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProfileFamily {
    /// The bit-matrix selector family.
    BitMatrix,
    /// The structure-of-arrays batch selector family.
    SoaBatch,
    /// The M4RM selector family.
    M4rm,
    /// The GEMM selector family.
    Gemm,
    /// The polynomial selector family.
    Polynomial,
    /// The prime-route selector family.
    PrimeRoute,
}

impl fmt::Display for ProfileFamily {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl ProfileFamily {
    const fn as_str(self) -> &'static str {
        match self {
            Self::BitMatrix => "bit_matrix",
            Self::SoaBatch => "soa_batch",
            Self::M4rm => "m4rm",
            Self::Gemm => "gemm",
            Self::Polynomial => "polynomial",
            Self::PrimeRoute => "prime_route",
        }
    }
}

/// The closed vocabulary of fields that can be named by validation errors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProfileField {
    /// The Karatsuba degree threshold.
    KaratsubaMinDegree,
    /// The Karatsuba output-length ceiling.
    KaratsubaMaxOutLen,
    /// The fast division/remainder length threshold.
    DivRemFastMinLen,
    /// The subproduct-tree length threshold.
    SubproductMinLen,
    /// The transpose macro-tile block extent.
    TransposeMacroTileBlocks,
    /// The structure-of-arrays parallel chunk length.
    ParallelChunkLen,
    /// The output work threshold per row strip for the Rayon M4RM product.
    ParallelMinWorkerBytes,
    /// The cap on concurrently staged recursive Karatsuba pairs.
    PanelParallelBatchCap,
    /// The GEMM AXPY fast-path volume threshold.
    AxpyFastPathMinVolume,
    /// The minimum order of resident prime factorization.
    ResidentMinOrder,
    /// The k-axis chunk cap of the F64 route.
    F64KChunkCap,
}

impl fmt::Display for ProfileField {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl ProfileField {
    const fn as_str(self) -> &'static str {
        match self {
            Self::KaratsubaMinDegree => "karatsuba_min_degree",
            Self::KaratsubaMaxOutLen => "karatsuba_max_out_len",
            Self::DivRemFastMinLen => "div_rem_fast_min_len",
            Self::SubproductMinLen => "subproduct_min_len",
            Self::TransposeMacroTileBlocks => "transpose_macro_tile_blocks",
            Self::ParallelChunkLen => "parallel_chunk_len",
            Self::ParallelMinWorkerBytes => "parallel_min_worker_bytes",
            Self::PanelParallelBatchCap => "panel_parallel_batch_cap",
            Self::AxpyFastPathMinVolume => "axpy_fast_path_min_volume",
            Self::ResidentMinOrder => "resident_min_order",
            Self::F64KChunkCap => "f64_k_chunk_cap",
        }
    }
}

/// Errors returned while parsing or validating a tuning profile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProfileError {
    /// The document uses an envelope format this loader does not implement.
    UnsupportedProfileFormatVersion {
        /// The version found in the document.
        found: u32,
        /// The only supported envelope format.
        supported: u32,
    },
    /// A present section uses a schema version its owner codec does not implement.
    UnsupportedSectionSchemaVersion {
        /// Stable wire identity of the section.
        id: SectionId,
        /// Version found in the section wrapper.
        found: u32,
        /// Version supported by the registered owner codec.
        supported: u32,
    },
    /// A section's calibrated evidence names an unsupported harness behavior.
    UnsupportedHarnessSchema {
        /// Stable identity of the section interpreting the token.
        id: SectionId,
        /// Token found in the section measurement record.
        found: String,
        /// Token supported by the registered owner codec.
        supported: &'static str,
    },
    /// A present section has no registered owner codec.
    UnexpectedSection {
        /// Stable wire identity found in the document.
        id: String,
    },
    /// A prepared entry has no registered codec for deterministic encoding.
    UnregisteredSectionForEncoding {
        /// Stable identity of the prepared section.
        id: SectionId,
    },
    /// A profile or prepared-envelope builder received a duplicate section ID.
    DuplicateSectionId {
        /// Stable identity that appeared more than once.
        id: SectionId,
    },
    /// A profile or prepared-envelope builder received one Rust type twice.
    DuplicateSectionType {
        /// Rust type name recorded for diagnostics.
        type_name: &'static str,
    },
    /// Canonical payload bytes do not match the assembly content digest.
    ContentDigestMismatch {
        /// Digest recorded in the envelope.
        found: String,
        /// Digest recomputed from the canonical content value.
        expected: String,
    },
    /// The registry's stable-ID and Rust-type invariants disagree.
    RegistryInvariant {
        /// Stable section identity involved in the mismatch.
        id: SectionId,
        /// Expected Rust type name.
        expected_type: &'static str,
        /// Stored Rust type name.
        stored_type: &'static str,
    },
    /// An owner codec rejected its section body or measurement provenance.
    InvalidSection {
        /// Stable identity of the rejected section.
        id: SectionId,
        /// Codec-owned validation failure.
        source: SectionError,
    },
    /// A selector or calibrated protocol value is outside its admissible range.
    SelectorOutOfRange {
        /// The closed family vocabulary entry containing the invalid field.
        family: ProfileFamily,
        /// The closed field vocabulary entry naming the invalid value.
        field: ProfileField,
        /// The invalid unsigned value.
        value: u64,
    },
    /// The document or one of its semantic values is malformed.
    Malformed,
}

impl fmt::Display for ProfileError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedProfileFormatVersion { found, supported } => write!(
                formatter,
                "unsupported profile format version {found}; supported version is {supported}"
            ),
            Self::UnsupportedSectionSchemaVersion {
                id,
                found,
                supported,
            } => write!(
                formatter,
                "section {id} uses schema version {found}; supported version is {supported}"
            ),
            Self::UnsupportedHarnessSchema {
                id,
                found,
                supported,
            } => write!(
                formatter,
                "section {id} uses harness schema {found:?}; supported token is {supported}"
            ),
            Self::UnexpectedSection { id } => {
                write!(formatter, "unexpected or unregistered tuning section {id}")
            }
            Self::UnregisteredSectionForEncoding { id } => {
                write!(
                    formatter,
                    "no codec is registered to encode tuning section {id}"
                )
            }
            Self::DuplicateSectionId { id } => {
                write!(formatter, "duplicate tuning section ID {id}")
            }
            Self::DuplicateSectionType { type_name } => {
                write!(formatter, "duplicate tuning section Rust type {type_name}")
            }
            Self::ContentDigestMismatch { found, expected } => write!(
                formatter,
                "tuning envelope content digest {found} does not match {expected}"
            ),
            Self::RegistryInvariant {
                id,
                expected_type,
                stored_type,
            } => write!(
                formatter,
                "registry invariant failed for {id}: expected {expected_type}, stored {stored_type}"
            ),
            Self::InvalidSection { id, source } => {
                write!(formatter, "invalid tuning section {id}: {source}")
            }
            Self::SelectorOutOfRange {
                family,
                field,
                value,
            } => write!(formatter, "{family}.{field} has out-of-range value {value}"),
            Self::Malformed => formatter.write_str("malformed tuning profile"),
        }
    }
}

impl std::error::Error for ProfileError {}

/// Selector values for polynomial algorithms.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PolynomialSelectors {
    karatsuba_min_degree: usize,
    karatsuba_max_out_len: usize,
    div_rem_fast_min_len: usize,
    subproduct_min_len: usize,
}

impl PolynomialSelectors {
    /// Builds a validated polynomial selector family.
    ///
    /// # Errors
    ///
    /// Returns [`ProfileError::SelectorOutOfRange`] when a bounded threshold
    /// that must be positive is zero. The Karatsuba output-length ceiling may
    /// be zero.
    pub fn new(
        karatsuba_min_degree: usize,
        karatsuba_max_out_len: usize,
        div_rem_fast_min_len: usize,
        subproduct_min_len: usize,
    ) -> Result<Self, ProfileError> {
        if karatsuba_min_degree == 0 {
            return Err(out_of_range(
                ProfileFamily::Polynomial,
                ProfileField::KaratsubaMinDegree,
                karatsuba_min_degree as u64,
            ));
        }
        if div_rem_fast_min_len == 0 {
            return Err(out_of_range(
                ProfileFamily::Polynomial,
                ProfileField::DivRemFastMinLen,
                div_rem_fast_min_len as u64,
            ));
        }
        if subproduct_min_len == 0 {
            return Err(out_of_range(
                ProfileFamily::Polynomial,
                ProfileField::SubproductMinLen,
                subproduct_min_len as u64,
            ));
        }
        Ok(Self {
            karatsuba_min_degree,
            karatsuba_max_out_len,
            div_rem_fast_min_len,
            subproduct_min_len,
        })
    }

    /// Returns the minimum operand degree for Karatsuba multiplication.
    pub fn karatsuba_min_degree(&self) -> usize {
        self.karatsuba_min_degree
    }

    /// Returns the maximum product length for the Karatsuba multiplication arm.
    pub fn karatsuba_max_out_len(&self) -> usize {
        self.karatsuba_max_out_len
    }

    /// Returns the minimum length for fast division and remainder.
    pub fn div_rem_fast_min_len(&self) -> usize {
        self.div_rem_fast_min_len
    }

    /// Returns the minimum length for subproduct-tree evaluation.
    pub fn subproduct_min_len(&self) -> usize {
        self.subproduct_min_len
    }
}

/// Selector values for bit-matrix algorithms.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BitMatrixSelectors {
    transpose_macro_tile_blocks: Option<usize>,
}

impl BitMatrixSelectors {
    /// Builds a validated bit-matrix selector family.
    ///
    /// `transpose_macro_tile_blocks` is the transpose tile edge in 64×64
    /// blocks; `None` derives it from the first-level data cache, as
    /// [`crate::matrix::transpose_route`] states.
    ///
    /// # Errors
    ///
    /// Returns [`ProfileError::SelectorOutOfRange`] when
    /// `transpose_macro_tile_blocks` is zero because the macro-tile walk must
    /// advance by at least one block.
    pub fn new(transpose_macro_tile_blocks: Option<usize>) -> Result<Self, ProfileError> {
        if transpose_macro_tile_blocks == Some(0) {
            return Err(out_of_range(
                ProfileFamily::BitMatrix,
                ProfileField::TransposeMacroTileBlocks,
                0_u64,
            ));
        }
        Ok(Self {
            transpose_macro_tile_blocks,
        })
    }

    /// Returns the caller's transpose tile edge in 64×64 blocks, or `None`
    /// for the cache-derived edge.
    pub fn transpose_macro_tile_blocks(&self) -> Option<usize> {
        self.transpose_macro_tile_blocks
    }
}

/// Selector values for structure-of-arrays batch algorithms.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SoaBatchSelectors {
    parallel_chunk_len: usize,
}

impl SoaBatchSelectors {
    /// Builds a validated structure-of-arrays batch selector family.
    ///
    /// # Errors
    ///
    /// Returns [`ProfileError::SelectorOutOfRange`] when `parallel_chunk_len`
    /// is zero because parallel chunks must advance.
    pub fn new(parallel_chunk_len: usize) -> Result<Self, ProfileError> {
        if parallel_chunk_len == 0 {
            return Err(out_of_range(
                ProfileFamily::SoaBatch,
                ProfileField::ParallelChunkLen,
                parallel_chunk_len as u64,
            ));
        }
        Ok(Self { parallel_chunk_len })
    }

    /// Returns the parallel batch chunk length.
    pub fn parallel_chunk_len(&self) -> usize {
        self.parallel_chunk_len
    }
}

/// Selector values for M4RM algorithms.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct M4rmSelectors {
    parallel_min_worker_bytes: Option<NonZeroUsize>,
}

impl M4rmSelectors {
    /// Overrides the minimum estimated output bytes per row strip for Rayon
    /// multiplication, which takes the most strips that meet it, up to one per
    /// worker.
    ///
    /// `None` takes the table bytes the strip builds, or the L2 capacity for a
    /// single inner column, which builds no tables. It also keeps a product
    /// serial unless the table lookups that leave the caller exceed a modelled
    /// cost of using the pool. An explicit minimum replaces both conditions.
    #[must_use]
    pub fn with_parallel_min_worker_bytes(mut self, minimum: Option<NonZeroUsize>) -> Self {
        self.parallel_min_worker_bytes = minimum;
        self
    }

    /// Returns the optional override of the estimated work threshold.
    pub fn parallel_min_worker_bytes(&self) -> Option<NonZeroUsize> {
        self.parallel_min_worker_bytes
    }
}

#[cfg(feature = "simd")]
/// Backend preference for GEMM over Montgomery storage words.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum MontgomeryGemmRoute {
    /// Require a full register tile and the minimum footprint in both operands.
    #[default]
    Auto = 0,
    /// Use the portable integer block.
    Integer = 1,
    /// Admit ragged and small products inside the exact region on AVX2/FMA.
    Digits = 2,
}

pub use gf2_kernels_simd::fp_medium_f64::ExactTile;

#[cfg(feature = "simd")]
/// Balanced-digit GEMM options. Hardware and integer-exactness bounds apply
/// even when the digit route is forced.
///
/// `min_operand_bytes` is the inclusive Auto cutoff when
/// nonzero. Zero or omission selects the L2 rule of [`Self::min_operand_bytes`].
/// When the full dot requires several digits, Auto can use one centered word
/// per operand in chunks of at most `h = floor(2^53 / M²)`, with `M` the
/// next power of two at or above `floor(P/2)`. For an `mr × nr` tile this
/// requires `h(mr+nr) ≥ 4·mr·nr` to cover partial-sum traffic and a full
/// signed dot bounded by the largest multiple of P at or below 2^63.
/// For 32-bit moduli, Auto splits only the right word into two balanced
/// base-2^16 digits. Each channel accumulates at most 128 products per exact
/// binary64 chunk. The split applies while `k · 2^46 < 2^63`, so both full
/// channel sums fit in signed words before recombination and one reduction.
/// An explicit digit width or `Digits` selects the full-length decomposition.
/// `Digits` also bypasses the Auto cutoff. `Integer` forces the integer block.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct MontgomeryGemm {
    /// Backend preference after specialised prime kernels.
    pub route: MontgomeryGemmRoute,
    /// Inclusive footprint cutoff for `Auto`, measured as `8 * min(m, n) * k`.
    /// With `None`, Auto admits equality with private L2 except when a batch
    /// submits more base products than its pool can run at once on multiple
    /// workers. Above L2, the default admits the footprint in every batch.
    /// An explicit cutoff takes precedence over the L2 rule.
    /// Example of the equality case: seven order-256 products over a 62-bit
    /// prime on six workers (@/issue/99956c1f).
    pub min_operand_bytes: Option<std::num::NonZeroUsize>,
    /// Register tile for signed products.
    pub tile: ExactTile,
    /// B micropanels traversed per A micropanel. For an `mr × nr` tile and
    /// packed depth `h`, the default budgets `h*mr + g*nr*(h+mr)` binary64
    /// words in L2, with at least one panel. This counts one B digit per
    /// coefficient. The split kernel traverses both digits in the same group.
    pub panel_group: Option<std::num::NonZeroUsize>,
    /// Signed radix exponent. The default is the largest `s` with
    /// `k * 2^(2s) ≤ 2^53`. The product uses `ceil(bit_length(P−1)/s)` digits.
    pub digit_width: Option<std::num::NonZeroU32>,
}

/// Route preference for an owned product with a skinny output.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum SkinnyOutputRoute {
    /// Apply the field's automatic admission rule where enabled.
    #[default]
    Auto = 0,
    /// Use the field's baseline product.
    Baseline = 1,
    /// Select the skinny route whenever the carrier, backend, layout and sizes permit it.
    ForceSkinny = 2,
}

/// Skinny-output options resolved for one product.
///
/// For an owned field matrix product, the row-major hook resolves admission
/// after the panel offer and carrier and backend checks, before packing or
/// transposing the right operand. For one-word GF(2^8) with AVX2, `Auto` pads
/// every nonempty output narrower than one strip whose padded scratch fits in
/// the packed left operand's size, `Baseline` uses the regular
/// byte product, and `ForceSkinny` pads every nonempty sub-strip output whose
/// padded sizes are representable.
///
/// For Mersenne31 on AVX2, `Auto` requires a row pair, a fold group and an
/// output strip by default. It blocks wider outputs into L1-sized column
/// panels and deeper packed right operands into L2-sized slabs. An explicit
/// `max_cols` also caps the whole output in `Auto`. `ForceSkinny` bypasses
/// the shape limits and can stream partial groups within the cache budgets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SkinnyOutputGemm {
    /// Route preference for eligible products.
    pub route: SkinnyOutputRoute,
    /// Minimum number of output rows for automatic admission.
    pub min_rows: Option<NonZeroUsize>,
    /// Minimum inner dimension for automatic admission.
    pub min_inner: Option<NonZeroUsize>,
    /// Minimum number of output columns for automatic admission.
    pub min_cols: Option<NonZeroUsize>,
    /// Maximum number of output columns for automatic admission.
    /// Also controls the tiled panel width for Mersenne31 and, in `ForceSkinny`,
    /// for the shared Newton–John route.
    pub max_cols: Option<NonZeroUsize>,
    /// Byte budget for the route's packed working set under automatic admission.
    /// For Mersenne31 this bounds the resident packed right block in `Auto` and `ForceSkinny`.
    /// For byte-square Newton–John this sets the private-cache budget.
    pub max_bytes: Option<NonZeroUsize>,
    /// Byte budget for Mersenne31 panels and Newton–John table slabs.
    /// Mersenne31 also derives its default panel width from this budget.
    /// Mersenne31, shared Newton–John in `ForceSkinny`, and byte-square
    /// single-coefficient tables in `Auto` default to half of private L1 data
    /// cache. Grouped byte-square tables in `Auto` default to a quarter of
    /// private L2.
    pub slab_bytes: Option<NonZeroUsize>,
}

impl SkinnyOutputGemm {
    const STRUCTURAL: Self = Self {
        route: SkinnyOutputRoute::Auto,
        min_rows: None,
        min_inner: None,
        min_cols: None,
        max_cols: None,
        max_bytes: None,
        slab_bytes: None,
    };
}

impl Default for SkinnyOutputGemm {
    fn default() -> Self {
        Self::STRUCTURAL
    }
}

/// The skinny-output options of one call.
#[inline]
pub(crate) fn skinny_output(choice: impl crate::reference::Choices) -> SkinnyOutputGemm {
    choice
        .routes()
        .skinny_output
        .over(active().gemm().skinny_output_max_bytes())
}

/// Structural bounds and packed footprint of a field's skinny route.
pub(crate) struct SkinnyOutputParams {
    pub(crate) auto_enabled: bool,
    pub(crate) min_rows: usize,
    pub(crate) min_inner: usize,
    pub(crate) min_cols: usize,
    pub(crate) max_cols: usize,
    pub(crate) cols_per_group: usize,
    pub(crate) bytes_per_group: usize,
    pub(crate) resident_depth: usize,
    pub(crate) padded_output: bool,
    pub(crate) max_bytes: usize,
}

/// Applies the shared admission rule for an eligible product. Its caller
/// checks carrier, backend and layout feasibility and passes a positive group size.
pub(crate) fn admit_skinny_output(
    (m, k, n): (usize, usize, usize),
    options: SkinnyOutputGemm,
    params: SkinnyOutputParams,
) -> bool {
    match options.route {
        SkinnyOutputRoute::Baseline => false,
        SkinnyOutputRoute::ForceSkinny => true,
        SkinnyOutputRoute::Auto => {
            params.admits_minima((m, k, n), options) && params.fits(m, n, options)
        }
    }
}

impl SkinnyOutputParams {
    pub(crate) fn admits_minima(
        &self,
        (m, k, n): (usize, usize, usize),
        options: SkinnyOutputGemm,
    ) -> bool {
        self.auto_enabled
            && m >= options.min_rows.map_or(self.min_rows, NonZeroUsize::get)
            && k >= options.min_inner.map_or(self.min_inner, NonZeroUsize::get)
            && n >= options.min_cols.map_or(self.min_cols, NonZeroUsize::get)
    }

    /// Tests the width and packed byte extent of the resident right operand.
    pub(crate) fn fits(&self, rows: usize, cols: usize, options: SkinnyOutputGemm) -> bool {
        if cols > options.max_cols.map_or(self.max_cols, NonZeroUsize::get) {
            return false;
        }
        let padded_rows = if self.padded_output { rows } else { 0 };
        let depth = self.resident_depth.checked_add(padded_rows);
        cols.div_ceil(self.cols_per_group)
            .checked_mul(self.bytes_per_group)
            .zip(depth)
            .and_then(|(bytes, depth)| bytes.checked_mul(depth))
            .is_some_and(|bytes| {
                bytes <= options.max_bytes.map_or(self.max_bytes, NonZeroUsize::get)
            })
    }
}

#[cfg(test)]
#[test]
fn skinny_output_admission_checks_shape_budget_and_overflow() {
    let params = || SkinnyOutputParams {
        auto_enabled: true,
        min_rows: 2,
        min_inner: 3,
        min_cols: 4,
        max_cols: 12,
        cols_per_group: 8,
        bytes_per_group: 8,
        resident_depth: 3,
        padded_output: true,
        max_bytes: 40,
    };
    let auto = SkinnyOutputGemm::STRUCTURAL;
    for (shape, expected) in [
        ((2, 3, 4), true),
        ((1, 3, 4), false),
        ((2, 2, 4), false),
        ((2, 3, 3), false),
        ((2, 3, 13), false),
        ((2, 3, 8), true),
        ((2, 3, 9), false),
        ((3, 3, 8), false),
        ((usize::MAX, 3, 8), false),
    ] {
        assert_eq!(
            admit_skinny_output(shape, auto, params()),
            expected,
            "{shape:?}"
        );
    }

    let overrides = SkinnyOutputGemm {
        min_rows: NonZeroUsize::new(1),
        min_inner: NonZeroUsize::new(2),
        min_cols: NonZeroUsize::new(2),
        max_cols: NonZeroUsize::new(16),
        max_bytes: NonZeroUsize::new(64),
        ..auto
    };
    assert!(admit_skinny_output((1, 2, 2), overrides, params()));
    assert!(admit_skinny_output((1, 2, 16), overrides, params()));

    let mut disabled = params();
    disabled.auto_enabled = false;
    assert!(!admit_skinny_output((2, 3, 8), auto, disabled));
}

/// Selector values for finite-field GEMM.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GemmSelectors {
    axpy_fast_path_min_volume: usize,
    skinny_output_max_bytes: Option<NonZeroUsize>,
    panel_parallel_batch_cap: Option<NonZeroUsize>,
    panel_workspace_retention_bytes: Option<usize>,
}

impl GemmSelectors {
    /// Sets the AXPY threshold, which admits every `usize` value.
    #[must_use]
    pub fn new(axpy_fast_path_min_volume: usize) -> Self {
        Self {
            axpy_fast_path_min_volume,
            ..CoreSelectors::CONSERVATIVE.gemm
        }
    }

    /// Sets the packed working-set budget for skinny-output products.
    /// Omission follows the structural cache bound of each field.
    #[must_use]
    pub fn with_skinny_output_max_bytes(mut self, bytes: Option<NonZeroUsize>) -> Self {
        self.skinny_output_max_bytes = bytes;
        self
    }

    /// The optional byte limit for packed skinny-output products.
    pub fn skinny_output_max_bytes(&self) -> Option<NonZeroUsize> {
        self.skinny_output_max_bytes
    }

    /// Caps the staged pairs per recursive Karatsuba batch. One disables
    /// batching. `None` submits the whole terminal group together.
    #[must_use]
    pub fn with_panel_parallel_batch_cap(mut self, cap: Option<NonZeroUsize>) -> Self {
        self.panel_parallel_batch_cap = cap;
        self
    }

    /// Returns the optional cap on staged pairs per recursive Karatsuba batch.
    pub fn panel_parallel_batch_cap(&self) -> Option<NonZeroUsize> {
        self.panel_parallel_batch_cap
    }

    /// Sets the per-thread idle byte limit for panel products and elimination.
    /// `None` leaves the buffers of a thread's last ordinary panel product
    /// without a limit. A square quadratic product keeps about four times the
    /// bytes of its result, plus the packing buffers, until
    /// [`release_thread_scratch`](crate::field::panel_gemm::release_thread_scratch)
    /// or another ordinary panel product on that thread frees them.
    /// For elimination and field buffers, `None` divides the last-level cache
    /// by the pool width, or by the global pool width outside a pool (the
    /// per-core share without `parallel`). Unknown cache budgets use private L2.
    /// The same limit applies separately to each small- and word-prime
    /// matvec buffer and to wide split-product scratch. Outside a pool these
    /// use the per-core share. Zero disables retention for these buffers
    /// and the shared workspace, and an ordinary panel product then also frees
    /// its packing buffers before it returns. The separate base-prime GEMM
    /// store is uncapped. See [`crate::field::panel_gemm::release_thread_scratch`].
    #[must_use]
    pub fn with_panel_workspace_retention_bytes(mut self, bytes: Option<usize>) -> Self {
        self.panel_workspace_retention_bytes = bytes;
        self
    }

    /// Returns the caller's override of the shared per-thread workspace limit.
    pub fn panel_workspace_retention_bytes(&self) -> Option<usize> {
        self.panel_workspace_retention_bytes
    }

    #[cfg(not(verify_lean))]
    pub(crate) fn panel_workspace_limit(&self) -> usize {
        self.workspace_limit(true)
    }

    pub(crate) fn scratch_buffer_limit(&self) -> usize {
        self.workspace_limit(false)
    }

    fn workspace_limit(&self, _use_global_pool: bool) -> usize {
        self.panel_workspace_retention_bytes.unwrap_or_else(|| {
            let caches = host_caches();
            // Outside a pool, current_num_threads initialises the global pool.
            #[cfg(feature = "parallel")]
            if caches.last_level_size() != 0
                && (_use_global_pool || rayon::current_thread_index().is_some())
            {
                return (caches.last_level_size() / rayon::current_num_threads()).max(1);
            }
            match caches.last_level_per_core() {
                0 => caches.l2,
                share => share,
            }
        })
    }

    /// Returns the minimum volume for the GEMM AXPY fast path.
    pub fn axpy_fast_path_min_volume(&self) -> usize {
        self.axpy_fast_path_min_volume
    }
}

/// Selector values for prime-field routes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrimeRouteSelectors {
    resident_min_order: usize,
    f64_k_chunk_cap: usize,
}

impl PrimeRouteSelectors {
    /// Builds a validated prime-route selector family.
    ///
    /// Every `usize` order bound is admissible: zero admits every order the
    /// exactness bound allows, and `usize::MAX` admits none.
    ///
    /// # Errors
    ///
    /// Returns [`ProfileError::SelectorOutOfRange`] when `f64_k_chunk_cap` is
    /// zero, because the k-axis walk must advance, or when it exceeds
    /// [`gf2_kernels_simd::fp_medium_f64::K_CHUNK_CAP_MAX`], above which a
    /// chunk's sum leaves the f64 exact-integer range.
    pub fn new(resident_min_order: usize, f64_k_chunk_cap: usize) -> Result<Self, ProfileError> {
        if f64_k_chunk_cap == 0
            || f64_k_chunk_cap > gf2_kernels_simd::fp_medium_f64::K_CHUNK_CAP_MAX
        {
            return Err(out_of_range(
                ProfileFamily::PrimeRoute,
                ProfileField::F64KChunkCap,
                f64_k_chunk_cap as u64,
            ));
        }
        Ok(Self {
            resident_min_order,
            f64_k_chunk_cap,
        })
    }

    /// Minimum order of resident prime factorization, which keeps the
    /// factors in f64 panels. PLE, echelon form, RREF, single-RHS solve and
    /// blocked inverse compare the smaller matrix dimension with this bound.
    /// The route admits a prime field when `(p-1) + r(p-1)²` stays below 2⁵³
    /// at that dimension `r`; a byte prime also needs
    /// [`crate::reference::BytePanelLane::Disabled`]. `usize::MAX` selects word
    /// elimination. The default of four u16 pivot-panel widths
    /// ([`gf2_kernels_simd::fp_medium_ple::KC_U16`]) gives resident
    /// elimination two levels of binary splits above the leaf; the selector
    /// stays under its own exception recorded in `@/issue/767f5dda`.
    pub fn resident_min_order(&self) -> usize {
        self.resident_min_order
    }

    /// Returns the k-axis chunk cap of the f64 cascade.
    ///
    /// The medium-prime ordinary product, fused Schur update and block
    /// Krylov product pass it to their kernels, and resident prime
    /// elimination bounds its update chunk by it. A kernel reduces its
    /// accumulators after every `min(k, cap)` steps, so the cap bounds the
    /// packed B-panel slice one chunk reads. The default
    /// [`gf2_kernels_simd::fp_medium_f64::K_CHUNK_CAP`] is excepted from the
    /// structural clause of `@/inv/structural-performance-defaults` under
    /// `@/issue/767f5dda`; this selector is its override.
    pub fn f64_k_chunk_cap(&self) -> usize {
        self.f64_k_chunk_cap
    }
}

/// The complete set of selector families carried by a profile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CoreSelectors {
    /// Bit-matrix algorithm selectors.
    pub bit_matrix: BitMatrixSelectors,
    /// Structure-of-arrays batch selectors.
    pub soa_batch: SoaBatchSelectors,
    /// M4RM algorithm selectors.
    pub m4rm: M4rmSelectors,
    /// GEMM algorithm selectors.
    pub gemm: GemmSelectors,
    /// Polynomial algorithm selectors.
    pub polynomial: PolynomialSelectors,
    /// Prime-field route selectors.
    pub prime_route: PrimeRouteSelectors,
}

impl CoreSelectors {
    /// The parser-free conservative selector families.
    pub const CONSERVATIVE: Self = Self {
        bit_matrix: BitMatrixSelectors {
            transpose_macro_tile_blocks: None,
        },
        soa_batch: SoaBatchSelectors {
            parallel_chunk_len: crate::compute::SOA_PARALLEL_CHUNK_LEN,
        },
        m4rm: M4rmSelectors {
            parallel_min_worker_bytes: None,
        },
        gemm: GemmSelectors {
            axpy_fast_path_min_volume: crate::field::matrix::GEMM_AXPY_FAST_PATH_THRESHOLD,
            skinny_output_max_bytes: None,
            panel_parallel_batch_cap: None,
            panel_workspace_retention_bytes: None,
        },
        polynomial: PolynomialSelectors {
            karatsuba_min_degree: crate::field::poly::KARATSUBA_THRESHOLD,
            karatsuba_max_out_len: crate::field::poly::NTT_THRESHOLD,
            div_rem_fast_min_len: crate::field::poly::DIV_REM_THRESHOLD,
            subproduct_min_len: crate::field::poly::SUBPRODUCT_THRESHOLD,
        },
        prime_route: PrimeRouteSelectors {
            resident_min_order: 4 * gf2_kernels_simd::fp_medium_ple::KC_U16,
            f64_k_chunk_cap: gf2_kernels_simd::fp_medium_f64::K_CHUNK_CAP,
        },
    };
}

/// Core-owned algorithm selectors carried by the `gf2-core/selectors` section.
#[derive(Clone, PartialEq, Eq)]
pub struct CoreTuning {
    selectors: CoreSelectors,
    #[cfg(feature = "tuning-profile")]
    presence: CorePresence,
}

impl fmt::Debug for CoreTuning {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut debug = formatter.debug_struct("CoreTuning");
        debug.field("selectors", &self.selectors);
        #[cfg(feature = "tuning-profile")]
        {
            debug
                .field("declared_families", &self.presence.families.count_ones())
                .field("declared_fields", &self.presence.fields.count_ones());
        }
        debug.finish()
    }
}

impl CoreTuning {
    /// The parser-free conservative core section.
    pub const CONSERVATIVE: Self = Self {
        selectors: CoreSelectors::CONSERVATIVE,
        #[cfg(feature = "tuning-profile")]
        presence: CorePresence::CONSERVATIVE,
    };

    /// Builds a programmatic core section from validated selector families.
    /// Optional overrides are encoded when set.
    #[must_use]
    pub const fn from_selectors(selectors: CoreSelectors) -> Self {
        Self {
            #[cfg(feature = "tuning-profile")]
            presence: CorePresence::programmatic(&selectors),
            selectors,
        }
    }

    /// Returns the complete core selector view.
    #[must_use]
    pub fn selectors(&self) -> &CoreSelectors {
        &self.selectors
    }

    /// Returns the bit-matrix selector family.
    pub fn bit_matrix(&self) -> &BitMatrixSelectors {
        &self.selectors.bit_matrix
    }

    /// Returns the structure-of-arrays batch selector family.
    pub fn soa_batch(&self) -> &SoaBatchSelectors {
        &self.selectors.soa_batch
    }

    /// Returns the M4RM selector family.
    pub fn m4rm(&self) -> &M4rmSelectors {
        &self.selectors.m4rm
    }

    /// Returns the GEMM selector family.
    pub fn gemm(&self) -> &GemmSelectors {
        &self.selectors.gemm
    }

    /// Returns the polynomial selector family.
    pub fn polynomial(&self) -> &PolynomialSelectors {
        &self.selectors.polynomial
    }

    /// Returns the prime-field route selector family.
    pub fn prime_route(&self) -> &PrimeRouteSelectors {
        &self.selectors.prime_route
    }
}

impl TuningSection for CoreTuning {
    const ID: SectionId = SectionId::from_static("gf2-core/selectors");
    type Selectors = CoreSelectors;

    fn conservative() -> &'static Self {
        &Self::CONSERVATIVE
    }

    fn selectors(&self) -> &Self::Selectors {
        &self.selectors
    }
}

/// Returns the process-wide core tuning section and its resolution provenance.
///
/// This wrapper performs the generic accessor's one `O(log s)` installed
/// section lookup (`s` is the number of installed sections) and does not
/// allocate or lock after process resolution. Call it once at the outer
/// operation boundary rather than from a hot inner loop.
///
/// # Panics
///
/// Panics with [`ActiveSectionInvariant`] only if installed erased storage
/// violates the typed section invariant. Malformed profile input is rejected
/// before installation.
#[must_use]
#[track_caller]
pub fn active() -> ActiveSection<'static, CoreTuning> {
    active_section::<CoreTuning>()
}

/// The per-core cache sizes that structural defaults derive from: CPU 0's,
/// as [`crate::compute::HostCaches::detect`] reads them once per process.
#[must_use]
pub fn host_caches() -> crate::compute::HostCaches {
    crate::compute::HostCaches::detect()
}

#[cfg(feature = "tuning-profile")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CorePresence {
    families: u16,
    fields: u128,
}

#[cfg(feature = "tuning-profile")]
impl CorePresence {
    const M4RM_PARALLEL_MIN_WORKER_BYTES: u128 = 1 << 58;
    const SKINNY_OUTPUT_MAX_BYTES: u128 = 1 << 59;
    const PANEL_WORKSPACE_RETENTION_BYTES: u128 = 1 << 61;
    const TRANSPOSE_MACRO_TILE_BLOCKS: u128 = 1 << 3;
    const PANEL_PARALLEL_BATCH_CAP: u128 = 1 << 53;
    const CONSERVATIVE: Self = Self {
        families: (1 << 1) | (1 << 2) | (1 << 3) | (1 << 7) | (1 << 10) | (1 << 11),
        fields: (1 << 5)
            | (1 << 25)
            | (1 << 29)
            | (1 << 30)
            | (1 << 31)
            | (1 << 32)
            | (1 << 36)
            | (1 << 38),
    };

    const fn programmatic(selectors: &CoreSelectors) -> Self {
        let mut presence = Self::CONSERVATIVE;
        let gemm = &selectors.gemm;
        if selectors.bit_matrix.transpose_macro_tile_blocks.is_some() {
            presence.fields |= Self::TRANSPOSE_MACRO_TILE_BLOCKS;
        }
        if gemm.panel_parallel_batch_cap.is_some() {
            presence.fields |= Self::PANEL_PARALLEL_BATCH_CAP;
        }
        if gemm.panel_workspace_retention_bytes.is_some() {
            presence.fields |= Self::PANEL_WORKSPACE_RETENTION_BYTES;
        }
        if gemm.skinny_output_max_bytes.is_some() {
            presence.fields |= Self::SKINNY_OUTPUT_MAX_BYTES;
        }
        if selectors.m4rm.parallel_min_worker_bytes.is_some() {
            presence.fields |= Self::M4RM_PARALLEL_MIN_WORKER_BYTES;
        }
        presence
    }

    const fn family(self, bit: u16) -> bool {
        self.families & bit != 0
    }

    const fn field(self, bit: u128) -> bool {
        self.fields & bit != 0
    }
}

#[cfg(all(test, feature = "tuning-profile"))]
#[test]
fn core_presence_tracks_fields_independently_across_the_word_boundary() {
    let mut presence = CorePresence {
        families: 0,
        fields: 1,
    };
    let bits = [0, 1, 63, 64, 65].map(|index| {
        presence
            .fields
            .checked_shl(index)
            .unwrap_or_else(|| panic!("selector bit {index} does not fit"))
    });
    for bit in bits {
        presence.fields = bit;
        for candidate in bits {
            assert_eq!(presence.field(candidate), bit == candidate);
        }
    }
}

#[cfg(feature = "tuning-profile")]
const CORE_HARNESS_SCHEMA: &str = "tuning-calibration-v4";

/// Format-2 owner codec for [`CoreTuning`].
#[cfg(feature = "tuning-profile")]
#[derive(Debug)]
pub struct CoreTuningCodec;

#[cfg(feature = "tuning-profile")]
impl CoreTuningCodec {
    /// Measurement-behavior token emitted by the current calibration harness.
    pub const HARNESS_SCHEMA: &'static str = CORE_HARNESS_SCHEMA;
}

#[cfg(feature = "tuning-profile")]
impl SectionCodec<CoreTuning> for CoreTuningCodec {
    const SCHEMA_VERSION: u32 = 1;

    fn validate_measurement(value: &MeasurementProvenance) -> Result<(), SectionError> {
        match value {
            MeasurementProvenance::Inherited => Ok(()),
            MeasurementProvenance::Calibrated { harness_schema, .. }
                if harness_schema.as_str() == CORE_HARNESS_SCHEMA =>
            {
                Ok(())
            }
            MeasurementProvenance::Calibrated { harness_schema, .. } => Err(
                SectionError::unsupported_harness_found(harness_schema, CORE_HARNESS_SCHEMA),
            ),
        }
    }

    fn decode_body(body: CanonicalValue) -> Result<CoreTuning, SectionError> {
        let selectors: JsonSelectors = body.deserialize()?;
        let presence = core_presence(&selectors);
        let bit_matrix = match selectors.bit_matrix {
            Present::Missing => JsonBitMatrix::default(),
            Present::Value(Some(bit_matrix)) => bit_matrix,
            Present::Value(None) => {
                return Err(SectionError::InvalidBody("null bit_matrix family".into()))
            }
        };
        let soa_batch = match selectors.soa_batch {
            Present::Missing => JsonSoaBatch::default(),
            Present::Value(Some(soa_batch)) => soa_batch,
            Present::Value(None) => {
                return Err(SectionError::InvalidBody("null soa_batch family".into()))
            }
        };
        let m4rm = match selectors.m4rm {
            Present::Missing => JsonM4rm::default(),
            Present::Value(Some(m4rm)) => m4rm,
            Present::Value(None) => {
                return Err(SectionError::InvalidBody("null m4rm family".into()))
            }
        };
        let gemm = match selectors.gemm {
            Present::Missing => JsonGemm::default(),
            Present::Value(Some(gemm)) => gemm,
            Present::Value(None) => {
                return Err(SectionError::InvalidBody("null gemm family".into()))
            }
        };
        let polynomial = match selectors.polynomial {
            Present::Missing => JsonPolynomial::default(),
            Present::Value(Some(polynomial)) => polynomial,
            Present::Value(None) => {
                return Err(SectionError::InvalidBody("null polynomial family".into()))
            }
        };
        let prime_route = match selectors.prime_route {
            Present::Missing => JsonPrimeRoute::default(),
            Present::Value(Some(prime_route)) => prime_route,
            Present::Value(None) => {
                return Err(SectionError::InvalidBody("null prime_route family".into()))
            }
        };
        let bit_matrix =
            BitMatrixSelectors::new(section_optional(bit_matrix.transpose_macro_tile_blocks)?)
                .map_err(core_section_error)?;
        let soa_batch = SoaBatchSelectors::new(
            section_optional(soa_batch.parallel_chunk_len)?.unwrap_or(
                CoreTuning::CONSERVATIVE
                    .selectors
                    .soa_batch
                    .parallel_chunk_len,
            ),
        )
        .map_err(core_section_error)?;
        let parallel_min_worker_bytes = section_optional(m4rm.parallel_min_worker_bytes)?
            .map(|bytes| {
                NonZeroUsize::new(bytes).ok_or_else(|| {
                    core_section_error(out_of_range(
                        ProfileFamily::M4rm,
                        ProfileField::ParallelMinWorkerBytes,
                        bytes as u64,
                    ))
                })
            })
            .transpose()?;
        let m4rm =
            M4rmSelectors::default().with_parallel_min_worker_bytes(parallel_min_worker_bytes);
        let batch_cap = section_optional(gemm.panel_parallel_batch_cap)?
            .map(|n| {
                NonZeroUsize::new(n).ok_or_else(|| {
                    core_section_error(out_of_range(
                        ProfileFamily::Gemm,
                        ProfileField::PanelParallelBatchCap,
                        0u64,
                    ))
                })
            })
            .transpose()?;
        let gemm = GemmSelectors::new(
            section_optional(gemm.axpy_fast_path_min_volume)?.unwrap_or(
                CoreTuning::CONSERVATIVE
                    .selectors
                    .gemm
                    .axpy_fast_path_min_volume,
            ),
        )
        .with_skinny_output_max_bytes(
            section_optional(gemm.skinny_output_max_bytes)?.and_then(NonZeroUsize::new),
        )
        .with_panel_parallel_batch_cap(batch_cap)
        .with_panel_workspace_retention_bytes(section_optional(
            gemm.panel_workspace_retention_bytes,
        )?);
        let polynomial = PolynomialSelectors::new(
            section_optional(polynomial.karatsuba_min_degree)?.unwrap_or(
                CoreTuning::CONSERVATIVE
                    .selectors
                    .polynomial
                    .karatsuba_min_degree,
            ),
            section_optional(polynomial.karatsuba_max_out_len)?.unwrap_or(
                CoreTuning::CONSERVATIVE
                    .selectors
                    .polynomial
                    .karatsuba_max_out_len,
            ),
            section_optional(polynomial.div_rem_fast_min_len)?.unwrap_or(
                CoreTuning::CONSERVATIVE
                    .selectors
                    .polynomial
                    .div_rem_fast_min_len,
            ),
            section_optional(polynomial.subproduct_min_len)?.unwrap_or(
                CoreTuning::CONSERVATIVE
                    .selectors
                    .polynomial
                    .subproduct_min_len,
            ),
        )
        .map_err(core_section_error)?;
        let prime_route = PrimeRouteSelectors::new(
            section_optional(prime_route.resident_min_order)?.unwrap_or(
                CoreTuning::CONSERVATIVE
                    .selectors
                    .prime_route
                    .resident_min_order,
            ),
            section_optional(prime_route.f64_k_chunk_cap)?.unwrap_or(
                CoreTuning::CONSERVATIVE
                    .selectors
                    .prime_route
                    .f64_k_chunk_cap,
            ),
        )
        .map_err(core_section_error)?;
        let selectors = CoreSelectors {
            bit_matrix,
            soa_batch,
            m4rm,
            gemm,
            polynomial,
            prime_route,
        };
        Ok(CoreTuning {
            selectors,
            presence,
        })
    }

    fn encode_body(section: &CoreTuning) -> Result<CanonicalValue, SectionError> {
        let mut families = std::collections::BTreeMap::<
            &'static str,
            std::collections::BTreeMap<&'static str, CanonicalValue>,
        >::new();
        encode_core_body(section, &mut families)?;
        CanonicalValue::serialize(&families)
    }
}

#[cfg(feature = "tuning-profile")]
fn section_optional<T>(value: Present<T>) -> Result<Option<T>, SectionError> {
    match value {
        Present::Missing => Ok(None),
        Present::Value(Some(value)) => Ok(Some(value)),
        Present::Value(None) => Err(SectionError::InvalidBody(
            "selector fields cannot be null".to_owned(),
        )),
    }
}

#[cfg(feature = "tuning-profile")]
fn core_section_error(error: ProfileError) -> SectionError {
    match error {
        ProfileError::SelectorOutOfRange {
            family,
            field,
            value,
        } => SectionError::SelectorOutOfRange {
            family: family.as_str(),
            field: field.as_str(),
            value,
        },
        error => SectionError::InvalidBody(error.to_string()),
    }
}

#[cfg(feature = "tuning-profile")]
fn core_presence(selectors: &JsonSelectors) -> CorePresence {
    let mut presence = CorePresence {
        families: 0,
        fields: 0,
    };
    macro_rules! family {
        ($member:ident, $family_bit:expr, [$($field:ident => $field_bit:expr),* $(,)?]) => {
            if let Present::Value(value) = &selectors.$member {
                presence.families |= $family_bit;
                if let Some(value) = value {
                    $(if matches!(value.$field, Present::Value(Some(_))) {
                        presence.fields |= $field_bit;
                    })*
                }
            }
        };
    }
    family!(
        bit_matrix,
        1 << 1,
        [transpose_macro_tile_blocks => CorePresence::TRANSPOSE_MACRO_TILE_BLOCKS]
    );
    family!(
        soa_batch,
        1 << 2,
        [parallel_chunk_len => 1 << 5]
    );
    family!(
        m4rm,
        1 << 3,
        [
            parallel_min_worker_bytes => CorePresence::M4RM_PARALLEL_MIN_WORKER_BYTES,
        ]
    );
    family!(
        gemm,
        1 << 7,
        [
            axpy_fast_path_min_volume => 1 << 25,
            panel_parallel_batch_cap => CorePresence::PANEL_PARALLEL_BATCH_CAP,
            panel_workspace_retention_bytes => CorePresence::PANEL_WORKSPACE_RETENTION_BYTES,
            skinny_output_max_bytes => CorePresence::SKINNY_OUTPUT_MAX_BYTES,
        ]
    );
    family!(
        polynomial,
        1 << 10,
        [
            karatsuba_min_degree => 1 << 29,
            karatsuba_max_out_len => 1 << 30,
            div_rem_fast_min_len => 1 << 31,
            subproduct_min_len => 1 << 32,
        ]
    );
    family!(
        prime_route,
        1 << 11,
        [
            resident_min_order => 1 << 36,
            f64_k_chunk_cap => 1 << 38,
        ]
    );
    presence
}

#[cfg(feature = "tuning-profile")]
fn encode_core_body(
    section: &CoreTuning,
    families: &mut std::collections::BTreeMap<
        &'static str,
        std::collections::BTreeMap<&'static str, CanonicalValue>,
    >,
) -> Result<(), SectionError> {
    let presence = section.presence;
    let selectors = &section.selectors;
    macro_rules! family {
        ($name:literal, $family_bit:expr, [$($field_name:literal => $field_bit:expr => $value:expr),* $(,)?]) => {
            if presence.family($family_bit) {
                let mut values = std::collections::BTreeMap::new();
                $(if presence.field($field_bit) {
                    values.insert($field_name, CanonicalValue::serialize(&$value)?);
                })*
                families.insert($name, values);
            }
        };
    }
    family!(
        "bit_matrix",
        1 << 1,
        [
            "transpose_macro_tile_blocks" => CorePresence::TRANSPOSE_MACRO_TILE_BLOCKS => selectors.bit_matrix.transpose_macro_tile_blocks.expect("declared transpose tile"),
        ]
    );
    family!(
        "soa_batch",
        1 << 2,
        [
            "parallel_chunk_len" => 1 << 5 => selectors.soa_batch.parallel_chunk_len,
        ]
    );
    family!(
        "m4rm",
        1 << 3,
        [
            "parallel_min_worker_bytes" => CorePresence::M4RM_PARALLEL_MIN_WORKER_BYTES => selectors.m4rm.parallel_min_worker_bytes.expect("declared M4RM threshold").get(),
        ]
    );
    family!(
        "gemm",
        1 << 7,
        [
            "axpy_fast_path_min_volume" => 1 << 25 => selectors.gemm.axpy_fast_path_min_volume,
            "panel_parallel_batch_cap" => CorePresence::PANEL_PARALLEL_BATCH_CAP => selectors.gemm.panel_parallel_batch_cap.expect("declared batch cap"),
            "panel_workspace_retention_bytes" => CorePresence::PANEL_WORKSPACE_RETENTION_BYTES => selectors.gemm.panel_workspace_retention_bytes.expect("declared retention limit"),
            "skinny_output_max_bytes" => CorePresence::SKINNY_OUTPUT_MAX_BYTES => selectors.gemm.skinny_output_max_bytes.map_or(0, NonZeroUsize::get),
        ]
    );
    family!(
        "polynomial",
        1 << 10,
        [
            "karatsuba_min_degree" => 1 << 29 => selectors.polynomial.karatsuba_min_degree,
            "karatsuba_max_out_len" => 1 << 30 => selectors.polynomial.karatsuba_max_out_len,
            "div_rem_fast_min_len" => 1 << 31 => selectors.polynomial.div_rem_fast_min_len,
            "subproduct_min_len" => 1 << 32 => selectors.polynomial.subproduct_min_len,
        ]
    );
    family!(
        "prime_route",
        1 << 11,
        [
            "resident_min_order" => 1 << 36 => selectors.prime_route.resident_min_order,
            "f64_k_chunk_cap" => 1 << 38 => selectors.prime_route.f64_k_chunk_cap,
        ]
    );
    Ok(())
}

#[derive(Clone, Debug)]
enum ProfileText {
    Owned(String),
}

impl ProfileText {
    fn as_str(&self) -> &str {
        match self {
            Self::Owned(value) => value,
        }
    }
}

fn is_kebab_case(value: &str) -> bool {
    if value.is_empty() || value.starts_with('-') || value.ends_with('-') {
        return false;
    }
    let mut previous_hyphen = false;
    for byte in value.bytes() {
        if byte == b'-' {
            if previous_hyphen {
                return false;
            }
            previous_hyphen = true;
        } else if byte.is_ascii_lowercase() || byte.is_ascii_digit() {
            previous_hyphen = false;
        } else {
            return false;
        }
    }
    true
}

fn is_lower_hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn is_rfc3339_utc(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() < 20
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes[10] != b'T'
        || bytes[13] != b':'
        || bytes[16] != b':'
        || *bytes.last().unwrap_or(&0) != b'Z'
    {
        return false;
    }
    if !bytes[..4]
        .iter()
        .chain(bytes[5..7].iter())
        .chain(bytes[8..10].iter())
        .chain(bytes[11..13].iter())
        .chain(bytes[14..16].iter())
        .chain(bytes[17..19].iter())
        .all(u8::is_ascii_digit)
    {
        return false;
    }
    if bytes.len() > 20
        && (bytes[19] != b'.'
            || bytes[20..bytes.len() - 1].is_empty()
            || !bytes[20..bytes.len() - 1].iter().all(u8::is_ascii_digit))
    {
        return false;
    }
    let number = |start: usize, end: usize| {
        value.as_bytes()[start..end]
            .iter()
            .fold(0_u32, |total, byte| total * 10 + u32::from(byte - b'0'))
    };
    let month = number(5, 7);
    let day = number(8, 10);
    let year = number(0, 4);
    let hour = number(11, 13);
    let minute = number(14, 16);
    let second = number(17, 19);
    let days_in_month = match month {
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    };
    (1..=12).contains(&month)
        && (1..=days_in_month).contains(&day)
        && hour <= 23
        && minute <= 59
        && second <= 60
}

fn out_of_range(family: ProfileFamily, field: ProfileField, value: impl Into<u64>) -> ProfileError {
    ProfileError::SelectorOutOfRange {
        family,
        field,
        value: value.into(),
    }
}

#[cfg(feature = "tuning-profile")]
#[derive(Default)]
enum Present<T> {
    #[default]
    Missing,
    Value(Option<T>),
}

#[cfg(feature = "tuning-profile")]
impl<'de, T> Deserialize<'de> for Present<T>
where
    T: Deserialize<'de>,
{
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        Option::<T>::deserialize(deserializer).map(Self::Value)
    }
}

#[cfg(feature = "tuning-profile")]
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct JsonSelectors {
    bit_matrix: Present<JsonBitMatrix>,
    soa_batch: Present<JsonSoaBatch>,
    m4rm: Present<JsonM4rm>,
    gemm: Present<JsonGemm>,
    polynomial: Present<JsonPolynomial>,
    prime_route: Present<JsonPrimeRoute>,
}

#[cfg(feature = "tuning-profile")]
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct JsonBitMatrix {
    transpose_macro_tile_blocks: Present<usize>,
}

#[cfg(feature = "tuning-profile")]
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct JsonSoaBatch {
    parallel_chunk_len: Present<usize>,
}

#[cfg(feature = "tuning-profile")]
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct JsonM4rm {
    parallel_min_worker_bytes: Present<usize>,
}

#[cfg(feature = "tuning-profile")]
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct JsonGemm {
    axpy_fast_path_min_volume: Present<usize>,
    panel_parallel_batch_cap: Present<usize>,
    panel_workspace_retention_bytes: Present<usize>,
    skinny_output_max_bytes: Present<usize>,
}

#[cfg(feature = "tuning-profile")]
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct JsonPolynomial {
    karatsuba_min_degree: Present<usize>,
    karatsuba_max_out_len: Present<usize>,
    div_rem_fast_min_len: Present<usize>,
    subproduct_min_len: Present<usize>,
}

#[cfg(feature = "tuning-profile")]
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct JsonPrimeRoute {
    resident_min_order: Present<usize>,
    f64_k_chunk_cap: Present<usize>,
}

//! Typed execution tuning: [`PreparedEnvelope`] is the one installable
//! container for crate-owned [`TuningSection`] values. Installation and first
//! access race through one process-wide authority: installation wins once,
//! while access before install permanently resolves missing sections to their
//! owner defaults. With the `tuning-profile` feature, an explicit
//! `ProfileRegistry` strictly decodes or encodes canonical format-2 envelopes.
//!
//! Give each core selector its own presence bit in the decoder and encoder.
//! Selectors that are encoded as a group share one bit. Declaring any member
//! causes all members to be encoded with their resolved values. These masks
//! are internal. Format-2 profiles record declarations as JSON keys.
//!
//! # Examples
//!
//! ```
//! use gf2_core::tuning::{
//!     self, BitBackendSelectors, CompiledProfileProvenance, CoreSelectors,
//!     CoreTuning, PreparedEnvelope, ProfileId,
//! };
//!
//! let mut selectors = CoreSelectors::CONSERVATIVE.clone();
//! selectors.bit_backend = BitBackendSelectors::try_new(Some(16)).unwrap();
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
//! assert_eq!(tuning::active().bit_backend().simd_min_words(), Some(16));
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
    /// The bit-backend selector family.
    BitBackend,
    /// The bit-matrix selector family.
    BitMatrix,
    /// The structure-of-arrays batch selector family.
    SoaBatch,
    /// The M4RM selector family.
    M4rm,
    /// The dense-inverse selector family.
    DenseInverse,
    /// The triangular-solve selector family.
    Triangular,
    /// The PLE selector family.
    Ple,
    /// The GEMM selector family.
    Gemm,
    /// The field-vector selector family.
    FieldVec,
    /// The characteristic-polynomial selector family.
    Charpoly,
    /// The polynomial selector family.
    Polynomial,
    /// The prime-route selector family.
    PrimeRoute,
    /// The extension-field selector family.
    ExtensionField,
    /// The sparse-matrix selector family.
    Sparse,
}

impl fmt::Display for ProfileFamily {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl ProfileFamily {
    const fn as_str(self) -> &'static str {
        match self {
            Self::BitBackend => "bit_backend",
            Self::BitMatrix => "bit_matrix",
            Self::SoaBatch => "soa_batch",
            Self::M4rm => "m4rm",
            Self::DenseInverse => "dense_inverse",
            Self::Triangular => "triangular",
            Self::Ple => "ple",
            Self::Gemm => "gemm",
            Self::FieldVec => "field_vec",
            Self::Charpoly => "charpoly",
            Self::Polynomial => "polynomial",
            Self::PrimeRoute => "prime_route",
            Self::ExtensionField => "extension_field",
            Self::Sparse => "sparse",
        }
    }
}

/// The closed vocabulary of fields that can be named by validation errors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProfileField {
    /// The SIMD word-count threshold.
    SimdMinWords,
    /// The Karatsuba degree threshold.
    KaratsubaMinDegree,
    /// The Karatsuba output-length ceiling.
    KaratsubaMaxOutLen,
    /// The fast division/remainder length threshold.
    DivRemFastMinLen,
    /// The subproduct-tree length threshold.
    SubproductMinLen,
    /// The fast interpolation point-count threshold.
    InterpolateFastMinPoints,
    /// The matrix-vector SIMD word-count threshold.
    MatvecSimdMinWords,
    /// The simple-transpose block-count ceiling.
    TransposeSimpleMaxBlocks,
    /// The transpose macro-tile block extent.
    TransposeMacroTileBlocks,
    /// The structure-of-arrays parallelization length threshold.
    ParallelMinLen,
    /// The structure-of-arrays parallel chunk length.
    ParallelChunkLen,
    /// Inner columns per M4RM table.
    TableWidth,
    /// M4RM tables per output pass.
    TableCount,
    /// Output rows per M4RM block.
    RowBlock,
    /// The per-worker output work threshold for the Rayon M4RM product.
    ParallelMinWorkerBytes,
    /// The M4RI inversion dimension threshold.
    M4riMinDim,
    /// The blocked inversion dimension threshold.
    BlockedMinDim,
    /// The blocked triangular-solve dimension threshold.
    TrsmBlockedMinDim,
    /// The blocked triangular-solve panel-row extent.
    TrsmPanelRows,
    /// The minimum dimension for the Winograd GEMM path.
    WinogradMinDim,
    /// The minimum number of simultaneously runnable panel products.
    PanelParallelMinProducts,
    /// Output rows per GF(2^8) GEMM task.
    Gf256GemmRowGrain,
    /// Extra L2 lines per aligned GF(2^8) right operand row.
    Gf256GemmPaddingLines,
    /// The minimum square order for bit-sliced Karatsuba over GF(2^8).
    Gf256KaratsubaMinOrder,
    /// The cap on concurrently staged recursive Karatsuba pairs.
    PanelParallelBatchCap,
    /// The maximum dimension for triangular base cases.
    BaseCaseMaxDim,
    /// The recursive PLE panel-width ceiling.
    PanelBaseMaxCols,
    /// The maximum width for the scalar PLE base case.
    ScalarBaseMaxCols,
    /// The maximum byte-lane PLE panel width: the conservative default is
    /// the tuned L1d blocking factor, and the admissible maximum is the
    /// kernel's asserted structural scratch bound.
    PanelByteLaneMaxCols,
    /// The maximum u16-lane PLE panel width: the conservative default is the
    /// tuned L1d blocking factor, and the admissible maximum is the kernel's
    /// asserted structural scratch bound.
    PanelU16LaneMaxCols,
    /// The blocked PLE back-substitution dimension threshold.
    BlockedBackSubMinDim,
    /// The GEMM row-tile extent.
    RowTile,
    /// The GEMM column-tile extent.
    ColTile,
    /// The small-prime GEMM row-panel width.
    ByteRowPanelCols,
    /// The GEMM AXPY fast-path volume threshold.
    AxpyFastPathMinVolume,
    /// The field-vector dot-product chunk extent.
    DotChunkLen,
    /// The Keller-Gehrig dimension threshold.
    KellerGehrigMinDim,
    /// The minimal-polynomial early-stop confidence margin.
    MinpolyEarlyStopBits,
    /// The F32 prime-route threshold.
    F32MinPrime,
    /// The F32 column-count threshold.
    F32MinCols,
    /// The F64 column-count threshold.
    F64MinCols,
    /// The k-axis chunk cap of the F32 route.
    F32KChunkCap,
    /// The k-axis chunk cap of the F64 route.
    F64KChunkCap,
    /// The fixed-coordinate sparse matvec switch.
    FixedSparseMatvecCoordinates,
    /// The fixed packed-output decoder switch for sparse matmat.
    FixedSparseMatmatDecode,
    /// The forward sparse polynomial-convolution switch.
    SparseConvolution,
    /// The whole-operation compiled tower presentation.
    TowerFlatRoute,
    /// The product route of sparse-times-sparse matmul.
    SparseMatmulRoute,
    /// The row count per block of the default block-CSR layout.
    BlockCsrDefaultRows,
    /// The sparse RREF pivot-column lookahead.
    RrefPivotLookahead,
    /// The maximum extension degree for direct sparse RREF products.
    RrefDirectMaxDegree,
}

impl fmt::Display for ProfileField {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl ProfileField {
    const fn as_str(self) -> &'static str {
        match self {
            Self::SimdMinWords => "simd_min_words",
            Self::KaratsubaMinDegree => "karatsuba_min_degree",
            Self::KaratsubaMaxOutLen => "karatsuba_max_out_len",
            Self::DivRemFastMinLen => "div_rem_fast_min_len",
            Self::SubproductMinLen => "subproduct_min_len",
            Self::InterpolateFastMinPoints => "interpolate_fast_min_points",
            Self::MatvecSimdMinWords => "matvec_simd_min_words",
            Self::TransposeSimpleMaxBlocks => "transpose_simple_max_blocks",
            Self::TransposeMacroTileBlocks => "transpose_macro_tile_blocks",
            Self::ParallelMinLen => "parallel_min_len",
            Self::ParallelChunkLen => "parallel_chunk_len",
            Self::TableWidth => "table_width",
            Self::TableCount => "table_count",
            Self::RowBlock => "row_block",
            Self::ParallelMinWorkerBytes => "parallel_min_worker_bytes",
            Self::M4riMinDim => "m4ri_min_dim",
            Self::BlockedMinDim => "blocked_min_dim",
            Self::TrsmBlockedMinDim => "trsm_blocked_min_dim",
            Self::TrsmPanelRows => "trsm_panel_rows",
            Self::WinogradMinDim => "winograd_min_dim",
            Self::PanelParallelMinProducts => "panel_parallel_min_products",
            Self::Gf256GemmRowGrain => "gf256_gemm_row_grain",
            Self::Gf256GemmPaddingLines => "gf256_gemm_padding_lines",
            Self::Gf256KaratsubaMinOrder => "gf256_karatsuba_min_order",
            Self::PanelParallelBatchCap => "panel_parallel_batch_cap",
            Self::BaseCaseMaxDim => "base_case_max_dim",
            Self::PanelBaseMaxCols => "panel_base_max_cols",
            Self::ScalarBaseMaxCols => "scalar_base_max_cols",
            Self::PanelByteLaneMaxCols => "panel_byte_lane_max_cols",
            Self::PanelU16LaneMaxCols => "panel_u16_lane_max_cols",
            Self::BlockedBackSubMinDim => "blocked_back_sub_min_dim",
            Self::RowTile => "row_tile",
            Self::ColTile => "col_tile",
            Self::ByteRowPanelCols => "byte_row_panel_cols",
            Self::AxpyFastPathMinVolume => "axpy_fast_path_min_volume",
            Self::DotChunkLen => "dot_chunk_len",
            Self::KellerGehrigMinDim => "keller_gehrig_min_dim",
            Self::MinpolyEarlyStopBits => "minpoly_early_stop_bits",
            Self::F32MinPrime => "f32_min_prime",
            Self::F32MinCols => "f32_min_cols",
            Self::F64MinCols => "f64_min_cols",
            Self::F32KChunkCap => "f32_k_chunk_cap",
            Self::F64KChunkCap => "f64_k_chunk_cap",
            Self::FixedSparseMatvecCoordinates => "fixed_sparse_matvec_coordinates",
            Self::FixedSparseMatmatDecode => "fixed_sparse_matmat_decode",
            Self::SparseConvolution => "sparse_convolution",
            Self::TowerFlatRoute => "tower_flat_route",
            Self::SparseMatmulRoute => "sparse_matmul_route",
            Self::BlockCsrDefaultRows => "block_csr_default_rows",
            Self::RrefDirectMaxDegree => "rref_direct_max_degree",
            Self::RrefPivotLookahead => "rref_pivot_lookahead",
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
        id: String,
        /// Version found in the section wrapper.
        found: u32,
        /// Version supported by the registered owner codec.
        supported: u32,
    },
    /// A section's calibrated evidence names an unsupported harness behavior.
    UnsupportedHarnessSchema {
        /// Stable identity of the section interpreting the token.
        id: String,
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
        id: String,
    },
    /// A profile or prepared-envelope builder received a duplicate section ID.
    DuplicateSectionId {
        /// Stable identity that appeared more than once.
        id: String,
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
        id: String,
        /// Expected Rust type name.
        expected_type: &'static str,
        /// Stored Rust type name.
        stored_type: &'static str,
    },
    /// An owner codec rejected its section body or measurement provenance.
    InvalidSection {
        /// Stable identity of the rejected section.
        id: String,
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

/// Selector values for the bit-buffer backend family.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BitBackendSelectors {
    simd_min_words: Option<usize>,
}

impl BitBackendSelectors {
    /// Builds a validated bit-backend selector family. `None` derives the
    /// threshold from the vector width, and a profile encodes it by omission.
    ///
    /// Every `usize` word count is admissible, including zero, because zero
    /// means that the gated route is eligible for every buffer when the
    /// feature is available.
    pub fn try_new(simd_min_words: Option<usize>) -> Result<Self, ProfileError> {
        Ok(Self { simd_min_words })
    }

    /// Returns the caller's override of the SIMD threshold in words of the
    /// `resolve_*` functions of [`crate::kernels::ops`]: `resolve_xor_inplace`,
    /// `resolve_xor_sources`, `resolve_xor_table_rows`,
    /// `resolve_xor_table_rows_indexed`, `resolve_popcount` and
    /// `resolve_and_popcount`, with the routes `popcount_route` and
    /// `and_popcount_route` report. It thereby moves the row XORs of the dense
    /// and sparse matrix products and of M4RI elimination, which bind their
    /// XOR through these functions.
    /// `None` keeps the selected bundle's vector width.
    ///
    /// The direct word operations of [`crate::kernels::ops`] (`xor_inplace`,
    /// `and_inplace`, `or_inplace`, `not_inplace`, `popcount`,
    /// `and_popcount`), and every caller of them such as the `BitVec`
    /// operations, route at the compile-time vector width that
    /// [`crate::kernels::select_backend_for_size`] reports and ignore this
    /// value.
    ///
    /// The first `resolve_*` call reads the installed value once.
    pub fn simd_min_words(&self) -> Option<usize> {
        self.simd_min_words
    }
}

/// Selector values for polynomial algorithms.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PolynomialSelectors {
    karatsuba_min_degree: usize,
    karatsuba_max_out_len: usize,
    div_rem_fast_min_len: usize,
    subproduct_min_len: usize,
    interpolate_fast_min_points: usize,
}

impl PolynomialSelectors {
    /// Builds a validated polynomial selector family.
    ///
    /// # Errors
    ///
    /// Returns [`ProfileError::SelectorOutOfRange`] when a bounded threshold
    /// that must be positive is zero. The Karatsuba output-length ceiling may
    /// be zero.
    pub fn try_new(
        karatsuba_min_degree: usize,
        karatsuba_max_out_len: usize,
        div_rem_fast_min_len: usize,
        subproduct_min_len: usize,
        interpolate_fast_min_points: usize,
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
        if interpolate_fast_min_points == 0 {
            return Err(out_of_range(
                ProfileFamily::Polynomial,
                ProfileField::InterpolateFastMinPoints,
                interpolate_fast_min_points as u64,
            ));
        }
        Ok(Self {
            karatsuba_min_degree,
            karatsuba_max_out_len,
            div_rem_fast_min_len,
            subproduct_min_len,
            interpolate_fast_min_points,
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

    /// Returns the minimum point count for fast interpolation.
    pub fn interpolate_fast_min_points(&self) -> usize {
        self.interpolate_fast_min_points
    }
}

/// Selector values for bit-matrix algorithms.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BitMatrixSelectors {
    matvec_simd_min_words: usize,
    transpose_simple_max_blocks: usize,
    transpose_macro_tile_blocks: usize,
}

impl BitMatrixSelectors {
    /// Builds a validated bit-matrix selector family.
    ///
    /// # Errors
    ///
    /// Returns [`ProfileError::SelectorOutOfRange`] when
    /// `transpose_macro_tile_blocks` is zero because the macro-tile walk must
    /// advance by at least one block.
    pub fn try_new(
        matvec_simd_min_words: usize,
        transpose_simple_max_blocks: usize,
        transpose_macro_tile_blocks: usize,
    ) -> Result<Self, ProfileError> {
        if transpose_macro_tile_blocks == 0 {
            return Err(out_of_range(
                ProfileFamily::BitMatrix,
                ProfileField::TransposeMacroTileBlocks,
                transpose_macro_tile_blocks as u64,
            ));
        }
        Ok(Self {
            matvec_simd_min_words,
            transpose_simple_max_blocks,
            transpose_macro_tile_blocks,
        })
    }

    /// Returns the minimum word count for matrix-vector SIMD.
    pub fn matvec_simd_min_words(&self) -> usize {
        self.matvec_simd_min_words
    }

    /// Returns the maximum block count for simple transpose.
    pub fn transpose_simple_max_blocks(&self) -> usize {
        self.transpose_simple_max_blocks
    }

    /// Returns the macro-tile block extent for transpose.
    pub fn transpose_macro_tile_blocks(&self) -> usize {
        self.transpose_macro_tile_blocks
    }
}

/// Selector values for structure-of-arrays batch algorithms.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SoaBatchSelectors {
    parallel_min_len: usize,
    parallel_chunk_len: usize,
}

impl SoaBatchSelectors {
    /// Builds a validated structure-of-arrays batch selector family.
    ///
    /// # Errors
    ///
    /// Returns [`ProfileError::SelectorOutOfRange`] when
    /// `parallel_chunk_len` is zero because parallel chunks must advance.
    pub fn try_new(
        parallel_min_len: usize,
        parallel_chunk_len: usize,
    ) -> Result<Self, ProfileError> {
        if parallel_chunk_len == 0 {
            return Err(out_of_range(
                ProfileFamily::SoaBatch,
                ProfileField::ParallelChunkLen,
                parallel_chunk_len as u64,
            ));
        }
        Ok(Self {
            parallel_min_len,
            parallel_chunk_len,
        })
    }

    /// Returns the minimum batch length for parallel execution.
    pub fn parallel_min_len(&self) -> usize {
        self.parallel_min_len
    }

    /// Returns the parallel batch chunk length.
    pub fn parallel_chunk_len(&self) -> usize {
        self.parallel_chunk_len
    }
}

/// Selector values for M4RM algorithms.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct M4rmSelectors {
    table_width: Option<usize>,
    table_count: Option<usize>,
    row_block: Option<usize>,
    parallel_min_worker_bytes: Option<NonZeroUsize>,
}

impl M4rmSelectors {
    /// Overrides inner columns per table, tables per pass and rows per block.
    /// Each omitted extent follows [the product schedule](crate::alg::m4rm::m4rm_schedule_route).
    ///
    /// # Errors
    ///
    /// Returns [`ProfileError::SelectorOutOfRange`] for zero extents, more
    /// than eight tables or more than eight bits per table.
    pub fn try_new(
        table_width: Option<usize>,
        table_count: Option<usize>,
        row_block: Option<usize>,
    ) -> Result<Self, ProfileError> {
        use gf2_kernels_simd::ProductRows;
        for (field, value, limit) in [
            (
                ProfileField::TableWidth,
                table_width,
                ProductRows::MAX_WIDTH,
            ),
            (
                ProfileField::TableCount,
                table_count,
                ProductRows::MAX_TABLES,
            ),
            (ProfileField::RowBlock, row_block, usize::MAX),
        ] {
            if let Some(value) = value.filter(|v| !(1..=limit).contains(v)) {
                return Err(out_of_range(ProfileFamily::M4rm, field, value as u64));
            }
        }
        Ok(Self {
            table_width,
            table_count,
            row_block,
            parallel_min_worker_bytes: None,
        })
    }

    /// Inner columns per table, if specified.
    pub fn table_width(&self) -> Option<usize> {
        self.table_width
    }

    /// Tables per pass, if specified.
    pub fn table_count(&self) -> Option<usize> {
        self.table_count
    }

    /// Output rows per block, if specified.
    pub fn row_block(&self) -> Option<usize> {
        self.row_block
    }

    /// Overrides the minimum estimated output bytes per worker for Rayon
    /// multiplication. `None` derives the minimum from the M4RM schedule.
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

/// Selector values for dense matrix inversion.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DenseInverseSelectors {
    m4ri_min_dim: usize,
    blocked_min_dim: usize,
}

impl DenseInverseSelectors {
    /// Builds a validated dense-inverse selector family.
    ///
    /// # Errors
    ///
    /// Returns [`ProfileError::SelectorOutOfRange`] when `blocked_min_dim` is
    /// zero because blocked inversion requires a positive dimension.
    pub fn try_new(m4ri_min_dim: usize, blocked_min_dim: usize) -> Result<Self, ProfileError> {
        if blocked_min_dim == 0 {
            return Err(out_of_range(
                ProfileFamily::DenseInverse,
                ProfileField::BlockedMinDim,
                blocked_min_dim as u64,
            ));
        }
        Ok(Self {
            m4ri_min_dim,
            blocked_min_dim,
        })
    }

    /// Returns the minimum dimension for M4RI inversion.
    pub fn m4ri_min_dim(&self) -> usize {
        self.m4ri_min_dim
    }

    /// Returns the minimum dimension for blocked inversion.
    pub fn blocked_min_dim(&self) -> usize {
        self.blocked_min_dim
    }
}

/// Selector values for triangular solves.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TriangularSelectors {
    trsm_blocked_min_dim: usize,
    trsm_panel_rows: usize,
    base_case_max_dim: usize,
}

impl TriangularSelectors {
    /// Builds a validated triangular selector family.
    ///
    /// # Errors
    ///
    /// Returns [`ProfileError::SelectorOutOfRange`] when `trsm_panel_rows` or
    /// `base_case_max_dim` is zero because both dimensions must be positive.
    pub fn try_new(
        trsm_blocked_min_dim: usize,
        trsm_panel_rows: usize,
        base_case_max_dim: usize,
    ) -> Result<Self, ProfileError> {
        if trsm_panel_rows == 0 {
            return Err(out_of_range(
                ProfileFamily::Triangular,
                ProfileField::TrsmPanelRows,
                trsm_panel_rows as u64,
            ));
        }
        if base_case_max_dim == 0 {
            return Err(out_of_range(
                ProfileFamily::Triangular,
                ProfileField::BaseCaseMaxDim,
                base_case_max_dim as u64,
            ));
        }
        Ok(Self {
            trsm_blocked_min_dim,
            trsm_panel_rows,
            base_case_max_dim,
        })
    }

    /// Minimum dimension for blocked triangular solves. Zero also overrides
    /// the field’s automatic right-hand-side width threshold.
    pub fn trsm_blocked_min_dim(&self) -> usize {
        self.trsm_blocked_min_dim
    }

    /// Returns the row extent of a blocked triangular panel. Resident
    /// binary64 elimination packs this many multiplier rows together to
    /// reuse each solved strip across their updates.
    pub fn trsm_panel_rows(&self) -> usize {
        self.trsm_panel_rows
    }

    /// Returns the maximum dimension for triangular base cases.
    pub fn base_case_max_dim(&self) -> usize {
        self.base_case_max_dim
    }
}

/// Selector values for PLE decomposition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PleSelectors {
    panel_base_max_cols: Option<usize>,
    blocked_back_sub_min_dim: usize,
    scalar_base_max_cols: usize,
    panel_byte_lane_max_cols: usize,
    panel_u16_lane_max_cols: usize,
}

impl PleSelectors {
    /// Builds a validated PLE selector family. Pass `None` to derive panel
    /// widths separately for the ordinary and packed-byte walks. A positive
    /// explicit width sets both. `Some(0)` is invalid.
    ///
    /// # Errors
    ///
    /// Returns [`ProfileError::SelectorOutOfRange`] when a panel base, scalar
    /// base or u16-lane width is zero, or when a SIMD panel width exceeds its
    /// kernel's asserted bound.
    pub fn try_new(
        panel_base_max_cols: Option<usize>,
        blocked_back_sub_min_dim: usize,
        scalar_base_max_cols: usize,
        panel_byte_lane_max_cols: usize,
        panel_u16_lane_max_cols: usize,
    ) -> Result<Self, ProfileError> {
        if panel_base_max_cols == Some(0) {
            return Err(out_of_range(
                ProfileFamily::Ple,
                ProfileField::PanelBaseMaxCols,
                0u64,
            ));
        }
        if scalar_base_max_cols == 0 {
            return Err(out_of_range(
                ProfileFamily::Ple,
                ProfileField::ScalarBaseMaxCols,
                scalar_base_max_cols as u64,
            ));
        }
        if panel_byte_lane_max_cols > gf2_kernels_simd::fp_small_ple::PANEL_SCRATCH_COLS {
            return Err(out_of_range(
                ProfileFamily::Ple,
                ProfileField::PanelByteLaneMaxCols,
                panel_byte_lane_max_cols as u64,
            ));
        }
        if panel_u16_lane_max_cols == 0
            || panel_u16_lane_max_cols > gf2_kernels_simd::fp_medium_ple::PANEL_SCRATCH_COLS
        {
            return Err(out_of_range(
                ProfileFamily::Ple,
                ProfileField::PanelU16LaneMaxCols,
                panel_u16_lane_max_cols as u64,
            ));
        }
        Ok(Self {
            panel_base_max_cols,
            blocked_back_sub_min_dim,
            scalar_base_max_cols,
            panel_byte_lane_max_cols,
            panel_u16_lane_max_cols,
        })
    }

    /// Returns the widest PLE column window the panel base takes directly.
    ///
    /// With a lane, windows no wider than both widths use the panel base.
    /// Wider windows walk in sub-panels only when they exceed the base width
    /// and either fit the lane width or the lane width is smaller than the
    /// base width; all other windows split recursively. Without a lane,
    /// windows split recursively.
    ///
    /// An explicit `panel_base_max_cols` also sets the walk width, bounded by
    /// the lane width. When omitted, the direct base and ordinary walks use
    /// the smaller lane block. A byte prime with packed f32 updates instead
    /// walks in `KC * NR / size_of::<[f32; N_R]>()` columns. This fits one
    /// [f32 strip](gf2_kernels_simd::fp_small_f32::N_R) in the L1 footprint
    /// of one [byte panel](gf2_kernels_simd::fp_small_panel).
    pub fn panel_base_max_cols(&self) -> usize {
        self.panel_base_max_cols
            .unwrap_or(crate::field::ple::PLE_PANEL_RECURSIVE_BASE)
    }

    pub(crate) fn sub_panel_cols(&self, packed_byte: bool) -> usize {
        use gf2_kernels_simd::{
            fp_small_f32::N_R,
            fp_small_panel::{KC, NR},
        };
        if packed_byte {
            self.panel_base_max_cols
                .unwrap_or(KC * NR / size_of::<[f32; N_R]>())
        } else {
            self.panel_base_max_cols()
        }
    }

    /// Returns the minimum dimension for blocked back substitution.
    pub fn blocked_back_sub_min_dim(&self) -> usize {
        self.blocked_back_sub_min_dim
    }

    /// Returns the maximum width for the scalar PLE base case.
    pub fn scalar_base_max_cols(&self) -> usize {
        self.scalar_base_max_cols
    }

    /// Returns the maximum width for the byte-lane PLE panel kernel.
    ///
    /// The conservative default is the tuned L1d blocking factor
    /// [`gf2_kernels_simd::fp_small_panel::KC`]. The admissible maximum is
    /// the kernel's structural scratch bound
    /// [`gf2_kernels_simd::fp_small_ple::PANEL_SCRATCH_COLS`]. Zero leaves
    /// byte primes without the byte panel lane: word elimination splits their
    /// windows recursively, and the resident f64 route of
    /// [`PrimeRouteSelectors::f64_min_cols`] admits them.
    pub fn panel_byte_lane_max_cols(&self) -> usize {
        self.panel_byte_lane_max_cols
    }

    /// Returns the maximum width for the u16-lane PLE panel kernel.
    ///
    /// The conservative default is the tuned L1d blocking factor
    /// [`gf2_kernels_simd::fp_medium_ple::KC_U16`]. The admissible maximum is
    /// the kernel's structural scratch bound
    /// [`gf2_kernels_simd::fp_medium_ple::PANEL_SCRATCH_COLS`].
    pub fn panel_u16_lane_max_cols(&self) -> usize {
        self.panel_u16_lane_max_cols
    }
}

/// Backend preference for GEMM over Montgomery storage words.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MontgomeryGemmRoute {
    /// Require a full register tile and the minimum footprint in both operands.
    #[default]
    Auto = 0,
    /// Use the portable integer block.
    Integer = 1,
    /// Admit ragged and small products inside the exact region on AVX2/FMA.
    Digits = 2,
}

pub use gf2_kernels_simd::fp_medium_f64::ExactTile;

/// Balanced-digit GEMM overrides. In a tuning profile, the `gemm.montgomery_*`
/// fields encode the route and tile by their discriminants. A zero numeric
/// override selects its structural default. Hardware and integer-exactness
/// bounds apply even when the digit route is forced.
///
/// `gemm.montgomery_min_operand_bytes` is the inclusive Auto cutoff when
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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MontgomeryGemm {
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

impl MontgomeryGemm {
    const STRUCTURAL: Self = Self {
        route: MontgomeryGemmRoute::Auto,
        min_operand_bytes: None,
        tile: ExactTile::FourByTwelve,
        panel_group: None,
        digit_width: None,
    };
}

impl Default for MontgomeryGemm {
    fn default() -> Self {
        Self::STRUCTURAL
    }
}

/// Route preference for GF(251) GEMM. Format-2 profiles encode the
/// discriminant as `gemm.gf251_route`. Omission defaults to [`Self::Auto`].
///
/// Explicit routes apply to nonempty products when their SIMD kernel is
/// available. If a requested kernel is unavailable, dispatch tries the
/// byte-lane baseline and then defers to the portable product.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Gf251GemmRoute {
    /// Use the f32 cascade within its compile-time window, the AVX2 integer panel
    /// on admitted skinny shapes, and otherwise the byte baseline.
    /// [`SkinnyOutputRoute::ForceSkinny`] gives the panel first preference.
    /// For a fused Schur update, one full column tile also qualifies once two
    /// complete row tiles can reuse the packed right panel.
    #[default]
    Auto = 0,
    /// Use the tabled f32/FMA cascade at any eligible shape (route A).
    F32Cascade = 1,
    /// Use the pure-integer panel kernel at any eligible shape (route C).
    IntegerPanel = 2,
    /// Use the byte-lane row-panel baseline at any eligible shape.
    ByteLaneBaseline = 3,
}

/// Route preference for an owned product with a skinny output.
/// Profiles encode it by its discriminant.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SkinnyOutputRoute {
    /// Apply the field's automatic admission rule where enabled.
    #[default]
    Auto = 0,
    /// Use the field's baseline product.
    Baseline = 1,
    /// Select the skinny route whenever the carrier, backend, layout and sizes permit it.
    ForceSkinny = 2,
}

/// Overrides for skinny-output GEMM. A format-2 profile uses the integer
/// `gemm.skinny_output_*` selectors as one encoding group. The route defaults
/// to `Auto`, and a zero or absent limit means the field's structural bound.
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
pub struct SkinnyOutputGemm {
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

    #[cfg(feature = "tuning-profile")]
    const fn is_structural(self) -> bool {
        matches!(self.route, SkinnyOutputRoute::Auto)
            && self.min_rows.is_none()
            && self.min_inner.is_none()
            && self.min_cols.is_none()
            && self.max_cols.is_none()
            && self.max_bytes.is_none()
            && self.slab_bytes.is_none()
    }
}

impl Default for SkinnyOutputGemm {
    fn default() -> Self {
        Self::STRUCTURAL
    }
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
    row_tile: usize,
    col_tile: usize,
    axpy_fast_path_min_volume: usize,
    winograd_min_dim: usize,
    panel_parallel_min_products: usize,
    montgomery: MontgomeryGemm,
    gf251_route: Gf251GemmRoute,
    byte_prime_register_block: bool,
    skinny_output: SkinnyOutputGemm,
    gf256_gemm_row_grain: Option<NonZeroUsize>,
    gf256_gemm_padding_lines: Option<NonZeroUsize>,
    gf256_karatsuba_min_order: Option<NonZeroUsize>,
    panel_parallel_batch_cap: Option<NonZeroUsize>,
    panel_parallel_min_vector_chunks: Option<usize>,
    panel_evaluation_min_operand_bytes: Option<usize>,
    panel_workspace_retention_bytes: Option<usize>,
    transpose_tile_bytes: Option<usize>,
    byte_row_panel_cols: Option<NonZeroUsize>,
    panel_signed_owned_finish: bool,
}

impl GemmSelectors {
    /// Builds a validated GEMM selector family.
    ///
    /// # Errors
    ///
    /// Returns [`ProfileError::SelectorOutOfRange`] when `row_tile` or
    /// `col_tile` is zero because blocked loop steps must be positive.
    pub fn try_new(
        row_tile: usize,
        col_tile: usize,
        axpy_fast_path_min_volume: usize,
        winograd_min_dim: usize,
    ) -> Result<Self, ProfileError> {
        if row_tile == 0 {
            return Err(out_of_range(
                ProfileFamily::Gemm,
                ProfileField::RowTile,
                row_tile as u64,
            ));
        }
        if col_tile == 0 {
            return Err(out_of_range(
                ProfileFamily::Gemm,
                ProfileField::ColTile,
                col_tile as u64,
            ));
        }
        Ok(Self {
            montgomery: MontgomeryGemm::STRUCTURAL,
            row_tile,
            col_tile,
            axpy_fast_path_min_volume,
            winograd_min_dim,
            ..CoreSelectors::CONSERVATIVE.gemm
        })
    }

    /// Sets the minimum number of products that can run simultaneously before
    /// panel GEMM uses the caller's pool. Values below two still require two
    /// independent products and two workers.
    #[must_use]
    pub fn with_panel_parallel_min_products(mut self, minimum: usize) -> Self {
        self.panel_parallel_min_products = minimum;
        self
    }

    /// Returns the configured minimum number of simultaneously runnable panel products.
    pub fn panel_parallel_min_products(&self) -> usize {
        self.panel_parallel_min_products
    }

    /// Sets the wide Montgomery product's backend and packing parameters.
    #[must_use]
    pub fn with_montgomery(mut self, options: MontgomeryGemm) -> Self {
        self.montgomery = options;
        self
    }

    /// Returns the wide Montgomery product's backend and packing parameters.
    pub fn montgomery(&self) -> MontgomeryGemm {
        self.montgomery
    }

    /// Sets the GF(251) product route.
    #[must_use]
    pub fn with_gf251_route(mut self, route: Gf251GemmRoute) -> Self {
        self.gf251_route = route;
        self
    }

    /// Returns the configured GF(251) product route.
    pub fn gf251_route(&self) -> Gf251GemmRoute {
        self.gf251_route
    }

    /// Selects the Montgomery register block for byte primes when no vector
    /// byte GEMM kernel is available. Format-2 profiles use the boolean
    /// `gemm.byte_prime_register_block`, which defaults to false.
    ///
    /// The default packs both operands and computes one output per dot
    /// (lane width 1). The integer block shares each left load across its
    /// four register columns and packs one four-column right panel in
    /// 64-bit words. Byte packing fits eight times as many coefficients
    /// per L1d or L2 cache and accumulates the products in 32-bit sums.
    /// An indication on fraktaali (32 KiB L1d, 512 KiB L2) favoured the
    /// packed route for primes 7 and 251 at orders 64 and 256 in a
    /// one-worker release build without SIMD dispatch (@/issue/d0c9e195).
    #[must_use]
    pub fn with_byte_prime_register_block(mut self, enabled: bool) -> Self {
        self.byte_prime_register_block = enabled;
        self
    }

    /// Returns whether byte primes use the register block without a vector byte kernel.
    pub fn byte_prime_register_block(&self) -> bool {
        self.byte_prime_register_block
    }

    /// Sets the route, admission, and slab overrides for skinny-output products.
    #[must_use]
    pub fn with_skinny_output(mut self, options: SkinnyOutputGemm) -> Self {
        self.skinny_output = options;
        self
    }

    /// Returns the route, admission, and slab overrides for skinny-output products.
    pub fn skinny_output(&self) -> SkinnyOutputGemm {
        self.skinny_output
    }

    /// Sets the output rows per task for GF(2^8) byte products. With
    /// `None`, the blocking, shape and pool width determine the grain.
    /// A single worker or an enclosing base-product batch stays serial.
    #[must_use]
    pub fn with_gf256_gemm_row_grain(mut self, rows: Option<NonZeroUsize>) -> Self {
        self.gf256_gemm_row_grain = rows;
        self
    }

    /// Output rows per GF(2^8) GEMM task if explicitly requested.
    pub fn gf256_gemm_row_grain(&self) -> Option<NonZeroUsize> {
        self.gf256_gemm_row_grain
    }

    /// Requests extra L2 lines per aligned GF(2^8) right operand row.
    /// `None` or more than one set span selects the cache-derived padding.
    /// The stride gains another line if it would repeatedly start in
    /// the same set of a cache with multiple sets.
    #[must_use]
    pub fn with_gf256_gemm_padding_lines(mut self, lines: Option<NonZeroUsize>) -> Self {
        self.gf256_gemm_padding_lines = lines;
        self
    }

    /// Extra L2 lines per aligned GF(2^8) right operand row if explicitly requested.
    pub fn gf256_gemm_padding_lines(&self) -> Option<NonZeroUsize> {
        self.gf256_gemm_padding_lines
    }

    /// Overrides the inclusive minimum order for bit-sliced Karatsuba on
    /// eligible GF(2^8) square products. `None` uses the structural threshold.
    #[must_use]
    pub fn with_gf256_karatsuba_min_order(mut self, order: Option<NonZeroUsize>) -> Self {
        self.gf256_karatsuba_min_order = order;
        self
    }

    /// Returns the optional GF(2^8) Karatsuba order threshold.
    pub fn gf256_karatsuba_min_order(&self) -> Option<NonZeroUsize> {
        self.gf256_karatsuba_min_order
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

    /// Overrides the minimum `m · n · ceil(k / lanes)` work per base product
    /// for recursive Karatsuba batches. Zero admits any non-empty shape.
    /// `None` uses the number of base elements in private L2, at least one.
    #[must_use]
    pub fn with_panel_parallel_min_vector_chunks(mut self, minimum: Option<usize>) -> Self {
        self.panel_parallel_min_vector_chunks = minimum;
        self
    }

    /// Returns the optional override of the work threshold per base product.
    pub fn panel_parallel_min_vector_chunks(&self) -> Option<usize> {
        self.panel_parallel_min_vector_chunks
    }

    /// Sets the minimum size in bytes of the larger base operand panel for
    /// parallel evaluation and folding in a concurrent batch. Zero admits
    /// any batch. `None` uses the private L2 capacity.
    #[must_use]
    pub fn with_panel_evaluation_min_operand_bytes(mut self, minimum: Option<usize>) -> Self {
        self.panel_evaluation_min_operand_bytes = minimum;
        self
    }

    /// Returns the optional operand-panel size threshold in bytes.
    pub fn panel_evaluation_min_operand_bytes(&self) -> Option<usize> {
        self.panel_evaluation_min_operand_bytes
    }

    /// Sets the per-thread idle byte limit for panel products and elimination.
    /// `None` divides the last-level cache by the pool width, or by the global
    /// pool width outside a pool (the per-core share without `parallel`).
    /// Unknown cache budgets use private L2.
    /// Zero limits reuse to a single call.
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
        self.panel_workspace_retention_bytes.unwrap_or_else(|| {
            let caches = host_caches();
            // Outside a pool this reads, and so initialises, the global pool.
            #[cfg(feature = "parallel")]
            if caches.last_level_size() != 0 {
                return (caches.last_level_size() / rayon::current_num_threads()).max(1);
            }
            match caches.last_level_per_core() {
                0 => caches.l2,
                share => share,
            }
        })
    }

    /// Sets the transpose tile width in destination bytes. By default, matrix
    /// transposes use one cache line. Prime-field byte packing fits the source
    /// words and destination bytes of a square tile in L1, rounding its side
    /// down to whole kernel vectors when possible. Zero selects one byte.
    #[must_use]
    pub fn with_transpose_tile_bytes(mut self, bytes: Option<usize>) -> Self {
        self.transpose_tile_bytes = bytes;
        self
    }

    /// Returns the caller's override of the transpose tile width in bytes.
    pub fn transpose_tile_bytes(&self) -> Option<usize> {
        self.transpose_tile_bytes
    }

    /// Sets the small-prime GEMM row-panel width in columns. `None` budgets
    /// half of L2 for the packed right panel, or a single column where one
    /// column exceeds that budget. A width of at least one kernel column group
    /// is rounded down to whole groups.
    #[must_use]
    pub fn with_byte_row_panel_cols(mut self, cols: Option<NonZeroUsize>) -> Self {
        self.byte_row_panel_cols = cols;
        self
    }

    /// Returns the caller's override of the small-prime GEMM row-panel width.
    pub fn byte_row_panel_cols(&self) -> Option<NonZeroUsize> {
        self.byte_row_panel_cols
    }

    pub(crate) fn transpose_tile_width_bytes(&self) -> usize {
        self.transpose_tile_bytes
            .unwrap_or_else(|| host_caches().line)
            .max(1)
    }

    /// Enables reduction by sums and differences for owned Karatsuba products
    /// whose modulus has lower coefficients in `{0, ±1}`.
    #[must_use]
    pub fn with_panel_signed_owned_finish(mut self, enabled: bool) -> Self {
        self.panel_signed_owned_finish = enabled;
        self
    }

    /// Returns whether eligible owned Karatsuba products use the signed modulus fold.
    pub fn panel_signed_owned_finish(&self) -> bool {
        self.panel_signed_owned_finish
    }

    /// Returns the GEMM row-tile extent.
    pub fn row_tile(&self) -> usize {
        self.row_tile
    }

    /// Returns the GEMM column-tile extent.
    pub fn col_tile(&self) -> usize {
        self.col_tile
    }

    /// Returns the minimum volume for the GEMM AXPY fast path.
    pub fn axpy_fast_path_min_volume(&self) -> usize {
        self.axpy_fast_path_min_volume
    }

    /// Returns the minimum dimension for the Winograd GEMM path.
    pub fn winograd_min_dim(&self) -> usize {
        self.winograd_min_dim
    }
}

/// Selector values for field-vector operations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldVecSelectors {
    dot_chunk_len: usize,
}

impl FieldVecSelectors {
    /// Builds a validated field-vector selector family.
    ///
    /// # Errors
    ///
    /// Returns [`ProfileError::SelectorOutOfRange`] when `dot_chunk_len` is
    /// zero because the vector walk must advance.
    pub fn try_new(dot_chunk_len: usize) -> Result<Self, ProfileError> {
        if dot_chunk_len == 0 {
            return Err(out_of_range(
                ProfileFamily::FieldVec,
                ProfileField::DotChunkLen,
                dot_chunk_len as u64,
            ));
        }
        Ok(Self { dot_chunk_len })
    }

    /// Returns the field-vector dot-product chunk length.
    pub fn dot_chunk_len(&self) -> usize {
        self.dot_chunk_len
    }
}

/// Selector values for characteristic- and minimal-polynomial algorithms.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CharpolySelectors {
    keller_gehrig_min_dim: usize,
    minpoly_early_stop_bits: usize,
    block_krylov_width: usize,
}

impl CharpolySelectors {
    /// Builds a validated characteristic-polynomial selector family.
    ///
    /// Every `usize` dimension is admissible: zero takes the Keller-Gehrig arm
    /// at every dimension and `usize::MAX` disables it, which is the value the
    /// conservative table carries. Every early-stop margin is admissible; see
    /// [`crate::field::charpoly::MINPOLY_EARLY_STOP_BITS`].
    pub fn try_new(
        keller_gehrig_min_dim: usize,
        minpoly_early_stop_bits: usize,
    ) -> Result<Self, ProfileError> {
        Ok(Self {
            keller_gehrig_min_dim,
            minpoly_early_stop_bits,
            block_krylov_width: CoreSelectors::CONSERVATIVE.charpoly.block_krylov_width,
        })
    }

    /// Sets the block Krylov projection width for [`crate::field::matrix::FieldMatrix::charpoly`].
    /// See [`Self::block_krylov_width`] for the accepted values.
    #[must_use]
    pub const fn with_block_krylov_width(mut self, width: usize) -> Self {
        self.block_krylov_width = width;
        self
    }

    /// Returns the configured block Krylov width. The default `0` selects a
    /// width using the matrix dimension, register tile, and per-core caches.
    /// `1` selects scalar Wiedemann projection. Larger values request an exact
    /// width when it is below the matrix dimension and fits the cache budget,
    /// and use automatic sizing otherwise.
    pub fn block_krylov_width(&self) -> usize {
        self.block_krylov_width
    }

    /// Returns the minimum dimension for Keller-Gehrig dispatch.
    pub fn keller_gehrig_min_dim(&self) -> usize {
        self.keller_gehrig_min_dim
    }

    /// Returns the confidence margin, in bits, from which
    /// [`crate::field::charpoly::minpoly_route`] derives the early-stop
    /// window of the minimal-polynomial Krylov sequences.
    pub fn minpoly_early_stop_bits(&self) -> usize {
        self.minpoly_early_stop_bits
    }
}

/// Selector values for prime-field routes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrimeRouteSelectors {
    f32_min_prime: usize,
    f32_min_cols: usize,
    f64_min_cols: usize,
    f32_k_chunk_cap: usize,
    f64_k_chunk_cap: usize,
}

impl PrimeRouteSelectors {
    /// Builds a validated prime-route selector family.
    ///
    /// Every `usize` route bound is admissible: zero opens the floating-point
    /// route to every prime or output width, and a bound above the largest
    /// supported prime or width closes it.
    ///
    /// # Errors
    ///
    /// Returns [`ProfileError::SelectorOutOfRange`] when a chunk cap is zero,
    /// because the k-axis walk must advance, or when `f64_k_chunk_cap` exceeds
    /// [`gf2_kernels_simd::fp_medium_f64::K_CHUNK_CAP_MAX`], above which a
    /// chunk's sum leaves the f64 exact-integer range.
    pub fn try_new(
        f32_min_prime: usize,
        f32_min_cols: usize,
        f64_min_cols: usize,
        f32_k_chunk_cap: usize,
        f64_k_chunk_cap: usize,
    ) -> Result<Self, ProfileError> {
        if f32_k_chunk_cap == 0 {
            return Err(out_of_range(
                ProfileFamily::PrimeRoute,
                ProfileField::F32KChunkCap,
                f32_k_chunk_cap as u64,
            ));
        }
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
            f32_min_prime,
            f32_min_cols,
            f64_min_cols,
            f32_k_chunk_cap,
            f64_k_chunk_cap,
        })
    }

    /// Returns the minimum prime for the F32 route.
    pub fn f32_min_prime(&self) -> usize {
        self.f32_min_prime
    }

    /// Returns the minimum F32 route column count.
    pub fn f32_min_cols(&self) -> usize {
        self.f32_min_cols
    }

    /// Minimum f64 product width and resident prime elimination order.
    /// PLE, echelon form, RREF, single-RHS solve and blocked inverse compare
    /// the smaller matrix dimension with this bound. The route admits a prime
    /// field when `(p-1) + r(p-1)²` stays below 2⁵³ at that dimension `r`; a
    /// byte prime also needs a zero
    /// [`PleSelectors::panel_byte_lane_max_cols`]. `usize::MAX` selects word elimination.
    pub fn f64_min_cols(&self) -> usize {
        self.f64_min_cols
    }

    /// Returns the k-axis chunk cap of the F32 route.
    ///
    /// The kernel reduces its accumulators after every
    /// `min(floor(2^24 / (p-1)²), cap)` steps, so the cap bounds the packed
    /// B-panel slice one chunk reads.
    pub fn f32_k_chunk_cap(&self) -> usize {
        self.f32_k_chunk_cap
    }

    /// Returns the k-axis chunk cap of the F64 route.
    ///
    /// The kernel reduces its accumulators after every `min(k, cap)` steps,
    /// so the cap bounds the packed B-panel slice one chunk reads.
    pub fn f64_k_chunk_cap(&self) -> usize {
        self.f64_k_chunk_cap
    }
}

/// Product route of [`SparseFieldMatrix::matmul`](crate::field::sparse_matrix::SparseFieldMatrix::matmul).
/// Profiles encode it by its discriminant.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SparseMatmulRoute {
    /// Use the decoded power table when the pair count is at least the
    /// number of operand logs to encode plus the multiplicative period.
    #[default]
    Auto = 0,
    /// Multiply every pair in the field's own arithmetic.
    Generic = 1,
    /// Use the decoded power table whenever the field and the table budget
    /// admit it, regardless of the pair count.
    Table = 2,
}

/// Presentation for whole matrix operations on a tower with a compiled flat carrier.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TowerFlatRoute {
    /// Compare operation work and the cost of mapping operands and results.
    #[default]
    Auto = 0,
    /// Use the native tower algorithms.
    Native = 1,
    /// Use the compiled power basis whenever the tower supplies one.
    Flat = 2,
}

/// Selector values for extension-field arithmetic.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtensionFieldSelectors {
    log_table_bytes: usize,
    max_panel_base_products: usize,
    fixed_sparse_matvec_coordinates: bool,
    fixed_sparse_matmat_decode: bool,
    sparse_convolution: bool,
    pub(crate) tower_flat_route: TowerFlatRoute,
    sparse_matmul_route: SparseMatmulRoute,
}

impl ExtensionFieldSelectors {
    /// Selects the presentation used at the matrix operation boundary.
    #[must_use]
    pub fn with_tower_flat_route(mut self, route: TowerFlatRoute) -> Self {
        self.tower_flat_route = route;
        self
    }

    /// Enables automatic fixed-coordinate conversion in forward sparse
    /// matvec. When disabled, admitted tables use the general codec.
    /// Profiles encode this switch as 0 or 1 and default to enabled.
    #[must_use]
    pub fn with_fixed_sparse_matvec_coordinates(mut self, enabled: bool) -> Self {
        self.fixed_sparse_matvec_coordinates = enabled;
        self
    }

    /// Returns whether forward sparse matvec may use fixed-coordinate
    /// conversion when the field and table are eligible.
    pub fn fixed_sparse_matvec_coordinates(&self) -> bool {
        self.fixed_sparse_matvec_coordinates
    }

    /// Enables fixed packed-result decoding in admitted sparse matmat tables.
    /// Unsupported field presentations keep using the general decoder. Profiles
    /// encode this switch as 0 or 1 and default to enabled.
    #[must_use]
    pub fn with_fixed_sparse_matmat_decode(mut self, enabled: bool) -> Self {
        self.fixed_sparse_matmat_decode = enabled;
        self
    }

    /// Returns whether sparse matmat may use fixed packed-result decoding when
    /// the field and table are eligible.
    pub fn fixed_sparse_matmat_decode(&self) -> bool {
        self.fixed_sparse_matmat_decode
    }

    /// Enables packed polynomial convolution for eligible CSR rows in forward
    /// matvec and matmat. Small-field power tables take precedence.
    #[must_use]
    pub fn with_sparse_convolution(mut self, enabled: bool) -> Self {
        self.sparse_convolution = enabled;
        self
    }

    /// Whether forward sparse products may pack polynomial coefficients.
    pub(crate) fn sparse_convolution(&self) -> bool {
        self.sparse_convolution
    }

    /// Sets the sparse-times-sparse product route. Every table route also
    /// requires an eligible field and a decoded power table within
    /// [`Self::log_table_bytes`]; otherwise the generic route runs.
    #[must_use]
    pub fn with_sparse_matmul_route(mut self, route: SparseMatmulRoute) -> Self {
        self.sparse_matmul_route = route;
        self
    }

    /// Returns the sparse-times-sparse product route.
    pub fn sparse_matmul_route(&self) -> SparseMatmulRoute {
        self.sparse_matmul_route
    }

    /// Sets the packed log-table budget in bytes. Zero selects the private L2
    /// cache capacity. One byte disables table admission.
    pub fn with_log_table_bytes(mut self, bytes: usize) -> Self {
        self.log_table_bytes = bytes;
        self
    }

    /// Returns the effective log table budget in bytes, resolving the private
    /// L2 capacity through cached host detection for the structural default.
    pub fn log_table_bytes(&self) -> usize {
        if self.log_table_bytes == 0 {
            host_caches().l2
        } else {
            self.log_table_bytes
        }
    }

    /// Sets the maximum base-product count for preferring admitted panels to
    /// an admitted table dot in dense elimination. Zero always selects the dot.
    pub fn with_max_panel_base_products(mut self, products: usize) -> Self {
        self.max_panel_base_products = products;
        self
    }

    /// Returns the inclusive base-product limit for an admitted panel update.
    /// Panels pay for each base product and for recombination that grows with
    /// the product count. The table dot uses one lookup per extension product.
    ///
    /// Measurements motivate the default of three. On a Ryzen 9 5900X with
    /// rustc 1.97.0, the table dot lost to panels on large updates by 16–29%
    /// at three base products and won by 28–47% at six and fifteen
    /// (@/issue/9f88e977). An instruction-count model missed the cubic case
    /// in characteristic seven (@/issue/8bfe93aa).
    pub fn max_panel_base_products(&self) -> usize {
        self.max_panel_base_products
    }
}

/// Selector values for sparse matrices.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SparseSelectors {
    block_csr_default_rows: usize,
    rref_pivot_lookahead: usize,
    rref_direct_max_degree: usize,
}

impl SparseSelectors {
    /// Builds a validated sparse-matrix selector family.
    ///
    /// # Errors
    ///
    /// Returns [`ProfileError::SelectorOutOfRange`] when
    /// `block_csr_default_rows` is zero because a block holds at least one
    /// row.
    pub fn try_new(block_csr_default_rows: usize) -> Result<Self, ProfileError> {
        if block_csr_default_rows == 0 {
            return Err(out_of_range(
                ProfileFamily::Sparse,
                ProfileField::BlockCsrDefaultRows,
                block_csr_default_rows as u64,
            ));
        }
        Ok(Self {
            block_csr_default_rows,
            ..CoreTuning::CONSERVATIVE.selectors.sparse
        })
    }

    /// Sets how far beyond the leftmost leading column sparse RREF searches.
    pub fn with_rref_pivot_lookahead(mut self, columns: usize) -> Self {
        self.rref_pivot_lookahead = columns;
        self
    }

    /// Returns the pivot-column lookahead for sparse RREF. The default admits
    /// every leading column so that even a distant singleton can avoid fill.
    /// Zero forms single-column windows and immediately clears each pivot.
    pub fn rref_pivot_lookahead(&self) -> usize {
        self.rref_pivot_lookahead
    }

    /// Sets the largest extension degree for direct sparse RREF products.
    /// Zero offers the batch hook at every degree.
    pub fn with_rref_direct_max_degree(mut self, degree: usize) -> Self {
        self.rref_direct_max_degree = degree;
        self
    }

    /// Largest absolute extension degree for direct sparse RREF products.
    /// A flat degree-`d` map stages `2d` input and output coefficients for
    /// `d²` base products per entry. Direct products are the default while
    /// staging matches or exceeds that work. Prime fields use their native hook.
    pub fn rref_direct_max_degree(&self) -> usize {
        self.rref_direct_max_degree
    }

    /// Returns the rows per block of
    /// [`crate::sparse::SpBitMatrix::to_default_block_csr`].
    pub fn block_csr_default_rows(&self) -> usize {
        self.block_csr_default_rows
    }
}

/// The complete set of selector families carried by a profile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CoreSelectors {
    /// Bit-buffer backend selectors.
    pub bit_backend: BitBackendSelectors,
    /// Bit-matrix algorithm selectors.
    pub bit_matrix: BitMatrixSelectors,
    /// Structure-of-arrays batch selectors.
    pub soa_batch: SoaBatchSelectors,
    /// M4RM algorithm selectors.
    pub m4rm: M4rmSelectors,
    /// Dense-inverse algorithm selectors.
    pub dense_inverse: DenseInverseSelectors,
    /// Triangular-solve selectors.
    pub triangular: TriangularSelectors,
    /// PLE algorithm selectors.
    pub ple: PleSelectors,
    /// GEMM algorithm selectors.
    pub gemm: GemmSelectors,
    /// Field-vector selectors.
    pub field_vec: FieldVecSelectors,
    /// Characteristic-polynomial selectors.
    pub charpoly: CharpolySelectors,
    /// Polynomial algorithm selectors.
    pub polynomial: PolynomialSelectors,
    /// Prime-field route selectors.
    pub prime_route: PrimeRouteSelectors,
    /// Extension-field arithmetic selectors.
    pub extension_field: ExtensionFieldSelectors,
    /// Sparse-matrix selectors.
    pub sparse: SparseSelectors,
}

impl CoreSelectors {
    /// The parser-free conservative selector families.
    pub const CONSERVATIVE: Self = Self {
        bit_backend: BitBackendSelectors {
            simd_min_words: None,
        },
        bit_matrix: BitMatrixSelectors {
            matvec_simd_min_words: crate::matrix::MATVEC_SIMD_MIN_WORDS,
            transpose_simple_max_blocks:
                crate::matrix::BitMatrix::TRANSPOSE_CACHE_TILE_THRESHOLD_BLOCKS,
            transpose_macro_tile_blocks: crate::matrix::MACRO_TILE_BLOCKS,
        },
        soa_batch: SoaBatchSelectors {
            parallel_min_len: crate::compute::SOA_PARALLEL_MIN_LEN,
            parallel_chunk_len: crate::compute::SOA_PARALLEL_CHUNK_LEN,
        },
        m4rm: M4rmSelectors {
            table_width: None,
            table_count: None,
            row_block: None,
            parallel_min_worker_bytes: None,
        },
        dense_inverse: DenseInverseSelectors {
            m4ri_min_dim: crate::alg::gauss::INVERT_M4RI_THRESHOLD,
            blocked_min_dim: crate::field::inverse::BLOCKED_INVERT_THRESHOLD,
        },
        triangular: TriangularSelectors {
            trsm_blocked_min_dim: crate::field::triangular::TRSM_BLOCKED_PANEL_SIZE,
            trsm_panel_rows: crate::field::triangular::TRSM_BLOCKED_PANEL_SIZE,
            base_case_max_dim: crate::field::triangular::TRI_BASE_MAX_DIM_DEFAULT,
        },
        ple: PleSelectors {
            panel_base_max_cols: None,
            blocked_back_sub_min_dim: crate::field::ple::BLOCKED_BACK_SUB_MIN_DIM,
            scalar_base_max_cols: crate::field::ple::PLE_SCALAR_BASE_MAX_COLS_DEFAULT,
            panel_byte_lane_max_cols: gf2_kernels_simd::fp_small_panel::KC,
            panel_u16_lane_max_cols: gf2_kernels_simd::fp_medium_ple::KC_U16,
        },
        gemm: GemmSelectors {
            row_tile: crate::field::matrix::GEMM_ROW_TILE,
            col_tile: crate::field::matrix::GEMM_COL_TILE,
            axpy_fast_path_min_volume: crate::field::matrix::GEMM_AXPY_FAST_PATH_THRESHOLD,
            winograd_min_dim: crate::field::winograd::WINOGRAD_MIN_DIM_DEFAULT,
            panel_parallel_min_products: 2,
            montgomery: MontgomeryGemm::STRUCTURAL,
            gf251_route: Gf251GemmRoute::Auto,
            byte_prime_register_block: false,
            skinny_output: SkinnyOutputGemm::STRUCTURAL,
            gf256_gemm_row_grain: None,
            gf256_gemm_padding_lines: None,
            gf256_karatsuba_min_order: None,
            panel_parallel_batch_cap: None,
            panel_parallel_min_vector_chunks: None,
            panel_evaluation_min_operand_bytes: None,
            panel_workspace_retention_bytes: None,
            transpose_tile_bytes: None,
            byte_row_panel_cols: None,
            panel_signed_owned_finish: true,
        },
        field_vec: FieldVecSelectors {
            dot_chunk_len: crate::field::vec::DOT_CHUNK_LEN,
        },
        charpoly: CharpolySelectors {
            keller_gehrig_min_dim: crate::field::charpoly::KG_DISPATCH_MIN_N,
            minpoly_early_stop_bits: crate::field::charpoly::MINPOLY_EARLY_STOP_BITS,
            block_krylov_width: 0,
        },
        polynomial: PolynomialSelectors {
            karatsuba_min_degree: crate::field::poly::KARATSUBA_THRESHOLD,
            karatsuba_max_out_len: crate::field::poly::NTT_THRESHOLD,
            div_rem_fast_min_len: crate::field::poly::DIV_REM_THRESHOLD,
            subproduct_min_len: crate::field::poly::SUBPRODUCT_THRESHOLD,
            interpolate_fast_min_points: crate::field::poly_interpolate::INTERPOLATE_THRESHOLD,
        },
        prime_route: PrimeRouteSelectors {
            f32_min_prime: crate::gfp::simd_ops::N_THRESH_PRIME as usize,
            f32_min_cols: crate::gfp::simd_ops::F32_MIN_COLS,
            f64_min_cols: crate::gfp::simd_ops::F64_MIN_COLS,
            f32_k_chunk_cap: gf2_kernels_simd::fp_small_f32::K_CHUNK_CAP,
            f64_k_chunk_cap: gf2_kernels_simd::fp_medium_f64::K_CHUNK_CAP,
        },
        extension_field: ExtensionFieldSelectors {
            log_table_bytes: 0,
            max_panel_base_products: 3,
            fixed_sparse_matvec_coordinates: true,
            fixed_sparse_matmat_decode: true,
            sparse_convolution: true,
            tower_flat_route: TowerFlatRoute::Auto,
            sparse_matmul_route: SparseMatmulRoute::Auto,
        },
        sparse: SparseSelectors {
            block_csr_default_rows: crate::sparse::DEFAULT_BLOCK_ROWS,
            rref_pivot_lookahead: usize::MAX,
            rref_direct_max_degree: 2,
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
    /// Optional overrides are encoded when set; structural panel,
    /// skinny-output, and block Krylov defaults are encoded by omission.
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

    /// Returns the bit-backend selector family.
    pub fn bit_backend(&self) -> &BitBackendSelectors {
        &self.selectors.bit_backend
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

    /// Returns the dense-inverse selector family.
    pub fn dense_inverse(&self) -> &DenseInverseSelectors {
        &self.selectors.dense_inverse
    }

    /// Returns the triangular-solve selector family.
    pub fn triangular(&self) -> &TriangularSelectors {
        &self.selectors.triangular
    }

    /// Returns the PLE selector family.
    pub fn ple(&self) -> &PleSelectors {
        &self.selectors.ple
    }

    /// Returns the GEMM selector family.
    pub fn gemm(&self) -> &GemmSelectors {
        &self.selectors.gemm
    }

    /// Returns the field-vector selector family.
    pub fn field_vec(&self) -> &FieldVecSelectors {
        &self.selectors.field_vec
    }

    /// Returns the characteristic-polynomial selector family.
    pub fn charpoly(&self) -> &CharpolySelectors {
        &self.selectors.charpoly
    }

    /// Returns the polynomial selector family.
    pub fn polynomial(&self) -> &PolynomialSelectors {
        &self.selectors.polynomial
    }

    /// Returns the prime-field route selector family.
    pub fn prime_route(&self) -> &PrimeRouteSelectors {
        &self.selectors.prime_route
    }

    /// Returns the extension-field arithmetic selector family.
    pub fn extension_field(&self) -> &ExtensionFieldSelectors {
        &self.selectors.extension_field
    }

    /// Returns the sparse-matrix selector family.
    pub fn sparse(&self) -> &SparseSelectors {
        &self.selectors.sparse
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

impl ActiveSection<'_, CoreTuning> {
    pub(crate) fn has_triangular_base_override(&self) -> bool {
        #[cfg(feature = "tuning-profile")]
        if !self.presence.field(CorePresence::TRI_BASE_MAX_DIM) {
            return false;
        }
        matches!(self.resolution, SectionResolution::Installed { .. })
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
    const FIXED_SPARSE_MATVEC_COORDINATES: u128 = 1 << 51;
    const FIXED_SPARSE_MATMAT_DECODE: u128 = 1 << 52;
    const TOWER_FLAT_ROUTE: u128 = 1 << 66;
    const SPARSE_MATMUL_ROUTE: u128 = 1 << 56;
    const M4RM_TABLE_WIDTH: u128 = 1 << 6;
    const M4RM_TABLE_COUNT: u128 = 1 << 7;
    const M4RM_ROW_BLOCK: u128 = 1 << 8;
    const M4RM_PARALLEL_MIN_WORKER_BYTES: u128 = 1 << 58;
    const SKINNY_OUTPUT: u128 = 1 << 59;
    const GF251_ROUTE: u128 = 1 << 60;
    const PANEL_WORKSPACE_RETENTION_BYTES: u128 = 1 << 61;
    const TRANSPOSE_TILE_BYTES: u128 = 1 << 62;
    const BYTE_PRIME_REGISTER_BLOCK: u128 = 1 << 63;
    const BLOCK_KRYLOV_WIDTH: u128 = 1 << 64;
    const BYTE_ROW_PANEL_COLS: u128 = 1 << 67;
    const TRI_BASE_MAX_DIM: u128 = 1 << 17;
    const PANEL_BASE_MAX_COLS: u128 = 1 << 18;
    const SIMD_MIN_WORDS: u128 = 1 << 0;
    const SPARSE_CONVOLUTION: u128 = 1 << 65;
    // Omit the structural defaults from the canonical conservative profile.
    const CONSERVATIVE: Self = Self {
        families: (1 << 14) - 1,
        fields: (Self::FIXED_SPARSE_MATVEC_COORDINATES - 1)
            & !(Self::SIMD_MIN_WORDS | Self::PANEL_BASE_MAX_COLS)
            & !((1 << 13) - Self::M4RM_TABLE_WIDTH),
    };
    const COMPLETE: Self = Self {
        fields: Self::CONSERVATIVE.fields
            | Self::FIXED_SPARSE_MATVEC_COORDINATES
            | Self::FIXED_SPARSE_MATMAT_DECODE
            | Self::SPARSE_MATMUL_ROUTE
            | Self::SPARSE_CONVOLUTION
            | Self::TOWER_FLAT_ROUTE,
        ..Self::CONSERVATIVE
    };

    const GF256_GEMM_ROW_GRAIN: u128 = 1 << 68;
    const GF256_GEMM_PADDING_LINES: u128 = 1 << 69;
    const GF256_KARATSUBA_MIN_ORDER: u128 = 1 << 70;
    const PANEL_PARALLEL_BATCH_CAP: u128 = 1 << 53;
    const PANEL_PARALLEL_MIN_VECTOR_CHUNKS: u128 = 1 << 54;
    const PANEL_SIGNED_OWNED_FINISH: u128 = 1 << 55;
    const PANEL_EVALUATION_MIN_OPERAND_BYTES: u128 = 1 << 57;

    const fn programmatic(selectors: &CoreSelectors) -> Self {
        // Preserve canonical bytes for profiles without optional overrides.
        let mut presence = Self::COMPLETE;
        let gemm = &selectors.gemm;
        if selectors.ple.panel_base_max_cols.is_some() {
            presence.fields |= Self::PANEL_BASE_MAX_COLS;
        }
        if selectors.bit_backend.simd_min_words.is_some() {
            presence.fields |= Self::SIMD_MIN_WORDS;
        }
        if gemm.gf256_gemm_row_grain.is_some() {
            presence.fields |= Self::GF256_GEMM_ROW_GRAIN;
        }
        if gemm.gf256_gemm_padding_lines.is_some() {
            presence.fields |= Self::GF256_GEMM_PADDING_LINES;
        }
        if gemm.gf256_karatsuba_min_order.is_some() {
            presence.fields |= Self::GF256_KARATSUBA_MIN_ORDER;
        }
        if gemm.panel_parallel_batch_cap.is_some() {
            presence.fields |= Self::PANEL_PARALLEL_BATCH_CAP;
        }
        if gemm.panel_parallel_min_vector_chunks.is_some() {
            presence.fields |= Self::PANEL_PARALLEL_MIN_VECTOR_CHUNKS;
        }
        if !gemm.panel_signed_owned_finish {
            presence.fields |= Self::PANEL_SIGNED_OWNED_FINISH;
        }
        if gemm.panel_evaluation_min_operand_bytes.is_some() {
            presence.fields |= Self::PANEL_EVALUATION_MIN_OPERAND_BYTES;
        }
        if gemm.panel_workspace_retention_bytes.is_some() {
            presence.fields |= Self::PANEL_WORKSPACE_RETENTION_BYTES;
        }
        if gemm.transpose_tile_bytes.is_some() {
            presence.fields |= Self::TRANSPOSE_TILE_BYTES;
        }
        if gemm.byte_row_panel_cols.is_some() {
            presence.fields |= Self::BYTE_ROW_PANEL_COLS;
        }
        if !gemm.skinny_output.is_structural() {
            presence.fields |= Self::SKINNY_OUTPUT;
        }
        if !matches!(gemm.gf251_route, Gf251GemmRoute::Auto) {
            presence.fields |= Self::GF251_ROUTE;
        }
        if gemm.byte_prime_register_block {
            presence.fields |= Self::BYTE_PRIME_REGISTER_BLOCK;
        }
        if selectors.m4rm.table_width.is_some() {
            presence.fields |= Self::M4RM_TABLE_WIDTH;
        }
        if selectors.m4rm.table_count.is_some() {
            presence.fields |= Self::M4RM_TABLE_COUNT;
        }
        if selectors.m4rm.row_block.is_some() {
            presence.fields |= Self::M4RM_ROW_BLOCK;
        }
        if selectors.m4rm.parallel_min_worker_bytes.is_some() {
            presence.fields |= Self::M4RM_PARALLEL_MIN_WORKER_BYTES;
        }
        if selectors.charpoly.block_krylov_width
            != CoreSelectors::CONSERVATIVE.charpoly.block_krylov_width
        {
            presence.fields |= Self::BLOCK_KRYLOV_WIDTH;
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
        let bit_backend = match selectors.bit_backend {
            Present::Missing => JsonBitBackend::default(),
            Present::Value(Some(bit_backend)) => bit_backend,
            Present::Value(None) => {
                return Err(SectionError::InvalidBody("null bit_backend family".into()))
            }
        };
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
        let dense_inverse = match selectors.dense_inverse {
            Present::Missing => JsonDenseInverse::default(),
            Present::Value(Some(dense_inverse)) => dense_inverse,
            Present::Value(None) => {
                return Err(SectionError::InvalidBody(
                    "null dense_inverse family".into(),
                ))
            }
        };
        let triangular = match selectors.triangular {
            Present::Missing => JsonTriangular::default(),
            Present::Value(Some(triangular)) => triangular,
            Present::Value(None) => {
                return Err(SectionError::InvalidBody("null triangular family".into()))
            }
        };
        let ple = match selectors.ple {
            Present::Missing => JsonPle::default(),
            Present::Value(Some(ple)) => ple,
            Present::Value(None) => {
                return Err(SectionError::InvalidBody("null ple family".into()))
            }
        };
        let gemm = match selectors.gemm {
            Present::Missing => JsonGemm::default(),
            Present::Value(Some(gemm)) => gemm,
            Present::Value(None) => {
                return Err(SectionError::InvalidBody("null gemm family".into()))
            }
        };
        let field_vec = match selectors.field_vec {
            Present::Missing => JsonFieldVec::default(),
            Present::Value(Some(field_vec)) => field_vec,
            Present::Value(None) => {
                return Err(SectionError::InvalidBody("null field_vec family".into()))
            }
        };
        let charpoly = match selectors.charpoly {
            Present::Missing => JsonCharpoly::default(),
            Present::Value(Some(charpoly)) => charpoly,
            Present::Value(None) => {
                return Err(SectionError::InvalidBody("null charpoly family".into()))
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
        let extension_field = match selectors.extension_field {
            Present::Missing => JsonExtensionField::default(),
            Present::Value(Some(family)) => family,
            Present::Value(None) => {
                return Err(SectionError::InvalidBody(
                    "null extension_field family".into(),
                ))
            }
        };
        let sparse = match selectors.sparse {
            Present::Missing => JsonSparse::default(),
            Present::Value(Some(sparse)) => sparse,
            Present::Value(None) => {
                return Err(SectionError::InvalidBody("null sparse family".into()))
            }
        };
        let bit_backend =
            BitBackendSelectors::try_new(section_optional(bit_backend.simd_min_words)?)
                .map_err(core_section_error)?;
        let bit_matrix = BitMatrixSelectors::try_new(
            section_optional(bit_matrix.matvec_simd_min_words)?.unwrap_or(
                CoreTuning::CONSERVATIVE
                    .selectors
                    .bit_matrix
                    .matvec_simd_min_words,
            ),
            section_optional(bit_matrix.transpose_simple_max_blocks)?.unwrap_or(
                CoreTuning::CONSERVATIVE
                    .selectors
                    .bit_matrix
                    .transpose_simple_max_blocks,
            ),
            section_optional(bit_matrix.transpose_macro_tile_blocks)?.unwrap_or(
                CoreTuning::CONSERVATIVE
                    .selectors
                    .bit_matrix
                    .transpose_macro_tile_blocks,
            ),
        )
        .map_err(core_section_error)?;
        let soa_batch = SoaBatchSelectors::try_new(
            section_optional(soa_batch.parallel_min_len)?.unwrap_or(
                CoreTuning::CONSERVATIVE
                    .selectors
                    .soa_batch
                    .parallel_min_len,
            ),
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
        let m4rm = M4rmSelectors::try_new(
            section_optional(m4rm.table_width)?,
            section_optional(m4rm.table_count)?,
            section_optional(m4rm.row_block)?,
        )
        .map_err(core_section_error)?
        .with_parallel_min_worker_bytes(parallel_min_worker_bytes);
        let dense_inverse = DenseInverseSelectors::try_new(
            section_optional(dense_inverse.m4ri_min_dim)?.unwrap_or(
                CoreTuning::CONSERVATIVE
                    .selectors
                    .dense_inverse
                    .m4ri_min_dim,
            ),
            section_optional(dense_inverse.blocked_min_dim)?.unwrap_or(
                CoreTuning::CONSERVATIVE
                    .selectors
                    .dense_inverse
                    .blocked_min_dim,
            ),
        )
        .map_err(core_section_error)?;
        let triangular = TriangularSelectors::try_new(
            section_optional(triangular.trsm_blocked_min_dim)?.unwrap_or(
                CoreTuning::CONSERVATIVE
                    .selectors
                    .triangular
                    .trsm_blocked_min_dim,
            ),
            section_optional(triangular.trsm_panel_rows)?.unwrap_or(
                CoreTuning::CONSERVATIVE
                    .selectors
                    .triangular
                    .trsm_panel_rows,
            ),
            section_optional(triangular.base_case_max_dim)?.unwrap_or(
                CoreTuning::CONSERVATIVE
                    .selectors
                    .triangular
                    .base_case_max_dim,
            ),
        )
        .map_err(core_section_error)?;
        let ple = PleSelectors::try_new(
            section_optional(ple.panel_base_max_cols)?,
            section_optional(ple.blocked_back_sub_min_dim)?.unwrap_or(
                CoreTuning::CONSERVATIVE
                    .selectors
                    .ple
                    .blocked_back_sub_min_dim,
            ),
            section_optional(ple.scalar_base_max_cols)?
                .unwrap_or(CoreTuning::CONSERVATIVE.selectors.ple.scalar_base_max_cols),
            section_optional(ple.panel_byte_lane_max_cols)?.unwrap_or(
                CoreTuning::CONSERVATIVE
                    .selectors
                    .ple
                    .panel_byte_lane_max_cols,
            ),
            section_optional(ple.panel_u16_lane_max_cols)?.unwrap_or(
                CoreTuning::CONSERVATIVE
                    .selectors
                    .ple
                    .panel_u16_lane_max_cols,
            ),
        )
        .map_err(core_section_error)?;
        let positive = |value, field| {
            section_optional(value)?
                .map(|n| {
                    NonZeroUsize::new(n).ok_or_else(|| {
                        core_section_error(out_of_range(ProfileFamily::Gemm, field, 0u64))
                    })
                })
                .transpose()
        };
        let batch_cap = positive(
            gemm.panel_parallel_batch_cap,
            ProfileField::PanelParallelBatchCap,
        )?;
        let byte_row_panel_cols =
            positive(gemm.byte_row_panel_cols, ProfileField::ByteRowPanelCols)?;
        let gemm = GemmSelectors::try_new(
            section_optional(gemm.row_tile)?
                .unwrap_or(CoreTuning::CONSERVATIVE.selectors.gemm.row_tile),
            section_optional(gemm.col_tile)?
                .unwrap_or(CoreTuning::CONSERVATIVE.selectors.gemm.col_tile),
            section_optional(gemm.axpy_fast_path_min_volume)?.unwrap_or(
                CoreTuning::CONSERVATIVE
                    .selectors
                    .gemm
                    .axpy_fast_path_min_volume,
            ),
            section_optional(gemm.winograd_min_dim)?
                .unwrap_or(CoreTuning::CONSERVATIVE.selectors.gemm.winograd_min_dim),
        )
        .map_err(core_section_error)?
        .with_panel_parallel_min_products(
            section_optional(gemm.panel_parallel_min_products)?.unwrap_or(
                CoreTuning::CONSERVATIVE
                    .selectors
                    .gemm
                    .panel_parallel_min_products,
            ),
        )
        .with_montgomery(MontgomeryGemm {
            route: match section_optional(gemm.montgomery_route)?.unwrap_or(0) {
                0 => MontgomeryGemmRoute::Auto,
                1 => MontgomeryGemmRoute::Integer,
                2 => MontgomeryGemmRoute::Digits,
                _ => return Err(SectionError::InvalidBody("unknown montgomery_route".into())),
            },
            tile: match section_optional(gemm.montgomery_tile)?.unwrap_or(0) {
                0 => ExactTile::FourByTwelve,
                1 => ExactTile::OneByFour,
                _ => return Err(SectionError::InvalidBody("unknown montgomery_tile".into())),
            },
            min_operand_bytes: section_optional(gemm.montgomery_min_operand_bytes)?
                .and_then(std::num::NonZeroUsize::new),
            panel_group: section_optional(gemm.montgomery_panel_group)?
                .and_then(std::num::NonZeroUsize::new),
            digit_width: section_optional(gemm.montgomery_digit_width)?
                .and_then(std::num::NonZeroU32::new),
        })
        .with_gf251_route(match section_optional(gemm.gf251_route)?.unwrap_or(0) {
            0 => Gf251GemmRoute::Auto,
            1 => Gf251GemmRoute::F32Cascade,
            2 => Gf251GemmRoute::IntegerPanel,
            3 => Gf251GemmRoute::ByteLaneBaseline,
            value => {
                return Err(SectionError::SelectorOutOfRange {
                    family: "gemm",
                    field: "gf251_route",
                    value,
                });
            }
        })
        .with_byte_prime_register_block(
            section_optional(gemm.byte_prime_register_block)?
                .unwrap_or(CoreSelectors::CONSERVATIVE.gemm.byte_prime_register_block),
        )
        .with_skinny_output(SkinnyOutputGemm {
            route: match section_optional(gemm.skinny_output_route)?.unwrap_or(0) {
                0 => SkinnyOutputRoute::Auto,
                1 => SkinnyOutputRoute::Baseline,
                2 => SkinnyOutputRoute::ForceSkinny,
                value => {
                    return Err(SectionError::SelectorOutOfRange {
                        family: "gemm",
                        field: "skinny_output_route",
                        value,
                    });
                }
            },
            min_rows: section_optional(gemm.skinny_output_min_rows)?.and_then(NonZeroUsize::new),
            min_inner: section_optional(gemm.skinny_output_min_inner)?.and_then(NonZeroUsize::new),
            min_cols: section_optional(gemm.skinny_output_min_cols)?.and_then(NonZeroUsize::new),
            max_cols: section_optional(gemm.skinny_output_max_cols)?.and_then(NonZeroUsize::new),
            max_bytes: section_optional(gemm.skinny_output_max_bytes)?.and_then(NonZeroUsize::new),
            slab_bytes: section_optional(gemm.skinny_output_slab_bytes)?
                .and_then(NonZeroUsize::new),
        })
        .with_gf256_gemm_row_grain(positive(
            gemm.gf256_gemm_row_grain,
            ProfileField::Gf256GemmRowGrain,
        )?)
        .with_gf256_gemm_padding_lines(positive(
            gemm.gf256_gemm_padding_lines,
            ProfileField::Gf256GemmPaddingLines,
        )?)
        .with_gf256_karatsuba_min_order(positive(
            gemm.gf256_karatsuba_min_order,
            ProfileField::Gf256KaratsubaMinOrder,
        )?)
        .with_panel_parallel_batch_cap(batch_cap)
        .with_panel_parallel_min_vector_chunks(section_optional(
            gemm.panel_parallel_min_vector_chunks,
        )?)
        .with_panel_evaluation_min_operand_bytes(section_optional(
            gemm.panel_evaluation_min_operand_bytes,
        )?)
        .with_panel_workspace_retention_bytes(section_optional(
            gemm.panel_workspace_retention_bytes,
        )?)
        .with_transpose_tile_bytes(section_optional(gemm.transpose_tile_bytes)?)
        .with_byte_row_panel_cols(byte_row_panel_cols)
        .with_panel_signed_owned_finish(
            section_optional(gemm.panel_signed_owned_finish)?
                .unwrap_or(CoreSelectors::CONSERVATIVE.gemm.panel_signed_owned_finish),
        );
        let field_vec = FieldVecSelectors::try_new(
            section_optional(field_vec.dot_chunk_len)?
                .unwrap_or(CoreTuning::CONSERVATIVE.selectors.field_vec.dot_chunk_len),
        )
        .map_err(core_section_error)?;
        let charpoly = CharpolySelectors::try_new(
            section_optional(charpoly.keller_gehrig_min_dim)?.unwrap_or(
                CoreTuning::CONSERVATIVE
                    .selectors
                    .charpoly
                    .keller_gehrig_min_dim,
            ),
            section_optional(charpoly.minpoly_early_stop_bits)?.unwrap_or(
                CoreTuning::CONSERVATIVE
                    .selectors
                    .charpoly
                    .minpoly_early_stop_bits,
            ),
        )
        .map_err(core_section_error)?
        .with_block_krylov_width(
            section_optional(charpoly.block_krylov_width)?
                .unwrap_or(CoreSelectors::CONSERVATIVE.charpoly.block_krylov_width),
        );
        let polynomial = PolynomialSelectors::try_new(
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
            section_optional(polynomial.interpolate_fast_min_points)?.unwrap_or(
                CoreTuning::CONSERVATIVE
                    .selectors
                    .polynomial
                    .interpolate_fast_min_points,
            ),
        )
        .map_err(core_section_error)?;
        let prime_route = PrimeRouteSelectors::try_new(
            section_optional(prime_route.f32_min_prime)?
                .unwrap_or(CoreTuning::CONSERVATIVE.selectors.prime_route.f32_min_prime),
            section_optional(prime_route.f32_min_cols)?
                .unwrap_or(CoreTuning::CONSERVATIVE.selectors.prime_route.f32_min_cols),
            section_optional(prime_route.f64_min_cols)?
                .unwrap_or(CoreTuning::CONSERVATIVE.selectors.prime_route.f64_min_cols),
            section_optional(prime_route.f32_k_chunk_cap)?.unwrap_or(
                CoreTuning::CONSERVATIVE
                    .selectors
                    .prime_route
                    .f32_k_chunk_cap,
            ),
            section_optional(prime_route.f64_k_chunk_cap)?.unwrap_or(
                CoreTuning::CONSERVATIVE
                    .selectors
                    .prime_route
                    .f64_k_chunk_cap,
            ),
        )
        .map_err(core_section_error)?;
        let extension_field = ExtensionFieldSelectors {
            log_table_bytes: section_optional(extension_field.log_table_bytes)?
                .unwrap_or(CoreSelectors::CONSERVATIVE.extension_field.log_table_bytes),
            max_panel_base_products: section_optional(extension_field.max_panel_base_products)?
                .unwrap_or(
                    CoreSelectors::CONSERVATIVE
                        .extension_field
                        .max_panel_base_products,
                ),
            fixed_sparse_matvec_coordinates: match section_optional(
                extension_field.fixed_sparse_matvec_coordinates,
            )? {
                None => {
                    CoreSelectors::CONSERVATIVE
                        .extension_field
                        .fixed_sparse_matvec_coordinates
                }
                Some(0) => false,
                Some(1) => true,
                Some(value) => {
                    return Err(core_section_error(out_of_range(
                        ProfileFamily::ExtensionField,
                        ProfileField::FixedSparseMatvecCoordinates,
                        value,
                    )));
                }
            },
            fixed_sparse_matmat_decode: match section_optional(
                extension_field.fixed_sparse_matmat_decode,
            )? {
                None => {
                    CoreSelectors::CONSERVATIVE
                        .extension_field
                        .fixed_sparse_matmat_decode
                }
                Some(0) => false,
                Some(1) => true,
                Some(value) => {
                    return Err(core_section_error(out_of_range(
                        ProfileFamily::ExtensionField,
                        ProfileField::FixedSparseMatmatDecode,
                        value,
                    )));
                }
            },
            sparse_convolution: match section_optional(extension_field.sparse_convolution)? {
                None => {
                    CoreSelectors::CONSERVATIVE
                        .extension_field
                        .sparse_convolution
                }
                Some(0) => false,
                Some(1) => true,
                Some(value) => {
                    return Err(core_section_error(out_of_range(
                        ProfileFamily::ExtensionField,
                        ProfileField::SparseConvolution,
                        value,
                    )));
                }
            },
            tower_flat_route: match section_optional(extension_field.tower_flat_route)? {
                None | Some(0) => TowerFlatRoute::Auto,
                Some(1) => TowerFlatRoute::Native,
                Some(2) => TowerFlatRoute::Flat,
                Some(value) => {
                    return Err(core_section_error(out_of_range(
                        ProfileFamily::ExtensionField,
                        ProfileField::TowerFlatRoute,
                        value,
                    )))
                }
            },
            sparse_matmul_route: match section_optional(extension_field.sparse_matmul_route)? {
                None => {
                    CoreSelectors::CONSERVATIVE
                        .extension_field
                        .sparse_matmul_route
                }
                Some(0) => SparseMatmulRoute::Auto,
                Some(1) => SparseMatmulRoute::Generic,
                Some(2) => SparseMatmulRoute::Table,
                Some(value) => {
                    return Err(core_section_error(out_of_range(
                        ProfileFamily::ExtensionField,
                        ProfileField::SparseMatmulRoute,
                        value,
                    )));
                }
            },
        };
        let sparse = SparseSelectors::try_new(
            section_optional(sparse.block_csr_default_rows)?.unwrap_or(
                CoreTuning::CONSERVATIVE
                    .selectors
                    .sparse
                    .block_csr_default_rows,
            ),
        )
        .map_err(core_section_error)?
        .with_rref_direct_max_degree(
            section_optional(sparse.rref_direct_max_degree)?.unwrap_or(
                CoreTuning::CONSERVATIVE
                    .selectors
                    .sparse
                    .rref_direct_max_degree,
            ),
        )
        .with_rref_pivot_lookahead(
            section_optional(sparse.rref_pivot_lookahead)?.unwrap_or(
                CoreTuning::CONSERVATIVE
                    .selectors
                    .sparse
                    .rref_pivot_lookahead,
            ),
        );
        let selectors = CoreSelectors {
            bit_backend,
            bit_matrix,
            soa_batch,
            m4rm,
            dense_inverse,
            triangular,
            ple,
            gemm,
            field_vec,
            charpoly,
            polynomial,
            prime_route,
            extension_field,
            sparse,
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
        bit_backend,
        1 << 0,
        [simd_min_words => CorePresence::SIMD_MIN_WORDS]
    );
    family!(
        bit_matrix,
        1 << 1,
        [
            matvec_simd_min_words => 1 << 1,
            transpose_simple_max_blocks => 1 << 2,
            transpose_macro_tile_blocks => 1 << 3,
        ]
    );
    family!(
        soa_batch,
        1 << 2,
        [parallel_min_len => 1 << 4, parallel_chunk_len => 1 << 5]
    );
    family!(
        m4rm,
        1 << 3,
        [
            table_width => CorePresence::M4RM_TABLE_WIDTH,
            table_count => CorePresence::M4RM_TABLE_COUNT,
            row_block => CorePresence::M4RM_ROW_BLOCK,
            parallel_min_worker_bytes => CorePresence::M4RM_PARALLEL_MIN_WORKER_BYTES,
        ]
    );
    family!(
        dense_inverse,
        1 << 4,
        [m4ri_min_dim => 1 << 13, blocked_min_dim => 1 << 14]
    );
    family!(
        triangular,
        1 << 5,
        [
            trsm_blocked_min_dim => 1 << 15,
            trsm_panel_rows => 1 << 16,
            base_case_max_dim => CorePresence::TRI_BASE_MAX_DIM,
        ]
    );
    family!(
        ple,
        1 << 6,
        [
            panel_base_max_cols => CorePresence::PANEL_BASE_MAX_COLS,
            blocked_back_sub_min_dim => 1 << 19,
            scalar_base_max_cols => 1 << 20,
            panel_byte_lane_max_cols => 1 << 21,
            panel_u16_lane_max_cols => 1 << 22,
        ]
    );
    family!(
        gemm,
        1 << 7,
        [
            row_tile => 1 << 23,
            col_tile => 1 << 24,
            axpy_fast_path_min_volume => 1 << 25,
            winograd_min_dim => 1 << 26,
            panel_parallel_min_products => 1 << 44,
            montgomery_route => 1 << 46,
            montgomery_tile => 1 << 47,
            montgomery_min_operand_bytes => 1 << 48,
            montgomery_panel_group => 1 << 49,
            montgomery_digit_width => 1 << 50,
            gf256_gemm_row_grain => CorePresence::GF256_GEMM_ROW_GRAIN,
            gf256_gemm_padding_lines => CorePresence::GF256_GEMM_PADDING_LINES,
            gf256_karatsuba_min_order => CorePresence::GF256_KARATSUBA_MIN_ORDER,
            panel_parallel_batch_cap => CorePresence::PANEL_PARALLEL_BATCH_CAP,
            panel_parallel_min_vector_chunks => CorePresence::PANEL_PARALLEL_MIN_VECTOR_CHUNKS,
            panel_evaluation_min_operand_bytes => CorePresence::PANEL_EVALUATION_MIN_OPERAND_BYTES,
            panel_workspace_retention_bytes => CorePresence::PANEL_WORKSPACE_RETENTION_BYTES,
            transpose_tile_bytes => CorePresence::TRANSPOSE_TILE_BYTES,
            byte_row_panel_cols => CorePresence::BYTE_ROW_PANEL_COLS,
            panel_signed_owned_finish => CorePresence::PANEL_SIGNED_OWNED_FINISH,
            gf251_route => CorePresence::GF251_ROUTE,
            byte_prime_register_block => CorePresence::BYTE_PRIME_REGISTER_BLOCK,
            skinny_output_route => CorePresence::SKINNY_OUTPUT,
            skinny_output_min_rows => CorePresence::SKINNY_OUTPUT,
            skinny_output_min_inner => CorePresence::SKINNY_OUTPUT,
            skinny_output_min_cols => CorePresence::SKINNY_OUTPUT,
            skinny_output_max_cols => CorePresence::SKINNY_OUTPUT,
            skinny_output_max_bytes => CorePresence::SKINNY_OUTPUT,
            skinny_output_slab_bytes => CorePresence::SKINNY_OUTPUT,
        ]
    );
    family!(field_vec, 1 << 8, [dot_chunk_len => 1 << 27]);
    family!(
        charpoly,
        1 << 9,
        [
            keller_gehrig_min_dim => 1 << 28,
            minpoly_early_stop_bits => 1 << 40,
            block_krylov_width => CorePresence::BLOCK_KRYLOV_WIDTH,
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
            interpolate_fast_min_points => 1 << 33,
        ]
    );
    family!(
        prime_route,
        1 << 11,
        [
            f32_min_prime => 1 << 34,
            f32_min_cols => 1 << 35,
            f64_min_cols => 1 << 36,
            f32_k_chunk_cap => 1 << 37,
            f64_k_chunk_cap => 1 << 38,
        ]
    );
    family!(
        extension_field,
        1 << 13,
        [
            log_table_bytes => 1 << 43,
            max_panel_base_products => 1 << 45,
            fixed_sparse_matvec_coordinates => CorePresence::FIXED_SPARSE_MATVEC_COORDINATES,
            fixed_sparse_matmat_decode => CorePresence::FIXED_SPARSE_MATMAT_DECODE,
            sparse_convolution => CorePresence::SPARSE_CONVOLUTION,
            tower_flat_route => CorePresence::TOWER_FLAT_ROUTE,
            sparse_matmul_route => CorePresence::SPARSE_MATMUL_ROUTE,
        ]
    );
    family!(
        sparse, 1 << 12, [
            block_csr_default_rows => 1 << 39,
            rref_pivot_lookahead => 1 << 41,
            rref_direct_max_degree => 1 << 42,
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
        "bit_backend",
        1 << 0,
        [
            "simd_min_words" => CorePresence::SIMD_MIN_WORDS => selectors.bit_backend.simd_min_words.expect("declared SIMD threshold"),
        ]
    );
    family!(
        "bit_matrix",
        1 << 1,
        [
            "matvec_simd_min_words" => 1 << 1 => selectors.bit_matrix.matvec_simd_min_words,
            "transpose_simple_max_blocks" => 1 << 2 => selectors.bit_matrix.transpose_simple_max_blocks,
            "transpose_macro_tile_blocks" => 1 << 3 => selectors.bit_matrix.transpose_macro_tile_blocks,
        ]
    );
    family!(
        "soa_batch",
        1 << 2,
        [
            "parallel_min_len" => 1 << 4 => selectors.soa_batch.parallel_min_len,
            "parallel_chunk_len" => 1 << 5 => selectors.soa_batch.parallel_chunk_len,
        ]
    );
    family!(
        "m4rm",
        1 << 3,
        [
            "table_width" => CorePresence::M4RM_TABLE_WIDTH => selectors.m4rm.table_width.expect("declared M4RM extent"),
            "table_count" => CorePresence::M4RM_TABLE_COUNT => selectors.m4rm.table_count.expect("declared M4RM extent"),
            "row_block" => CorePresence::M4RM_ROW_BLOCK => selectors.m4rm.row_block.expect("declared M4RM extent"),
            "parallel_min_worker_bytes" => CorePresence::M4RM_PARALLEL_MIN_WORKER_BYTES => selectors.m4rm.parallel_min_worker_bytes.expect("declared M4RM threshold").get(),
        ]
    );
    family!(
        "dense_inverse",
        1 << 4,
        [
            "m4ri_min_dim" => 1 << 13 => selectors.dense_inverse.m4ri_min_dim,
            "blocked_min_dim" => 1 << 14 => selectors.dense_inverse.blocked_min_dim,
        ]
    );
    family!(
        "triangular",
        1 << 5,
        [
            "trsm_blocked_min_dim" => 1 << 15 => selectors.triangular.trsm_blocked_min_dim,
            "trsm_panel_rows" => 1 << 16 => selectors.triangular.trsm_panel_rows,
            "base_case_max_dim" => CorePresence::TRI_BASE_MAX_DIM => selectors.triangular.base_case_max_dim,
        ]
    );
    family!(
        "ple",
        1 << 6,
        [
            "panel_base_max_cols" => CorePresence::PANEL_BASE_MAX_COLS => selectors.ple.panel_base_max_cols(),
            "blocked_back_sub_min_dim" => 1 << 19 => selectors.ple.blocked_back_sub_min_dim,
            "scalar_base_max_cols" => 1 << 20 => selectors.ple.scalar_base_max_cols,
            "panel_byte_lane_max_cols" => 1 << 21 => selectors.ple.panel_byte_lane_max_cols,
            "panel_u16_lane_max_cols" => 1 << 22 => selectors.ple.panel_u16_lane_max_cols,
        ]
    );
    family!(
        "gemm",
        1 << 7,
        [
            "row_tile" => 1 << 23 => selectors.gemm.row_tile,
            "col_tile" => 1 << 24 => selectors.gemm.col_tile,
            "axpy_fast_path_min_volume" => 1 << 25 => selectors.gemm.axpy_fast_path_min_volume,
            "winograd_min_dim" => 1 << 26 => selectors.gemm.winograd_min_dim,
            "panel_parallel_min_products" => 1 << 44 => selectors.gemm.panel_parallel_min_products,
            "montgomery_route" => 1 << 46 => selectors.gemm.montgomery.route as usize,
            "montgomery_tile" => 1 << 47 => selectors.gemm.montgomery.tile as usize,
            "montgomery_min_operand_bytes" => 1 << 48 => selectors.gemm.montgomery.min_operand_bytes.map_or(0, std::num::NonZeroUsize::get),
            "montgomery_panel_group" => 1 << 49 => selectors.gemm.montgomery.panel_group.map_or(0, std::num::NonZeroUsize::get),
            "montgomery_digit_width" => 1 << 50 => selectors.gemm.montgomery.digit_width.map_or(0, |v| v.get() as usize),
            "gf256_gemm_row_grain" => CorePresence::GF256_GEMM_ROW_GRAIN => selectors.gemm.gf256_gemm_row_grain.expect("declared rows"),
            "gf256_gemm_padding_lines" => CorePresence::GF256_GEMM_PADDING_LINES => selectors.gemm.gf256_gemm_padding_lines.expect("declared lines"),
            "gf256_karatsuba_min_order" => CorePresence::GF256_KARATSUBA_MIN_ORDER => selectors.gemm.gf256_karatsuba_min_order.expect("declared minimum order"),
            "panel_parallel_batch_cap" => CorePresence::PANEL_PARALLEL_BATCH_CAP => selectors.gemm.panel_parallel_batch_cap.expect("declared batch cap"),
            "panel_parallel_min_vector_chunks" => CorePresence::PANEL_PARALLEL_MIN_VECTOR_CHUNKS => selectors.gemm.panel_parallel_min_vector_chunks.expect("declared vector grain"),
            "panel_evaluation_min_operand_bytes" => CorePresence::PANEL_EVALUATION_MIN_OPERAND_BYTES => selectors.gemm.panel_evaluation_min_operand_bytes.expect("declared operand size"),
            "panel_workspace_retention_bytes" => CorePresence::PANEL_WORKSPACE_RETENTION_BYTES => selectors.gemm.panel_workspace_retention_bytes.expect("declared retention limit"),
            "transpose_tile_bytes" => CorePresence::TRANSPOSE_TILE_BYTES => selectors.gemm.transpose_tile_bytes.expect("declared transpose tile width"),
            "byte_row_panel_cols" => CorePresence::BYTE_ROW_PANEL_COLS => selectors.gemm.byte_row_panel_cols.expect("declared byte row-panel width").get(),
            "panel_signed_owned_finish" => CorePresence::PANEL_SIGNED_OWNED_FINISH => selectors.gemm.panel_signed_owned_finish,
            "gf251_route" => CorePresence::GF251_ROUTE => selectors.gemm.gf251_route as usize,
            "byte_prime_register_block" => CorePresence::BYTE_PRIME_REGISTER_BLOCK => selectors.gemm.byte_prime_register_block,
            "skinny_output_route" => CorePresence::SKINNY_OUTPUT => selectors.gemm.skinny_output.route as usize,
            "skinny_output_min_rows" => CorePresence::SKINNY_OUTPUT => selectors.gemm.skinny_output.min_rows.map_or(0, NonZeroUsize::get),
            "skinny_output_min_inner" => CorePresence::SKINNY_OUTPUT => selectors.gemm.skinny_output.min_inner.map_or(0, NonZeroUsize::get),
            "skinny_output_min_cols" => CorePresence::SKINNY_OUTPUT => selectors.gemm.skinny_output.min_cols.map_or(0, NonZeroUsize::get),
            "skinny_output_max_cols" => CorePresence::SKINNY_OUTPUT => selectors.gemm.skinny_output.max_cols.map_or(0, NonZeroUsize::get),
            "skinny_output_max_bytes" => CorePresence::SKINNY_OUTPUT => selectors.gemm.skinny_output.max_bytes.map_or(0, NonZeroUsize::get),
            "skinny_output_slab_bytes" => CorePresence::SKINNY_OUTPUT => selectors.gemm.skinny_output.slab_bytes.map_or(0, NonZeroUsize::get),
        ]
    );
    family!(
        "field_vec",
        1 << 8,
        ["dot_chunk_len" => 1 << 27 => selectors.field_vec.dot_chunk_len]
    );
    family!(
        "charpoly",
        1 << 9,
        [
            "keller_gehrig_min_dim" => 1 << 28 => selectors.charpoly.keller_gehrig_min_dim,
            "minpoly_early_stop_bits" => 1 << 40 => selectors.charpoly.minpoly_early_stop_bits,
            "block_krylov_width" => CorePresence::BLOCK_KRYLOV_WIDTH => selectors.charpoly.block_krylov_width,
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
            "interpolate_fast_min_points" => 1 << 33 => selectors.polynomial.interpolate_fast_min_points,
        ]
    );
    family!(
        "prime_route",
        1 << 11,
        [
            "f32_min_prime" => 1 << 34 => selectors.prime_route.f32_min_prime,
            "f32_min_cols" => 1 << 35 => selectors.prime_route.f32_min_cols,
            "f64_min_cols" => 1 << 36 => selectors.prime_route.f64_min_cols,
            "f32_k_chunk_cap" => 1 << 37 => selectors.prime_route.f32_k_chunk_cap,
            "f64_k_chunk_cap" => 1 << 38 => selectors.prime_route.f64_k_chunk_cap,
        ]
    );
    family!(
        "extension_field",
        1 << 13,
        [
            "log_table_bytes" => 1 << 43 => selectors.extension_field.log_table_bytes,
            "max_panel_base_products" => 1 << 45 => selectors.extension_field.max_panel_base_products,
            "fixed_sparse_matvec_coordinates" => CorePresence::FIXED_SPARSE_MATVEC_COORDINATES
                => usize::from(selectors.extension_field.fixed_sparse_matvec_coordinates),
            "fixed_sparse_matmat_decode" => CorePresence::FIXED_SPARSE_MATMAT_DECODE
                => usize::from(selectors.extension_field.fixed_sparse_matmat_decode),
            "sparse_convolution" => CorePresence::SPARSE_CONVOLUTION => usize::from(selectors.extension_field.sparse_convolution),
            "tower_flat_route" => CorePresence::TOWER_FLAT_ROUTE => selectors.extension_field.tower_flat_route as usize,
            "sparse_matmul_route" => CorePresence::SPARSE_MATMUL_ROUTE
                => selectors.extension_field.sparse_matmul_route as usize,
        ]
    );
    family!(
        "sparse",
        1 << 12,
        [
            "block_csr_default_rows" => 1 << 39 => selectors.sparse.block_csr_default_rows,
            "rref_direct_max_degree" => 1 << 42 => selectors.sparse.rref_direct_max_degree,
            "rref_pivot_lookahead" => 1 << 41 => selectors.sparse.rref_pivot_lookahead,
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
    bit_backend: Present<JsonBitBackend>,
    bit_matrix: Present<JsonBitMatrix>,
    soa_batch: Present<JsonSoaBatch>,
    m4rm: Present<JsonM4rm>,
    dense_inverse: Present<JsonDenseInverse>,
    triangular: Present<JsonTriangular>,
    ple: Present<JsonPle>,
    gemm: Present<JsonGemm>,
    field_vec: Present<JsonFieldVec>,
    charpoly: Present<JsonCharpoly>,
    polynomial: Present<JsonPolynomial>,
    prime_route: Present<JsonPrimeRoute>,
    extension_field: Present<JsonExtensionField>,
    sparse: Present<JsonSparse>,
}

#[cfg(feature = "tuning-profile")]
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct JsonBitBackend {
    simd_min_words: Present<usize>,
}

#[cfg(feature = "tuning-profile")]
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct JsonBitMatrix {
    matvec_simd_min_words: Present<usize>,
    transpose_simple_max_blocks: Present<usize>,
    transpose_macro_tile_blocks: Present<usize>,
}

#[cfg(feature = "tuning-profile")]
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct JsonSoaBatch {
    parallel_min_len: Present<usize>,
    parallel_chunk_len: Present<usize>,
}

#[cfg(feature = "tuning-profile")]
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct JsonM4rm {
    table_width: Present<usize>,
    table_count: Present<usize>,
    row_block: Present<usize>,
    parallel_min_worker_bytes: Present<usize>,
}

#[cfg(feature = "tuning-profile")]
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct JsonDenseInverse {
    m4ri_min_dim: Present<usize>,
    blocked_min_dim: Present<usize>,
}

#[cfg(feature = "tuning-profile")]
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct JsonTriangular {
    trsm_blocked_min_dim: Present<usize>,
    trsm_panel_rows: Present<usize>,
    base_case_max_dim: Present<usize>,
}

#[cfg(feature = "tuning-profile")]
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct JsonPle {
    panel_base_max_cols: Present<usize>,
    blocked_back_sub_min_dim: Present<usize>,
    scalar_base_max_cols: Present<usize>,
    panel_byte_lane_max_cols: Present<usize>,
    panel_u16_lane_max_cols: Present<usize>,
}

#[cfg(feature = "tuning-profile")]
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct JsonGemm {
    row_tile: Present<usize>,
    col_tile: Present<usize>,
    axpy_fast_path_min_volume: Present<usize>,
    winograd_min_dim: Present<usize>,
    panel_parallel_min_products: Present<usize>,
    montgomery_route: Present<usize>,
    montgomery_tile: Present<usize>,
    /// Inclusive Auto cutoff. Zero or omission uses the structural L2 rule.
    montgomery_min_operand_bytes: Present<usize>,
    montgomery_panel_group: Present<usize>,
    montgomery_digit_width: Present<u32>,
    gf256_gemm_row_grain: Present<usize>,
    gf256_gemm_padding_lines: Present<usize>,
    gf256_karatsuba_min_order: Present<usize>,
    panel_parallel_batch_cap: Present<usize>,
    panel_parallel_min_vector_chunks: Present<usize>,
    panel_evaluation_min_operand_bytes: Present<usize>,
    panel_workspace_retention_bytes: Present<usize>,
    transpose_tile_bytes: Present<usize>,
    byte_row_panel_cols: Present<usize>,
    panel_signed_owned_finish: Present<bool>,
    gf251_route: Present<u64>,
    byte_prime_register_block: Present<bool>,
    skinny_output_route: Present<u64>,
    skinny_output_min_rows: Present<usize>,
    skinny_output_min_inner: Present<usize>,
    skinny_output_min_cols: Present<usize>,
    skinny_output_max_cols: Present<usize>,
    skinny_output_max_bytes: Present<usize>,
    skinny_output_slab_bytes: Present<usize>,
}

#[cfg(feature = "tuning-profile")]
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct JsonFieldVec {
    dot_chunk_len: Present<usize>,
}

#[cfg(feature = "tuning-profile")]
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct JsonCharpoly {
    keller_gehrig_min_dim: Present<usize>,
    minpoly_early_stop_bits: Present<usize>,
    block_krylov_width: Present<usize>,
}

#[cfg(feature = "tuning-profile")]
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct JsonPolynomial {
    karatsuba_min_degree: Present<usize>,
    karatsuba_max_out_len: Present<usize>,
    div_rem_fast_min_len: Present<usize>,
    subproduct_min_len: Present<usize>,
    interpolate_fast_min_points: Present<usize>,
}

#[cfg(feature = "tuning-profile")]
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct JsonPrimeRoute {
    f32_min_prime: Present<usize>,
    f32_min_cols: Present<usize>,
    f64_min_cols: Present<usize>,
    f32_k_chunk_cap: Present<usize>,
    f64_k_chunk_cap: Present<usize>,
}

#[cfg(feature = "tuning-profile")]
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct JsonExtensionField {
    log_table_bytes: Present<usize>,
    max_panel_base_products: Present<usize>,
    fixed_sparse_matvec_coordinates: Present<u64>,
    fixed_sparse_matmat_decode: Present<u64>,
    sparse_convolution: Present<u64>,
    tower_flat_route: Present<u64>,
    sparse_matmul_route: Present<u64>,
}

#[cfg(feature = "tuning-profile")]
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct JsonSparse {
    block_csr_default_rows: Present<usize>,
    rref_pivot_lookahead: Present<usize>,
    rref_direct_max_degree: Present<usize>,
}

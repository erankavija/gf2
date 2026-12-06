//! Coding-owned tuning selectors and their process-wide typed accessor; the
//! generic process authority is [`gf2_core::tuning`]. The section holds two
//! selector families: `encode`, the profile half of the batch-encoding family
//! dispatch of [`crate::bch::encode::EncodeFamily`], and `decode`, the
//! batch-decoding bounds the section stores, validates and serializes.

use std::fmt;
use std::num::NonZeroUsize;

use gf2_core::tuning::{active_section, ActiveSection, SectionError, SectionId, TuningSection};

use crate::ldpc::QcRouteBounds;

pub use crate::bch::encode::{
    BITSLICE_INTERLEAVED_MIN_BATCH, CLMUL_FOLD_MIN_BATCH, TABLE_REMAINDER_MIN_BATCH,
    TABLE_REMAINDER_MIN_REDUNDANCY,
};

/// Conservative [`DecodeSelectors::lane_min_frames`]: the largest value of
/// the field's domain.
pub const LANE_MIN_FRAMES: usize = usize::MAX;

/// Conservative [`DecodeSelectors::lane_max_edges`]: the smallest value of
/// the field's domain.
pub const LANE_MAX_EDGES: usize = 0;

/// Conservative upper bound on configured decode workers.
pub const LANE_MAX_WORKERS: NonZeroUsize = NonZeroUsize::MIN;

/// Conservative [`DecodeSelectors::granules_per_task`]: the smallest value of
/// the field's domain.
pub const GRANULES_PER_TASK: NonZeroUsize = NonZeroUsize::MIN;

/// Validated selectors for batch-encoding family dispatch.
///
/// The four profile fields are lower bounds a plan or batch must clear before
/// the family each names is selected: the first two before
/// [`EncodeFamily::TableRemainder`](crate::bch::encode::EncodeFamily::TableRemainder),
/// then one each for
/// [`EncodeFamily::BitsliceInterleaved`](crate::bch::encode::EncodeFamily::BitsliceInterleaved)
/// and
/// [`EncodeFamily::ClmulFold`](crate::bch::encode::EncodeFamily::ClmulFold).
/// They compose with, and never override, the representation availability the
/// kernels report, so no selector value can select a family that cannot run.
/// `clmul_fold_run_blocks`, `clmul_fold_accumulators` and `clmul_fold_frames`
/// override the structural run length, accumulator count and frame-group size.
/// These overrides stay outside the serialized profile; by default the fold takes
/// [`clmul_fold_run_blocks`](crate::bch::encode::clmul_fold_run_blocks) of the
/// code's dimension and
/// [`clmul_fold_accumulators`](crate::bch::encode::clmul_fold_accumulators) of
/// its redundancy and dimension, and
/// [`clmul_fold_frames`](crate::bch::encode::clmul_fold_frames) of the same
/// shape and host L1 cache. Workspace construction prepares the installed
/// fold overrides; encoding reads them with the family it selects.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EncodeSelectors {
    table_remainder_min_redundancy: usize,
    table_remainder_min_batch: usize,
    bitslice_interleaved_min_batch: usize,
    clmul_fold_min_batch: usize,
    clmul_fold_run_blocks: Option<NonZeroUsize>,
    clmul_fold_accumulators: Option<usize>,
    clmul_fold_frames: Option<NonZeroUsize>,
}

impl EncodeSelectors {
    /// Builds the encode selector family. Every `usize` combination is
    /// admissible: zero opens an arm at every redundancy or batch length the
    /// representation implements it for, and [`usize::MAX`] closes it.
    ///
    /// # Errors
    ///
    /// Never returns an error; the [`SectionError`] result is the shape every
    /// owner codec builds a selector family through.
    pub fn try_new(
        table_remainder_min_redundancy: usize,
        table_remainder_min_batch: usize,
        bitslice_interleaved_min_batch: usize,
        clmul_fold_min_batch: usize,
    ) -> Result<Self, SectionError> {
        Ok(Self {
            table_remainder_min_redundancy,
            table_remainder_min_batch,
            bitslice_interleaved_min_batch,
            clmul_fold_min_batch,
            clmul_fold_run_blocks: None,
            clmul_fold_accumulators: None,
            clmul_fold_frames: None,
        })
    }

    /// Sets the message blocks [`EncodeFamily::ClmulFold`] stages per fold
    /// kernel call in place of the structural
    /// [`clmul_fold_run_blocks`](crate::bch::encode::clmul_fold_run_blocks),
    /// for equivalence tests, benchmarks and hosts whose balance differs. A
    /// chunk fold rounds it up to a whole number of chunks; the codewords are
    /// the same at every run length.
    ///
    /// [`EncodeFamily::ClmulFold`]: crate::bch::encode::EncodeFamily::ClmulFold
    #[must_use]
    pub const fn with_clmul_fold_run_blocks(mut self, blocks: NonZeroUsize) -> Self {
        self.clmul_fold_run_blocks = Some(blocks);
        self
    }

    /// Sets the accumulator count [`EncodeFamily::ClmulFold`] folds chunks
    /// into in place of the structural
    /// [`clmul_fold_accumulators`](crate::bch::encode::clmul_fold_accumulators),
    /// for equivalence tests, benchmarks and multipliers whose latency or
    /// issue rate differs. Zero selects the fold that runs one block at a
    /// time. At a redundancy of $W = \lceil r/64 \rceil$ words a positive
    /// count is clamped to the admissible $W + 1$ to
    /// [`FOLD_MAX_ACCUMULATORS`](gf2_kernels_simd::bch_encode::FOLD_MAX_ACCUMULATORS),
    /// and a redundancy above the widths the chunk fold unrolls folds one
    /// block at a time whatever the count; the codewords are the same at
    /// every count.
    ///
    /// [`EncodeFamily::ClmulFold`]: crate::bch::encode::EncodeFamily::ClmulFold
    #[must_use]
    pub const fn with_clmul_fold_accumulators(mut self, accumulators: usize) -> Self {
        self.clmul_fold_accumulators = Some(accumulators);
        self
    }

    /// Sets the frame-group size for the fold that runs one block at a time.
    ///
    /// The default [`clmul_fold_frames`](crate::bch::encode::clmul_fold_frames)
    /// keeps the group's scratch in L1. Workspace storage scales with the
    /// requested size and construction can panic if it is unrepresentable.
    /// The chunk fold's workspace and the encoded codewords are independent of
    /// this setting.
    #[must_use]
    pub const fn with_clmul_fold_frames(mut self, frames: NonZeroUsize) -> Self {
        self.clmul_fold_frames = Some(frames);
        self
    }

    /// Returns the minimum redundancy $r$ at which the table family is selected.
    #[must_use]
    pub const fn table_remainder_min_redundancy(&self) -> usize {
        self.table_remainder_min_redundancy
    }

    /// Returns the minimum batch length at which the table family is selected.
    #[must_use]
    pub const fn table_remainder_min_batch(&self) -> usize {
        self.table_remainder_min_batch
    }

    /// Returns the minimum batch length at which the bit-sliced interleaved
    /// family is selected.
    #[must_use]
    pub const fn bitslice_interleaved_min_batch(&self) -> usize {
        self.bitslice_interleaved_min_batch
    }

    /// Returns the minimum batch length at which the carry-less-multiply fold
    /// family is selected.
    #[must_use]
    pub const fn clmul_fold_min_batch(&self) -> usize {
        self.clmul_fold_min_batch
    }

    /// Returns the caller's fold run length in message blocks, `None` for the
    /// structural
    /// [`clmul_fold_run_blocks`](crate::bch::encode::clmul_fold_run_blocks).
    #[must_use]
    pub const fn clmul_fold_run_blocks(&self) -> Option<NonZeroUsize> {
        self.clmul_fold_run_blocks
    }

    /// Returns the caller's fold accumulator count, zero for the fold that
    /// runs one block at a time and `None` for the structural
    /// [`clmul_fold_accumulators`](crate::bch::encode::clmul_fold_accumulators).
    #[must_use]
    pub const fn clmul_fold_accumulators(&self) -> Option<usize> {
        self.clmul_fold_accumulators
    }

    /// Returns the caller's block-fold frame-group size, or `None` for
    /// [`clmul_fold_frames`](crate::bch::encode::clmul_fold_frames).
    #[must_use]
    pub const fn clmul_fold_frames(&self) -> Option<NonZeroUsize> {
        self.clmul_fold_frames
    }
}

/// Validated decode selector family of the coding section.
///
/// `lane_min_frames` is a lower bound on a count of occupied lanes and
/// `lane_max_edges` an upper bound on a Tanner-graph edge count, each over
/// all of `usize`; `lane_max_workers` bounds configured decode concurrency;
/// `granules_per_task` is a positive count of
/// preferred-granularity frame groups. The section stores, validates and
/// serializes these four, and
/// [`decide_batch_route`](crate::ldpc::decide_batch_route) reads the family to
/// decide the LDPC batch route. `qc_route` is a caller's override of the QC
/// route's bounds, never part of a profile; without one the route takes
/// [`QcRouteBounds::structural`] of its QC backend.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodeSelectors {
    lane_min_frames: usize,
    lane_max_edges: usize,
    lane_max_workers: NonZeroUsize,
    granules_per_task: NonZeroUsize,
    qc_route: Option<QcRouteBounds>,
}

impl DecodeSelectors {
    /// The conservative decode family: [`LANE_MIN_FRAMES`],
    /// [`LANE_MAX_EDGES`], [`LANE_MAX_WORKERS`] and [`GRANULES_PER_TASK`],
    /// which close the lane route, without a QC override: the QC kernels have
    /// a portable fallback on every host, so the QC route is the default
    /// wherever a code retains QC structure.
    pub const CONSERVATIVE: Self = Self {
        lane_min_frames: LANE_MIN_FRAMES,
        lane_max_edges: LANE_MAX_EDGES,
        lane_max_workers: LANE_MAX_WORKERS,
        granules_per_task: GRANULES_PER_TASK,
        qc_route: None,
    };

    /// Builds the decode selector family without a QC override. Every
    /// `lane_min_frames` and `lane_max_edges` is admissible.
    ///
    /// # Errors
    ///
    /// Returns [`SectionError::SelectorOutOfRange`] when `lane_max_workers` or
    /// `granules_per_task` is zero, because both counts are positive.
    pub fn try_new(
        lane_min_frames: usize,
        lane_max_edges: usize,
        lane_max_workers: usize,
        granules_per_task: usize,
    ) -> Result<Self, SectionError> {
        let lane_max_workers =
            NonZeroUsize::new(lane_max_workers).ok_or(SectionError::SelectorOutOfRange {
                family: "decode",
                field: "lane_max_workers",
                value: 0,
            })?;
        let granules_per_task =
            NonZeroUsize::new(granules_per_task).ok_or(SectionError::SelectorOutOfRange {
                family: "decode",
                field: "granules_per_task",
                value: 0,
            })?;
        Ok(Self {
            lane_min_frames,
            lane_max_edges,
            lane_max_workers,
            granules_per_task,
            qc_route: None,
        })
    }

    /// Sets the bounds of the QC route in place of the structural bounds of
    /// the QC backend, for equivalence tests, benchmarks and hosts whose
    /// crossover differs.
    #[must_use]
    pub const fn with_qc_route(mut self, bounds: QcRouteBounds) -> Self {
        self.qc_route = Some(bounds);
        self
    }

    /// Returns the lower bound on a count of occupied lanes.
    #[must_use]
    pub const fn lane_min_frames(&self) -> usize {
        self.lane_min_frames
    }

    /// Returns the upper bound on a Tanner-graph edge count.
    #[must_use]
    pub const fn lane_max_edges(&self) -> usize {
        self.lane_max_edges
    }

    /// Returns the upper bound on configured decode workers for lane eligibility.
    #[must_use]
    pub const fn lane_max_workers(&self) -> NonZeroUsize {
        self.lane_max_workers
    }

    /// Returns the count of preferred-granularity frame groups.
    #[must_use]
    pub const fn granules_per_task(&self) -> NonZeroUsize {
        self.granules_per_task
    }

    /// Returns the caller's bounds of the QC route, `None` for the structural
    /// bounds of the QC backend.
    #[must_use]
    pub const fn qc_route(&self) -> Option<QcRouteBounds> {
        self.qc_route
    }
}

/// The complete set of selector families the coding section carries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodingSelectors {
    /// Batch-encoding family selectors.
    pub encode: EncodeSelectors,
    /// Decode selector family.
    pub decode: DecodeSelectors,
}

impl CodingSelectors {
    /// The parser-free default selector families: every encode bound is the
    /// corresponding structural [`crate::bch::encode`] constant, which opens
    /// each family where its step shape is whole, and the decode family is
    /// [`DecodeSelectors::CONSERVATIVE`].
    pub const CONSERVATIVE: Self = Self {
        encode: EncodeSelectors {
            table_remainder_min_redundancy: TABLE_REMAINDER_MIN_REDUNDANCY,
            table_remainder_min_batch: TABLE_REMAINDER_MIN_BATCH,
            bitslice_interleaved_min_batch: BITSLICE_INTERLEAVED_MIN_BATCH,
            clmul_fold_min_batch: CLMUL_FOLD_MIN_BATCH,
            clmul_fold_run_blocks: None,
            clmul_fold_accumulators: None,
            clmul_fold_frames: None,
        },
        decode: DecodeSelectors::CONSERVATIVE,
    };
}

#[cfg(feature = "tuning-profile")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CodingPresence {
    encode: bool,
    table_remainder_min_redundancy: bool,
    table_remainder_min_batch: bool,
    bitslice_interleaved_min_batch: bool,
    clmul_fold_min_batch: bool,
    decode: bool,
    lane_min_frames: bool,
    lane_max_edges: bool,
    lane_max_workers: bool,
    granules_per_task: bool,
}

#[cfg(feature = "tuning-profile")]
impl CodingPresence {
    const COMPLETE: Self = Self {
        encode: true,
        table_remainder_min_redundancy: true,
        table_remainder_min_batch: true,
        bitslice_interleaved_min_batch: true,
        clmul_fold_min_batch: true,
        decode: true,
        lane_min_frames: true,
        lane_max_edges: true,
        lane_max_workers: true,
        granules_per_task: true,
    };
}

/// Coding-owned tuning section carried by `gf2-coding/encode`, the one wire
/// identity of every coding selector family.
#[derive(Clone, PartialEq, Eq)]
pub struct CodingTuning {
    selectors: CodingSelectors,
    #[cfg(feature = "tuning-profile")]
    presence: CodingPresence,
}

impl CodingTuning {
    /// The parser-free conservative coding section.
    pub const CONSERVATIVE: Self = Self {
        selectors: CodingSelectors::CONSERVATIVE,
        #[cfg(feature = "tuning-profile")]
        presence: CodingPresence::COMPLETE,
    };

    /// Builds a complete programmatic coding section.
    #[must_use]
    pub const fn from_selectors(selectors: CodingSelectors) -> Self {
        Self {
            selectors,
            #[cfg(feature = "tuning-profile")]
            presence: CodingPresence::COMPLETE,
        }
    }

    /// Returns the complete coding selector view.
    #[must_use]
    pub const fn selectors(&self) -> &CodingSelectors {
        &self.selectors
    }

    /// Returns the encode selector family consumed by the batch entry points.
    #[must_use]
    pub const fn encode(&self) -> &EncodeSelectors {
        &self.selectors.encode
    }

    /// Returns the decode selector family read by
    /// [`decide_batch_route`](crate::ldpc::decide_batch_route).
    #[must_use]
    pub const fn decode(&self) -> &DecodeSelectors {
        &self.selectors.decode
    }
}

impl fmt::Debug for CodingTuning {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut debug = formatter.debug_struct("CodingTuning");
        debug.field("selectors", &self.selectors);
        #[cfg(feature = "tuning-profile")]
        {
            let declared_families =
                usize::from(self.presence.encode) + usize::from(self.presence.decode);
            let declared_fields = usize::from(self.presence.table_remainder_min_redundancy)
                + usize::from(self.presence.table_remainder_min_batch)
                + usize::from(self.presence.bitslice_interleaved_min_batch)
                + usize::from(self.presence.clmul_fold_min_batch)
                + usize::from(self.presence.lane_min_frames)
                + usize::from(self.presence.lane_max_edges)
                + usize::from(self.presence.lane_max_workers)
                + usize::from(self.presence.granules_per_task);
            debug
                .field("declared_families", &declared_families)
                .field("declared_fields", &declared_fields);
        }
        debug.finish()
    }
}

impl TuningSection for CodingTuning {
    const ID: SectionId = SectionId::from_static("gf2-coding/encode");
    type Selectors = CodingSelectors;

    fn conservative() -> &'static Self {
        static CONSERVATIVE: CodingTuning = CodingTuning::CONSERVATIVE;
        &CONSERVATIVE
    }

    fn selectors(&self) -> &Self::Selectors {
        &self.selectors
    }
}

/// Returns the process-wide coding tuning section and resolution provenance;
/// the returned section holds every selector family.
///
/// This wrapper performs the generic accessor's one `O(log s)` installed
/// section lookup (`s` is the number of installed sections) and does not
/// allocate or lock after process resolution. Resolve it once at the outer
/// batch boundary and pass the value into the partition loop.
///
/// # Panics
///
/// Panics with [`gf2_core::tuning::ActiveSectionInvariant`] only if installed
/// erased storage violates the typed section invariant. Malformed profile
/// input is rejected before installation.
#[must_use]
#[track_caller]
pub fn active() -> ActiveSection<'static, CodingTuning> {
    active_section::<CodingTuning>()
}

#[cfg(feature = "tuning-profile")]
const CODING_HARNESS_SCHEMA: &str = "coding-tuning-calibration-v1";

/// Format-2 owner codec for [`CodingTuning`].
#[cfg(feature = "tuning-profile")]
#[derive(Debug)]
pub struct CodingTuningCodec;

#[cfg(feature = "tuning-profile")]
impl CodingTuningCodec {
    /// Measurement-behavior token accepted for calibrated coding sections,
    /// the token the coding producer in `experiments/tuning-calibration` uses.
    pub const HARNESS_SCHEMA: &'static str = CODING_HARNESS_SCHEMA;
}

#[cfg(feature = "tuning-profile")]
impl gf2_core::tuning::SectionCodec<CodingTuning> for CodingTuningCodec {
    const SCHEMA_VERSION: u32 = 1;

    fn validate_measurement(
        value: &gf2_core::tuning::MeasurementProvenance,
    ) -> Result<(), SectionError> {
        match value {
            gf2_core::tuning::MeasurementProvenance::Inherited => Ok(()),
            gf2_core::tuning::MeasurementProvenance::Calibrated { harness_schema, .. }
                if harness_schema.as_str() == CODING_HARNESS_SCHEMA =>
            {
                Ok(())
            }
            gf2_core::tuning::MeasurementProvenance::Calibrated { harness_schema, .. } => Err(
                SectionError::unsupported_harness_found(harness_schema, CODING_HARNESS_SCHEMA),
            ),
        }
    }

    fn decode_body(body: gf2_core::tuning::CanonicalValue) -> Result<CodingTuning, SectionError> {
        let selectors: JsonCodingSelectors = body.deserialize()?;
        let (encode_present, encode) = family_or_default(selectors.encode, "encode")?;
        let (decode_present, decode) = family_or_default(selectors.decode, "decode")?;
        let (redundancy_present, table_remainder_min_redundancy) = selector_or(
            encode.table_remainder_min_redundancy,
            TABLE_REMAINDER_MIN_REDUNDANCY,
            "table_remainder_min_redundancy",
        )?;
        let (batch_present, table_remainder_min_batch) = selector_or(
            encode.table_remainder_min_batch,
            TABLE_REMAINDER_MIN_BATCH,
            "table_remainder_min_batch",
        )?;
        let (bitslice_present, bitslice_interleaved_min_batch) = selector_or(
            encode.bitslice_interleaved_min_batch,
            BITSLICE_INTERLEAVED_MIN_BATCH,
            "bitslice_interleaved_min_batch",
        )?;
        let (fold_present, clmul_fold_min_batch) = selector_or(
            encode.clmul_fold_min_batch,
            CLMUL_FOLD_MIN_BATCH,
            "clmul_fold_min_batch",
        )?;
        let (lane_frames_present, lane_min_frames) =
            selector_or(decode.lane_min_frames, LANE_MIN_FRAMES, "lane_min_frames")?;
        let (lane_edges_present, lane_max_edges) =
            selector_or(decode.lane_max_edges, LANE_MAX_EDGES, "lane_max_edges")?;
        let (workers_present, lane_max_workers) = selector_or(
            decode.lane_max_workers,
            LANE_MAX_WORKERS.get(),
            "lane_max_workers",
        )?;
        let (granules_present, granules_per_task) = selector_or(
            decode.granules_per_task,
            GRANULES_PER_TASK.get(),
            "granules_per_task",
        )?;
        Ok(CodingTuning {
            selectors: CodingSelectors {
                encode: EncodeSelectors::try_new(
                    table_remainder_min_redundancy,
                    table_remainder_min_batch,
                    bitslice_interleaved_min_batch,
                    clmul_fold_min_batch,
                )?,
                decode: DecodeSelectors::try_new(
                    lane_min_frames,
                    lane_max_edges,
                    lane_max_workers,
                    granules_per_task,
                )?,
            },
            presence: CodingPresence {
                encode: encode_present,
                table_remainder_min_redundancy: redundancy_present,
                table_remainder_min_batch: batch_present,
                bitslice_interleaved_min_batch: bitslice_present,
                clmul_fold_min_batch: fold_present,
                decode: decode_present,
                lane_min_frames: lane_frames_present,
                lane_max_edges: lane_edges_present,
                lane_max_workers: workers_present,
                granules_per_task: granules_present,
            },
        })
    }

    fn encode_body(
        section: &CodingTuning,
    ) -> Result<gf2_core::tuning::CanonicalValue, SectionError> {
        use std::collections::BTreeMap;

        let mut selectors = BTreeMap::<&str, gf2_core::tuning::CanonicalValue>::new();
        if section.presence.encode {
            let family = section.encode();
            let mut encode = BTreeMap::new();
            if section.presence.table_remainder_min_redundancy {
                encode.insert(
                    "table_remainder_min_redundancy",
                    family.table_remainder_min_redundancy(),
                );
            }
            if section.presence.table_remainder_min_batch {
                encode.insert(
                    "table_remainder_min_batch",
                    family.table_remainder_min_batch(),
                );
            }
            if section.presence.bitslice_interleaved_min_batch {
                encode.insert(
                    "bitslice_interleaved_min_batch",
                    family.bitslice_interleaved_min_batch(),
                );
            }
            if section.presence.clmul_fold_min_batch {
                encode.insert("clmul_fold_min_batch", family.clmul_fold_min_batch());
            }
            selectors.insert(
                "encode",
                gf2_core::tuning::CanonicalValue::serialize(&encode)?,
            );
        }
        if section.presence.decode {
            let family = section.decode();
            let mut decode = BTreeMap::new();
            if section.presence.lane_min_frames {
                decode.insert("lane_min_frames", family.lane_min_frames());
            }
            if section.presence.lane_max_edges {
                decode.insert("lane_max_edges", family.lane_max_edges());
            }
            if section.presence.lane_max_workers {
                decode.insert("lane_max_workers", family.lane_max_workers().get());
            }
            if section.presence.granules_per_task {
                decode.insert("granules_per_task", family.granules_per_task().get());
            }
            selectors.insert(
                "decode",
                gf2_core::tuning::CanonicalValue::serialize(&decode)?,
            );
        }
        gf2_core::tuning::CanonicalValue::serialize(&selectors)
    }
}

#[cfg(feature = "tuning-profile")]
#[derive(Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct JsonCodingSelectors {
    #[serde(default)]
    encode: Present<JsonEncode>,
    #[serde(default)]
    decode: Present<JsonDecode>,
}

#[cfg(feature = "tuning-profile")]
#[derive(Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct JsonEncode {
    #[serde(default)]
    table_remainder_min_redundancy: Present<usize>,
    #[serde(default)]
    table_remainder_min_batch: Present<usize>,
    #[serde(default)]
    bitslice_interleaved_min_batch: Present<usize>,
    #[serde(default)]
    clmul_fold_min_batch: Present<usize>,
}

#[cfg(feature = "tuning-profile")]
#[derive(Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct JsonDecode {
    #[serde(default)]
    lane_min_frames: Present<usize>,
    #[serde(default)]
    lane_max_edges: Present<usize>,
    #[serde(default)]
    lane_max_workers: Present<usize>,
    #[serde(default)]
    granules_per_task: Present<usize>,
}

/// Returns whether `family` is present and its fields, all missing for an
/// absent family.
#[cfg(feature = "tuning-profile")]
fn family_or_default<T: Default>(
    family: Present<T>,
    name: &str,
) -> Result<(bool, T), SectionError> {
    match family {
        Present::Missing => Ok((false, T::default())),
        Present::Value(Some(family)) => Ok((true, family)),
        Present::Value(None) => Err(SectionError::InvalidBody(format!("null {name} family"))),
    }
}

/// Returns whether `selector` is present and its value, `conservative` for an
/// absent selector.
#[cfg(feature = "tuning-profile")]
fn selector_or<T>(
    selector: Present<T>,
    conservative: T,
    name: &str,
) -> Result<(bool, T), SectionError> {
    match selector {
        Present::Missing => Ok((false, conservative)),
        Present::Value(Some(value)) => Ok((true, value)),
        Present::Value(None) => Err(SectionError::InvalidBody(format!("null {name} selector"))),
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
impl<'de, T> serde::Deserialize<'de> for Present<T>
where
    T: serde::Deserialize<'de>,
{
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        Option::<T>::deserialize(deserializer).map(Self::Value)
    }
}

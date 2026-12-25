//! Ordered-statistics decoding: [`MostReliableBasis`] and [`reprocess`] turn a
//! canonical reliability order plus an ordered GF(2) elimination into a
//! bounded, soft-ranked search over Hamming-weight patterns, and an
//! [`OsdSemantics`] adapter defines what a candidate means.

mod bp_osd;
mod engine;
mod generator;
mod patterns;
mod syndrome;

pub use bp_osd::{BpOsdDecodeError, BpOsdDecoder, BpOsdResult, BpOsdStage, BpOsdTermination};
pub use engine::{
    reprocess, ColumnPreference, MostReliableBasis, OsdCandidate, OsdComplexityMetric,
    OsdComplexityPolicy, OsdEngineError, OsdOutcome, OsdSegmentWork, OsdSemantics, OsdWork,
    ReprocessedColumns,
};
pub use generator::{GeneratorMatrixOsdDecoder, GeneratorMatrixOsdResult};
pub use patterns::{
    checked_candidate_bound, OsdConfig, OsdTermination, PatternControl, PatternEnumerationError,
    PatternEnumerationReport, PatternEnumerator, PatternSegment, PatternSegmentReport,
    PatternSegmentation,
};
pub use syndrome::{SyndromeOsdCorrector, SyndromeOsdError, SyndromeOsdResult};

//! `gf2-sim`: CPU and GPU FEC simulation pipeline. A [`Pipeline`] of [`Stage`]s
//! composes the codes, modems and channels of `gf2-coding` into a parallel,
//! seeded simulation. The typestate [`presets`]
//! ([`Pipeline::dvb_t2`], [`Pipeline::nr_5g`]) build the standard chains with
//! the builder order checked at compile time; [`graph::Chain`] wires an
//! arbitrary DAG of [`Stage`]s. [`Pipeline::run`] drives DVB-T2 and 5G NR
//! BICM SNR sweeps, and [`TopologyExecutor::run`] drives
//! one batch through any built pipeline. [`run_snr_point`] runs a
//! caller-written frame closure over one SNR point until a [`StopRule`] is
//! met.
//!
//! # Examples
//!
//! ```no_run
//! use gf2_sim::Pipeline;
//! use gf2_sim::presets::{dvb_t2::Modcod, Channel};
//! use gf2_coding::CodeRate;
//! use gf2_coding::ldpc::dvb_t2::bit_interleaver::DvbT2Modulation;
//!
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let pipeline = Pipeline::dvb_t2()
//!     .modcod(Modcod::normal(CodeRate::Rate1_2, DvbT2Modulation::Qam16))
//!     .channel(Channel::awgn(gf2_sim::EsN0Db(6.0)))
//!     .es_n0_points_db([gf2_sim::EsN0Db(6.0), gf2_sim::EsN0Db(6.5)])
//!     .target_errors(4)
//!     .max_frames(24)
//!     .seed(0xDE16_0FC5)
//!     .build()?;
//! let results = pipeline.run()?;
//! println!("FER = {}", results.per_point[0].fer);
//! # Ok(())
//! # }
//! ```
//!
//! # Determinism
//!
//! At a fixed seed the columns `fer`, `frames`, `errors` and `mean_iters` are
//! byte-identical across CPU worker counts (`tests/pipeline_run_cpu.rs`), and
//! a run resumed from a checkpoint equals an uninterrupted one
//! (`tests/checkpoint_compat.rs`, `tests/hybrid_resume.rs`). The CPU and
//! CPU+GPU paths have byte-identical `fer`, `frames` and `errors`
//! (`tests/hybrid_scheduler.rs`, `tests/stage_driven_byte_identity.rs`).

pub mod batch;
pub mod channels;
pub mod checkpoint;
pub mod config;
pub mod error;
pub mod executor;
pub mod frame_sim;
pub mod gpu;
pub mod graph;
pub mod observability;
pub mod parallel;
pub mod pipeline;
pub mod presets;
pub mod snr_checkpoint;
pub mod stage;
pub mod stages;

/// Deterministic generators for tests and benches.
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;

#[doc(inline)]
pub use batch::{BitPackedBatch, HardDecisionBatch, LlrBatch, SymbolBatch};
#[doc(inline)]
pub use checkpoint::{ConfigHash, HashAlgorithm};
#[doc(inline)]
pub use config::PipelineConfig;
#[doc(inline)]
pub use error::{BuildError, FatalError, RecoverableError, StageError};
#[doc(inline)]
pub use executor::{
    CheckpointedSweep, DagOutputs, RunPlan, Scheduler, SimulationResults, SnrPointResult,
    StreamInFlight, TopologyExecutor,
};
#[doc(inline)]
pub use frame_sim::DvbT2BicmFrameSim;
#[doc(inline)]
pub use graph::Chain;
#[doc(inline)]
pub use graph::{Edge, StageId};
#[doc(inline)]
pub use parallel::{
    frame_word_pos, map_indices_in_order, point_key, run_snr_point, run_snr_point_range,
    run_snr_point_stateless, worker_index_partition, ExtraCounters, FrameOutcome,
    SnrPointRangeOutcome, StopRule, WorkerCounters, WorkerCtx, FRAME_STRIDE,
};
#[doc(inline)]
pub use pipeline::{BatchHandle, Pipeline};
#[doc(inline)]
pub use snr_checkpoint::{
    config_hash, pipeline_config_hash, pipeline_link, run_snr_point_checkpointed,
    run_sweep_checkpointed, CheckpointReader, CheckpointV5, CheckpointWriter, CheckpointedRun,
    SweepError, SweepRun, WorkerState,
};
#[doc(inline)]
pub use stage::{
    erase, AnyScratch, AnyStage, BatchSize, ErasedStage, ExecutionClass, Stage, TypedBatch,
};

pub use gf2_coding::{EbN0Db, EsN0Db};
#[cfg(feature = "hip")]
pub use gf2_kernels_hip::host::DeviceId;

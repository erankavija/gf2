//! The [`Pipeline`] — a built, runnable graph of stages.

use gf2_coding::simulation::LinkIdentity;

use crate::config::PipelineConfig;
use crate::error::StageError;
use crate::executor::{CheckpointedSweep, RunPlan, Scheduler, SimulationResults};
use crate::graph::Edge;
use crate::snr_checkpoint::SweepError;
use crate::stage::AnyStage;

/// A built, runnable pipeline.
///
/// Owns a heterogeneous list of type-erased stages ([`AnyStage`]), the edges
/// connecting them and the run configuration.
pub struct Pipeline {
    /// The type-erased stages, in topological order.
    stages: Vec<Box<dyn AnyStage>>,
    /// The directed edges connecting the stages.
    edges: Vec<Edge>,
    /// The run configuration.
    config: PipelineConfig,
    /// How to run this pipeline (set by a preset builder). `None` for a chain
    /// built directly via the graph API with no run plan attached — such a
    /// pipeline is inspectable (`stages()` / `edges()`) but not [`run`](Pipeline::run)nable.
    run_plan: Option<RunPlan>,
    /// The link stated through the graph API. A run plan describes its own.
    link: Option<LinkIdentity>,
}

impl std::fmt::Debug for Pipeline {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pipeline")
            .field("stages", &self.stages.len())
            .field("edges", &self.edges)
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl Pipeline {
    /// Assembles a pipeline from parts that
    /// [`Chain::build`](crate::graph::Chain::build) has validated and
    /// topologically ordered.
    pub(crate) fn from_parts(
        stages: Vec<Box<dyn AnyStage>>,
        edges: Vec<Edge>,
        config: PipelineConfig,
        link: Option<LinkIdentity>,
    ) -> Self {
        Self {
            stages,
            edges,
            config,
            run_plan: None,
            link,
        }
    }

    /// Attaches a [`RunPlan`] so this pipeline becomes [`run`](Pipeline::run)nable.
    pub(crate) fn set_run_plan(&mut self, plan: RunPlan) {
        self.run_plan = Some(plan);
    }

    /// The pipeline's [`RunPlan`], if a preset attached one.
    pub(crate) fn run_plan(&self) -> Option<RunPlan> {
        self.run_plan
    }

    /// The link given to [`Chain::with_link`](crate::graph::Chain::with_link).
    pub(crate) fn link(&self) -> Option<&LinkIdentity> {
        self.link.as_ref()
    }

    /// Returns the number of stages in this pipeline.
    pub fn stage_count(&self) -> usize {
        self.stages.len()
    }

    /// Returns the type-erased stages in topological order.
    pub fn stages(&self) -> &[Box<dyn AnyStage>] {
        &self.stages
    }

    /// Returns the edges connecting the stages.
    ///
    /// The `from` and `to` fields of each [`Edge`] are **positions in
    /// [`stages()`](Pipeline::stages)**, not the original insertion-order
    /// [`StageId`](crate::graph::StageId)s. `pipeline.stages()[edge.from.0]` is the producer stage
    /// and `pipeline.stages()[edge.to.0]` is the consumer stage.
    pub fn edges(&self) -> &[Edge] {
        &self.edges
    }

    /// Returns the run configuration.
    pub fn config(&self) -> &PipelineConfig {
        &self.config
    }

    /// Runs the pipeline over the SNR sweep of its [`PipelineConfig`].
    ///
    /// The hybrid CPU+GPU path runs when `gpu_enabled` is set and the `hip`
    /// feature provides a usable device; otherwise the CPU within-SNR
    /// frame-parallel path runs.
    ///
    /// Each point runs up to the frame cap. For a nonzero frame-error target,
    /// the runner checks the target after each chunk of frames. The chunk size
    /// is the configured heartbeat interval, or the target count when the
    /// heartbeat is disabled.
    ///
    /// # Errors
    ///
    /// Returns a [`StageError`] if a GPU stage faults fatally,
    /// [`BuildError::WorkerPool`](crate::BuildError::WorkerPool) (wrapped
    /// fatal) if a worker thread cannot be started, or
    /// [`BuildError::MissingRunPlan`](crate::BuildError::MissingRunPlan)
    /// (wrapped fatal) if the pipeline carries no [`RunPlan`] (built via the
    /// graph API without a preset).
    pub fn run(&self) -> Result<SimulationResults, StageError> {
        let scheduler = Scheduler::from_pipeline(self)?;
        scheduler.run(self)
    }

    /// Runs the SNR sweep of a preset with checkpointing and resume.
    ///
    /// A pipeline of own stages runs through
    /// [`run_sweep_checkpointed`](crate::snr_checkpoint::run_sweep_checkpointed)
    /// with its [`pipeline_link`](crate::snr_checkpoint::pipeline_link).
    ///
    /// The error target is checked at the same frame boundaries as in
    /// [`run`](Self::run).
    ///
    /// Every SNR point checkpoints to `config.checkpoint_dir` at the
    /// `heartbeat_every_frames` cadence, at the SNR boundary, and when
    /// [`PipelineConfig::interrupt`](crate::PipelineConfig::interrupt) is set. With GPU offload and no error target, heartbeats round up to
    /// whole per-worker batches. On the hybrid CPU+GPU path the in-flight GPU batches
    /// are drained per stream
    /// ([`Scheduler::drain_for_checkpoint`](crate::Scheduler::drain_for_checkpoint))
    /// before every flush. With `resume`, existing checkpoints in
    /// `config.checkpoint_dir` are loaded: completed points contribute their
    /// saved counters and a partial point continues. A checkpoint written
    /// under another link or [`Scheduler::checkpoint_hash`] fails before counters
    /// are used. Recoverable GPU dispatch errors retry the same batch through
    /// its CPU fallback. Strict GPU mode promotes OOM to a fatal error.
    ///
    /// # Errors
    ///
    /// A [`SweepError`]: `Load` for an invalid/mismatched checkpoint, `Io` for
    /// a failed checkpoint write, `Stage` for a GPU fault, a failed drain, a
    /// refused worker thread, a missing `checkpoint_dir`, or a missing [`RunPlan`]
    /// ([`BuildError::MissingRunPlan`](crate::BuildError::MissingRunPlan)).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use std::num::NonZeroUsize;
    /// use gf2_sim::Pipeline;
    /// use gf2_sim::presets::{dvb_t2::Modcod, Channel};
    /// use gf2_coding::CodeRate;
    /// use gf2_coding::ldpc::dvb_t2::bit_interleaver::DvbT2Modulation;
    /// use gf2_coding::ldpc::{DecoderAlgorithm, DecoderConfig};
    /// use gf2_coding::modem::DemapMethod;
    ///
    /// let mut pipeline = Pipeline::dvb_t2()
    ///     .modcod(Modcod::Normal { rate: CodeRate::Rate1_2, modulation: DvbT2Modulation::Qam16 })
    ///     .decoder(DecoderConfig::new(DecoderAlgorithm::SumProduct, true))
    ///     .demap(DemapMethod::MaxLog)
    ///     .channel(Channel::awgn(gf2_sim::EsN0Db(6.0)))
    ///     .parallelism(NonZeroUsize::new(8).unwrap())
    ///     .checkpoint_dir(Some("/tmp/ck".into()))
    ///     .es_n0_points_db([gf2_sim::EsN0Db(6.0), gf2_sim::EsN0Db(6.5)])
    ///     .target_errors(0)
    ///     .max_frames(200)
    ///     .with_gpu(true)
    ///     .build()
    ///     .unwrap();
    /// pipeline.config_mut().heartbeat_every_frames = 64;
    /// let interrupt = std::sync::Arc::clone(&pipeline.config().interrupt);
    /// ctrlc::set_handler(move || interrupt.store(true, std::sync::atomic::Ordering::SeqCst))
    ///     .unwrap();
    /// let sweep = pipeline.run_checkpointed(false).unwrap();
    /// if sweep.interrupted {
    ///     // SIGINT flushed a resumable checkpoint; continue later with:
    ///     // pipeline.run_checkpointed(true)
    /// }
    /// ```
    pub fn run_checkpointed(&self, resume: bool) -> Result<CheckpointedSweep, SweepError> {
        let scheduler =
            Scheduler::from_pipeline(self).map_err(|error| SweepError::Stage(error.into()))?;
        scheduler.run_sweep_checkpointed(self, resume, &|_, _| {})
    }

    /// Mutable access to the run configuration, including checkpoint cadence
    /// and tracing output.
    pub fn config_mut(&mut self) -> &mut PipelineConfig {
        &mut self.config
    }
}

/// Identifies one batch of a run by batch id and SNR-point index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BatchHandle {
    /// The unique batch identifier.
    batch_id: u64,
    /// The SNR-point index this batch belongs to.
    snr_idx: u32,
}

impl BatchHandle {
    /// Constructs a handle for the given batch and SNR-point index.
    #[must_use]
    pub fn new(batch_id: u64, snr_idx: u32) -> Self {
        Self { batch_id, snr_idx }
    }

    /// Returns the unique batch identifier.
    pub fn batch_id(&self) -> u64 {
        self.batch_id
    }

    /// Returns the SNR-point index this batch belongs to.
    pub fn snr_idx(&self) -> u32 {
        self.snr_idx
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_batch_handle_accessors_are_read_only() {
        let h = BatchHandle::new(7, 3);
        assert_eq!(h.batch_id(), 7);
        assert_eq!(h.snr_idx(), 3);
    }

    fn empty_sweep_pipeline() -> crate::Pipeline {
        use gf2_coding::ldpc::dvb_t2::bit_interleaver::DvbT2Modulation;
        use gf2_coding::ldpc::{DecoderAlgorithm, DecoderConfig};
        use gf2_coding::modem::DemapMethod;
        use gf2_coding::CodeRate;
        let mut p = crate::Pipeline::dvb_t2()
            .modcod(crate::presets::dvb_t2::Modcod::Normal {
                rate: CodeRate::Rate1_2,
                modulation: DvbT2Modulation::Qam16,
            })
            .decoder(DecoderConfig::new(DecoderAlgorithm::SumProduct, true))
            .demap(DemapMethod::ExactLogMap)
            .channel(crate::presets::Channel::awgn(crate::EsN0Db(9.0)))
            .seed(42)
            .build()
            .expect("DVB-T2 r1/2 16-QAM builds");
        p.config_mut().es_n0_points_db = vec![];
        p
    }

    #[test]
    fn empty_sweep_returns_no_points() {
        let result = empty_sweep_pipeline()
            .run()
            .expect("empty sweep must succeed");
        assert!(result.per_point.is_empty());
    }
}

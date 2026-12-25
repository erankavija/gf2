//! The hybrid CPU/GPU pipeline scheduler behind
//! [`Pipeline::run`](crate::Pipeline::run). Each rayon worker owns a strided
//! partition of the SNR point's global frames (worker `w` of `W` takes
//! `w, w+W, w+2W, …`) and one HIP stream: it enqueues the GPU LDPC decode of
//! batch `N` on that stream, prepares batch `N+1` on the CPU meanwhile, awaits
//! completion per-stream (never via device-wide sync), then runs the BCH
//! decode-tail and information-bit error count on the CPU.
//!
//! # Determinism
//!
//! Global frame `g` of a point draws from the stream of
//! [`point_key`](crate::parallel::point_key) at
//! [`frame_word_pos`](crate::parallel::frame_word_pos)`(g)`, so its outcome is
//! independent of the other points of the sweep and of which physical worker,
//! or how many, processed it, and the hybrid path is run-to-run
//! byte-identical at a fixed seed. Per-worker counters are reduced in
//! `worker_idx` order via
//! [`WorkerCounters::reduce_in_worker_order`](crate::WorkerCounters::reduce_in_worker_order).

use crate::EsN0Db;
use std::num::NonZeroUsize;
use std::ops::Range;

use gf2_coding::ldpc::dvb_t2::bit_interleaver::DvbT2Modulation;
use gf2_coding::ldpc::DecoderConfig;
use gf2_coding::modem::DemapMethod;
use gf2_coding::CodeRate;

use crate::config::PipelineConfig;
use crate::error::{BuildError, StageError};
use crate::executor::results::{SimulationResults, SnrPointResult};
use crate::frame_sim::DvbT2BicmFrameSim;
use crate::parallel::{run_snr_point_range, try_run_snr_point_range, WorkerCounters};
use crate::pipeline::Pipeline;
use crate::snr_checkpoint::CheckpointedRun;

/// Preset parameters used by the scheduler to run each SNR point of a sweep.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RunPlan {
    /// A 5G NR LDPC BICM-AWGN run over the preset topology.
    Nr5g(crate::presets::nr_5g::Nr5gRunPlan),
    /// A DVB-T2 BICM-AWGN run over the Normal FECFRAME.
    Dvbt2 {
        /// The LDPC code rate.
        rate: CodeRate,
        /// The QAM modulation order.
        modulation: DvbT2Modulation,
        /// The LDPC belief-propagation decoder configuration.
        decoder: DecoderConfig,
        /// The soft-demap method.
        demap: DemapMethod,
    },
}

/// The hybrid CPU/GPU scheduler: a rayon worker pool paired (under `hip`) with a
/// HIP stream pool.
///
/// Built from a [`Pipeline`]'s [`PipelineConfig`](crate::PipelineConfig). The
/// `rayon_pool` fans frames across `parallelism` workers; under the `hip`
/// feature with `gpu_enabled` set, `hip_pool` hands each worker a distinct
/// stream (`worker_idx % n_streams`) for its LDPC decode.
pub struct Scheduler {
    rayon_pool: rayon::ThreadPool,
    #[cfg(feature = "hip")]
    hip_pool: Option<gf2_kernels_hip::host::HipStreamPool>,
    /// Whether the GPU path is active (honoured only under `hip`; a warn-and-
    /// degrade no-op otherwise — hence read only on the `hip` build).
    #[cfg_attr(not(feature = "hip"), allow(dead_code))]
    gpu_enabled: bool,
    parallelism: NonZeroUsize,
    seed: u64,
}

impl std::fmt::Debug for Scheduler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Scheduler")
            .field("parallelism", &self.parallelism)
            .field("seed", &self.seed)
            .field("gpu_enabled", &self.gpu_enabled)
            .finish_non_exhaustive()
    }
}

impl Scheduler {
    /// Builds a scheduler for `parallelism` workers.
    ///
    /// Under the `hip` feature with `gpu_enabled`, a `HipStreamPool` (from
    /// `gf2-kernels-hip`) of `parallelism` streams on device 0 is created so
    /// worker `i` owns stream `i % parallelism`. If the pool cannot be built (no
    /// device / unsupported arch), the scheduler logs a `tracing::warn!` and
    /// degrades to the CPU path. Without the `hip` feature a `gpu_enabled`
    /// request logs a `tracing::warn!` and runs the CPU-only path.
    ///
    /// # Errors
    ///
    /// Returns [`BuildError::WorkerPool`] if the operating system refuses a
    /// worker thread.
    pub fn new(
        parallelism: NonZeroUsize,
        gpu_enabled: bool,
        seed: u64,
    ) -> Result<Self, BuildError> {
        let rayon_pool = rayon::ThreadPoolBuilder::new()
            .num_threads(parallelism.get())
            .thread_name(|i| format!("gf2-sim-sched-{i}"))
            .build()
            .map_err(|source| BuildError::WorkerPool {
                threads: parallelism.get(),
                source,
            })?;

        #[cfg(feature = "hip")]
        let hip_pool = if gpu_enabled {
            match gf2_kernels_hip::host::HipStreamPool::new(
                gf2_core::compute::DeviceId::default(),
                parallelism.get(),
            ) {
                Ok(pool) => Some(pool),
                Err(e) => {
                    tracing::warn!(
                        error = ?e,
                        "HIP stream pool unavailable; hybrid scheduler degrading to CPU-only path"
                    );
                    None
                }
            }
        } else {
            None
        };

        #[cfg(not(feature = "hip"))]
        if gpu_enabled {
            tracing::warn!(
                "with_gpu(true) set but the crate was built without the `hip` feature; \
                 running the CPU-only path"
            );
        }

        Ok(Self {
            rayon_pool,
            #[cfg(feature = "hip")]
            hip_pool,
            gpu_enabled,
            parallelism,
            seed,
        })
    }

    /// Builds a scheduler from a [`Pipeline`]'s config.
    ///
    /// # Errors
    ///
    /// As [`new`](Self::new).
    pub fn from_pipeline(pipeline: &Pipeline) -> Result<Self, BuildError> {
        let cfg = pipeline.config();
        Self::new(cfg.parallelism, cfg.gpu_enabled, cfg.seed)
    }

    /// Whether this scheduler will actually dispatch GPU work (true only when
    /// `gpu_enabled` **and** a HIP stream pool was successfully built).
    #[must_use]
    pub fn gpu_active(&self) -> bool {
        #[cfg(feature = "hip")]
        {
            self.gpu_enabled && self.hip_pool.is_some()
        }
        #[cfg(not(feature = "hip"))]
        {
            false
        }
    }

    /// The scheduler's rayon worker pool; the topology executor dispatches its
    /// waves and sweep workers inside it.
    pub(crate) fn rayon_pool(&self) -> &rayon::ThreadPool {
        &self.rayon_pool
    }

    pub(crate) fn parallelism(&self) -> NonZeroUsize {
        self.parallelism
    }

    pub(crate) fn seed(&self) -> u64 {
        self.seed
    }

    /// The HIP stream worker `worker_idx` deterministically owns, with its id
    /// (`worker_idx % n_streams`), or `None` when no GPU pool is active.
    ///
    /// The topology executor routes a `GpuOnly`
    /// stage's launches onto this stream. Selection is by fixed index
    /// (`HipStreamPool::get`), never `acquire()` — the pool's round-robin
    /// cursor advances in call order, which is scheduler-dependent under a
    /// parallel iterator and would desynchronise the recorded `stream_id` from
    /// the stream actually used.
    #[cfg(feature = "hip")]
    pub(crate) fn worker_stream(
        &self,
        worker_idx: usize,
    ) -> Option<(usize, &gf2_kernels_hip::host::HipStream)> {
        if !self.gpu_enabled {
            return None;
        }
        let pool = self.hip_pool.as_ref()?;
        let stream_id = worker_idx % pool.len();
        Some((stream_id, pool.get(stream_id)))
    }

    /// Runs `pipeline` over its configured SNR sweep, driving the stages through
    /// the worker pool with double-buffered async CPU/GPU overlap.
    ///
    /// The whole sweep is processed; its extent comes from the pipeline's
    /// [`PipelineConfig`](crate::PipelineConfig) (`es_n0_points_db`,
    /// `target_errors`, `max_frames`, `seed`, `parallelism`, `gpu_enabled`,
    /// `strict_gpu`).
    ///
    /// GPU stage errors are handled via
    /// [`dispatch_with_fallback`](crate::executor::failure::dispatch_with_fallback):
    /// a recoverable OOM substitutes the `CpuLdpcBp` fallback
    /// (with a `tracing::warn!`), unless `strict_gpu` is set (promotion to
    /// [`FatalError::OutOfMemory`](crate::FatalError::OutOfMemory)). Fatal
    /// errors write a JSON diagnostic dump to the configured
    /// `diagnostic_dump_dir` and propagate.
    ///
    /// # Errors
    ///
    /// Returns a [`StageError`] if a GPU stage faults fatally, or
    /// [`BuildError::MissingRunPlan`](crate::BuildError::MissingRunPlan)
    /// (wrapped fatal) for a pipeline without a run plan.
    ///
    /// # Complexity
    ///
    /// `O(sum over points of max_frames)` frame kernels across `parallelism`
    /// workers.
    pub fn run(&self, pipeline: &Pipeline) -> Result<SimulationResults, StageError> {
        let plan = pipeline.run_plan().ok_or_else(|| {
            StageError::Fatal(crate::error::FatalError::BuildError(
                crate::error::BuildError::MissingRunPlan,
            ))
        })?;
        let cfg = pipeline.config();
        let strict_gpu = cfg.strict_gpu;
        let dump_dir = cfg
            .diagnostic_dump_dir
            .clone()
            .unwrap_or_else(crate::executor::failure::default_dump_dir);
        let inject_oom_modulus = cfg.inject_gpu_oom_modulus;

        let mut per_point = Vec::with_capacity(cfg.es_n0_points_db.len());
        for (snr_idx, &es_n0_db) in cfg.es_n0_points_db.iter().enumerate() {
            let counters = self.run_one_point(
                pipeline,
                plan,
                snr_idx,
                es_n0_db,
                strict_gpu,
                &dump_dir,
                inject_oom_modulus,
            )?;
            per_point.push(SnrPointResult::from_counters(es_n0_db, counters));
        }

        Ok(SimulationResults { per_point })
    }

    /// Runs one SNR point, returning its aggregate [`WorkerCounters`].
    ///
    /// With an active GPU and a `GpuOnly` LDPC BP decode stage in `pipeline`'s
    /// stage list the point runs on the hybrid CPU∥GPU driver; otherwise on
    /// the CPU dispatch [`run_snr_point`].
    #[allow(clippy::too_many_arguments)]
    fn run_one_point(
        &self,
        pipeline: &Pipeline,
        plan: RunPlan,
        snr_idx: usize,
        es_n0_db: EsN0Db,
        strict_gpu: bool,
        dump_dir: &std::path::Path,
        inject_oom_modulus: Option<std::num::NonZeroU64>,
    ) -> Result<WorkerCounters, StageError> {
        let config = pipeline.config();
        let (rate, modulation, decoder, demap) = match plan {
            RunPlan::Dvbt2 {
                rate,
                modulation,
                decoder,
                demap,
            } => (rate, modulation, decoder, demap),
            RunPlan::Nr5g(plan) => {
                let point = super::topology::NrPoint::new(plan, pipeline, es_n0_db)?;
                return self.rayon_pool.install(|| {
                    run_uncheckpointed_point(config, |frames| {
                        try_run_snr_point_range(
                            config.seed,
                            es_n0_db.into(),
                            frames,
                            config.parallelism,
                            || point.worker_scratch(),
                            |g, ctx, scratch| point.frame(self, snr_idx, g, ctx, scratch),
                        )
                        .map(|out| out.counters)
                    })
                });
            }
        };
        let template = DvbT2BicmFrameSim::new(rate, modulation, es_n0_db, decoder, demap)?;

        #[cfg(feature = "hip")]
        if self.gpu_active() {
            // The hybrid loop's GPU stage comes FROM the pipeline (the preset
            // placed it there), never from a
            // template reconstruction.
            if let Some(gpu_stage) = hybrid::find_gpu_ldpc_stage(pipeline) {
                return run_uncheckpointed_point(config, |frames| {
                    self.run_point_hybrid(
                        &template,
                        gpu_stage,
                        snr_idx,
                        frames,
                        strict_gpu,
                        dump_dir,
                        inject_oom_modulus,
                    )
                });
            }
            // gpu_enabled but the stage list carries no GpuOnly stage (e.g. a
            // graph-API chain without the preset's GPU placement): every stage
            // is CpuOnly, so the SSOT CPU dispatch below IS the routing outcome.
        }
        #[cfg(not(feature = "hip"))]
        let _ = pipeline; // no device backend: every stage routes CpuOnly
                          // strict_gpu, dump_dir, and inject_oom_modulus only
                          // apply on the GPU path.
        let _ = (strict_gpu, dump_dir, inject_oom_modulus);

        // CpuOnly routing outcome: the within-SNR frame-parallel dispatch,
        // running inside this scheduler's rayon pool so the worker
        // count is honoured.
        self.rayon_pool.install(|| {
            run_uncheckpointed_point(config, |frames| {
                Ok(run_snr_point_range(
                    self.seed,
                    es_n0_db.into(),
                    frames,
                    self.parallelism,
                    || template.clone(),
                    |_, ctx, sim| sim.simulate_frame(ctx),
                )
                .counters)
            })
        })
    }
}

fn run_uncheckpointed_point(
    config: &PipelineConfig,
    mut run_range: impl FnMut(Range<usize>) -> Result<WorkerCounters, StageError>,
) -> Result<WorkerCounters, StageError> {
    run_point_chunks(
        config,
        config.sweep_chunk_frames(),
        WorkerCounters::default(),
        &mut (),
        |frames, ()| run_range(frames),
        |_, (), _| Ok(()),
        || false,
    )
    .map(|run| run.counters)
}

pub(crate) fn point_chunk(frames_done: usize, chunk: usize, max_frames: usize) -> Range<usize> {
    let start = frames_done - frames_done % chunk;
    start..start.saturating_add(chunk).min(max_frames)
}

pub(crate) fn run_point_chunks<S: ?Sized, E>(
    config: &PipelineConfig,
    chunk: usize,
    mut total: WorkerCounters,
    state: &mut S,
    mut run_range: impl FnMut(Range<usize>, &mut S) -> Result<WorkerCounters, E>,
    mut on_chunk: impl FnMut(&WorkerCounters, &S, bool) -> Result<(), E>,
    mut is_interrupted: impl FnMut() -> bool,
) -> Result<CheckpointedRun, E> {
    let stop = config.stop_rule().capped(usize::MAX);
    let max_frames = usize::try_from(stop.max_frames).expect("the cap fits the host word size");
    let mut completed = total.frames >= stop.max_frames;
    while !completed && !is_interrupted() {
        let start = total.frames as usize;
        let end = point_chunk(start, chunk, max_frames).end;
        let counters = run_range(start..end, state)?;
        total = WorkerCounters::reduce_in_worker_order(&[total, counters]);
        // An interrupted GPU round can leave a partly processed chunk.
        completed = total.frames == end as u64 && stop.is_met(&total);
        on_chunk(&total, state, completed)?;
    }
    Ok(CheckpointedRun {
        counters: total,
        completed,
        interrupted: !completed,
    })
}

/// GPU-stage discovery, re-exported so the checkpointed hybrid runner
/// (`executor::drain`) shares this scheduler's routing.
#[cfg(feature = "hip")]
pub(crate) use hybrid::find_gpu_ldpc_stage;

#[cfg(feature = "hip")]
mod hybrid {
    use super::*;
    use crate::executor::hybrid_core::{
        run_hybrid_double_buffer, worker_prefix_len, HybridDecode, HybridRunCtx, LdpcWorkerState,
        BATCH_FRAMES,
    };
    use crate::stage::ExecutionClass;
    use gf2_kernels_hip::host::HipStream;
    use rayon::prelude::*;

    /// Routes `pipeline`'s stage list by [`ExecutionClass`] and
    /// returns the discovered `GpuOnly` LDPC BP decode stage, if any.
    ///
    /// The three routing arms:
    ///
    /// * [`CpuOnly`](ExecutionClass::CpuOnly) — runs on the rayon worker (the
    ///   SSOT frame kernel covers the whole CPU BICM chain), so it contributes
    ///   no GPU dispatch here.
    /// * [`GpuOnly`](ExecutionClass::GpuOnly) — enqueued on the worker's owned
    ///   HIP stream. The only `GpuOnly` stage the DVB-T2 preset places is the
    ///   LDPC BP decode, downcast back to its concrete type via
    ///   [`stage_as_any`](crate::stage::AnyStage::stage_as_any).
    /// * [`Hybrid`](ExecutionClass::Hybrid) — contributes no GPU dispatch
    ///   here; the DVB-T2 BICM chain has no `Hybrid`-class stage.
    pub(crate) fn find_gpu_ldpc_stage(
        pipeline: &Pipeline,
    ) -> Option<&crate::gpu::ldpc_bp::GpuLdpcBp> {
        pipeline
            .stages()
            .iter()
            .find_map(|stage| match stage.execution_class() {
                ExecutionClass::CpuOnly => None,
                ExecutionClass::GpuOnly => stage
                    .stage_as_any()
                    .and_then(|s| s.downcast_ref::<crate::gpu::ldpc_bp::GpuLdpcBp>()),
                ExecutionClass::Hybrid => None,
            })
    }

    impl Scheduler {
        /// The hybrid CPU+GPU per-SNR-point driver. Each worker owns one HIP
        /// stream and double-buffers CPU prep of batch `N+1` against the GPU
        /// LDPC decode of batch `N`.
        ///
        /// `gpu_stage` is the pipeline-discovered `GpuOnly` LDPC decode stage
        /// (from [`find_gpu_ldpc_stage`]); each worker builds its own device
        /// decoder + pinned staging from it (device buffers are per-worker,
        /// never shared).
        #[allow(clippy::too_many_arguments)]
        pub(super) fn run_point_hybrid(
            &self,
            template: &DvbT2BicmFrameSim,
            gpu_stage: &crate::gpu::ldpc_bp::GpuLdpcBp,
            snr_idx: usize,
            frames: Range<usize>,
            strict_gpu: bool,
            dump_dir: &std::path::Path,
            inject_oom_modulus: Option<std::num::NonZeroU64>,
        ) -> Result<WorkerCounters, StageError> {
            let pool = self
                .hip_pool
                .as_ref()
                .expect("gpu_active() implies a stream pool");
            let n_streams = pool.len();
            let num_workers = self.parallelism.get();
            let seed = self.seed;

            let per_worker: Vec<Result<WorkerCounters, StageError>> =
                self.rayon_pool.install(|| {
                    (0..num_workers)
                        .into_par_iter()
                        .map(|worker_idx| {
                            let stream_id = worker_idx % n_streams;
                            // Worker i owns stream i % n_streams, selected by
                            // deterministic index — `pool.acquire()` would hand
                            // out streams in racy call order under
                            // `into_par_iter`, desynchronising the recorded
                            // `stream_id` from the stream actually used.
                            let stream = pool.get(stream_id);
                            self.worker_partition_hybrid(
                                template,
                                gpu_stage,
                                stream,
                                worker_idx,
                                stream_id,
                                snr_idx,
                                frames.clone(),
                                seed,
                                strict_gpu,
                                dump_dir,
                                inject_oom_modulus,
                            )
                        })
                        .collect()
                });

            // Reduce in worker_idx (slice) order — the SSOT aggregation order.
            let mut counters = Vec::with_capacity(per_worker.len());
            for r in per_worker {
                counters.push(r?);
            }
            Ok(WorkerCounters::reduce_in_worker_order(&counters))
        }

        /// One worker's strided frame partition, double-buffered CPU/GPU.
        ///
        /// A thin wrapper over
        /// [`run_hybrid_double_buffer`](crate::executor::hybrid_core::run_hybrid_double_buffer):
        /// it computes the worker's strided partition and configures batch
        /// fallback.
        #[allow(clippy::too_many_arguments)]
        fn worker_partition_hybrid(
            &self,
            template: &DvbT2BicmFrameSim,
            gpu_stage: &crate::gpu::ldpc_bp::GpuLdpcBp,
            stream: &HipStream,
            worker_idx: usize,
            stream_id: usize,
            snr_idx: usize,
            frames: Range<usize>,
            seed: u64,
            strict_gpu: bool,
            dump_dir: &std::path::Path,
            inject_oom_modulus: Option<std::num::NonZeroU64>,
        ) -> Result<WorkerCounters, StageError> {
            let workers = self.parallelism.get();
            let start = worker_prefix_len(frames.start, worker_idx, workers);
            let end = worker_prefix_len(frames.end, worker_idx, workers);
            let my_frames: Vec<usize> = (start..end).map(|j| worker_idx + j * workers).collect();
            if my_frames.is_empty() {
                return Ok(WorkerCounters::default());
            }

            let run_ctx = HybridRunCtx {
                worker_idx,
                stream_id,
                snr_idx,
                seed,
            };
            let decode = HybridDecode {
                gpu_stage,
                policy: crate::executor::failure::FailurePolicy {
                    strict_gpu,
                    dump_dir,
                    inject_gpu_oom_modulus: inject_oom_modulus,
                },
                tally: None,
                interrupt: None,
            };

            // The uncheckpointed scheduler runs every batch (no SIGINT stop) and
            // does not observe per-frame (the checkpointed runner does both).
            let (counters, _frames_done) = run_hybrid_double_buffer(
                template,
                &mut LdpcWorkerState::new(BATCH_FRAMES),
                stream,
                &run_ctx,
                &my_frames,
                &decode,
                &|_g| {},
            )?;
            Ok(counters)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_scheduler_cpu_only_runs_without_gpu() {
        let sched = Scheduler::new(NonZeroUsize::new(2).unwrap(), false, 7).unwrap();
        assert!(!sched.gpu_active());
    }

    #[test]
    fn test_run_rejects_missing_run_plan() {
        let pipeline = crate::graph::Chain::new().build().expect("empty chain");
        let err = Scheduler::new(NonZeroUsize::new(1).unwrap(), false, 0)
            .unwrap()
            .run(&pipeline)
            .expect_err("no RunPlan must be an error");
        assert!(
            matches!(
                err,
                StageError::Fatal(crate::error::FatalError::BuildError(
                    crate::error::BuildError::MissingRunPlan
                ))
            ),
            "expected MissingRunPlan, got {err:?}"
        );
    }
}

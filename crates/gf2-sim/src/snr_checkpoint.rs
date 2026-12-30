//! SNR-point checkpoint payload and resumable sweep execution over the
//! persistence mechanism of [`crate::checkpoint`]:
//! [`run_snr_point_checkpointed`] and [`run_sweep_checkpointed`] dispatch
//! chunks through [`crate::parallel::run_snr_point_range`] and checkpoint at
//! heartbeats, completion and interrupt.

use crate::EsN0Db;
use std::num::{NonZeroU64, NonZeroUsize};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::checkpoint::{
    CheckpointLoadError, CheckpointPayload, CheckpointReader as GenericCheckpointReader,
    CheckpointWriter as GenericCheckpointWriter, ConfigHash, HashAlgorithm, WritePhase,
};
use gf2_coding::simulation::{IdentityPart, LinkIdentity, PointId};

use crate::config::PipelineConfig;
use crate::error::{BuildError, FatalError, StageError};
use crate::executor::{run_point_chunks, RunPlan};
use crate::parallel::{
    try_run_snr_point_range, FrameOutcome, WorkerCounters, WorkerCtx, STREAM_SCHEME,
};
use crate::pipeline::Pipeline;
use crate::presets::nr_5g::{Nr5gDecoderConfig, Nr5gRunPlan};

/// The schema version this module reads and writes. A loaded checkpoint with
/// any other value is rejected with [`BuildError::CheckpointFormatMismatch`].
pub const SCHEMA_VERSION: u32 = 5;

/// Per-worker resume state recorded in a [`CheckpointV5`], indexed by
/// `worker_idx`.
///
/// The CPU within-SNR path resumes from the global `frames_completed` and the
/// hybrid executor restores per-worker progress from `frames_in_worker`; both
/// key each frame's RNG position on the global frame index.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerState {
    /// Zero-based worker partition index.
    pub worker_idx: usize,
    /// Number of frames this worker has completed so far (its next frame index
    /// within the partition).
    pub frames_in_worker: u64,
}

/// The checkpoint payload of one SNR point.
///
/// Written to `<checkpoint_dir>/snr_<NNNN>.json` (zero-padded to 4 digits) by
/// [`CheckpointWriter`] and loaded by [`CheckpointReader`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CheckpointV5 {
    /// Schema version. Always [`SCHEMA_VERSION`] on write; the reader
    /// rejects any other value.
    pub schema_version: u32,
    /// Zero-based SNR-point index this checkpoint belongs to.
    pub snr_index: usize,
    /// The Es/N0 (dB) of this SNR point (diagnostic).
    pub es_n0_db: EsN0Db,
    /// The identity of the writing run: [`crate::Scheduler::checkpoint_hash`]
    /// for a [`Pipeline`] sweep, the caller's `expected_hash` otherwise.
    pub config_hash: ConfigHash,
    /// The link that the frames were simulated with: the one of the
    /// [`CheckpointWriter`]. [`CheckpointReader::load`] refuses a checkpoint
    /// that records another link or `None`.
    pub link: Option<LinkIdentity>,
    /// Target frame count for the point; equals `max_frames`.
    pub frames_target: u64,
    /// Target frame-error count for the point.
    pub errors_target: u64,
    /// Hard frame cap for the point.
    pub max_frames: u64,
    /// Frames completed across all workers so far.
    pub frames_completed: u64,
    /// Frame errors accumulated across all workers so far.
    pub errors_accumulated: u64,
    /// Sum of decoder iteration counts.
    pub total_iterations: u64,
    /// Sum of decoder queries (frames decoded).
    pub total_queries: u64,
    /// Sum of information bits compared.
    pub total_bits: u64,
    /// Sum of information-bit errors.
    pub total_bit_errors: u64,
    /// `true` once the point hit `frames_target` or `errors_target`; resume
    /// skips a completed point.
    pub completed: bool,
    /// Per-worker resume state, indexed by `worker_idx`.
    pub worker_states: Vec<WorkerState>,
    /// Microseconds-since-epoch at which the drain completed and the counters
    /// were latched (diagnostic).
    pub drain_committed_since_epoch_us: u128,
}

impl CheckpointPayload for CheckpointV5 {
    const IDENTITY: &'static str = "gf2-sim/snr-checkpoint-v5";
    const SCHEMA_VERSION: u32 = SCHEMA_VERSION;
}

/// Computes the run-configuration hash of a [`PipelineConfig`]: a BLAKE3
/// [`ConfigHash`] over the random-stream scheme and every
/// field except `checkpoint_dir`, `tracing_log_path` and `diagnostic_dump_dir`.
/// The injected fallback schedule uses zero for disabled and the positive
/// modulus otherwise.
///
/// The hash identifies the sweep schedule only. A checkpoint records the link
/// beside it, and a resume compares both. [`kernel_config_hash`] and
/// [`pipeline_config_hash`] cover the link as well.
///
/// `gpu_enabled` is hashed because the CPU executor and the hybrid executor
/// record differently shaped `worker_states[]` and path-specific
/// `total_iterations`, so a checkpoint written by one does not resume on the
/// other.
#[must_use]
pub fn config_hash(config: &PipelineConfig) -> ConfigHash {
    let mut hasher = blake3::Hasher::new();
    hash_run_config(&mut hasher, config, None);
    finish_hash(&hasher)
}

/// Computes the checkpoint identity of a sweep whose frame closure simulates
/// `link`: the fields [`config_hash`] covers, followed by the text of the
/// link. Distinct links give distinct hashes for the same configuration; the
/// caller describes every parameter of the closure that affects its results.
/// The [`CheckpointWriter`] of the sweep takes the same link.
#[must_use]
pub fn kernel_config_hash(config: &PipelineConfig, link: &LinkIdentity) -> ConfigHash {
    let mut hasher = blake3::Hasher::new();
    hash_run_config(&mut hasher, config, None);
    hash_link(&mut hasher, link);
    finish_hash(&hasher)
}

/// Computes the checkpoint identity of a [`Pipeline`]: the fields
/// [`config_hash`] covers, followed by the text of its [`pipeline_link`]. For a
/// pipeline without a link it is [`config_hash`].
///
/// This describes the requested executor. [`crate::Scheduler::checkpoint_hash`]
/// gives the identity used at execution, including CPU degradation and any
/// scheduler overrides to hybrid seed or parallelism.
#[must_use]
pub fn pipeline_config_hash(pipeline: &Pipeline) -> ConfigHash {
    #[cfg(feature = "hip")]
    let config = pipeline.config();
    #[cfg(feature = "hip")]
    let hybrid = (config.gpu_enabled && crate::executor::find_gpu_ldpc_stage(pipeline).is_some())
        .then_some((config.seed, config.parallelism));
    #[cfg(not(feature = "hip"))]
    let hybrid = None;
    pipeline_hash_for_route(pipeline, hybrid)
}

pub(crate) fn pipeline_hash_for_route(
    pipeline: &Pipeline,
    hybrid: Option<(u64, NonZeroUsize)>,
) -> ConfigHash {
    pipeline_hash_with_link(pipeline, pipeline_link(pipeline).ok().as_ref(), hybrid)
}

/// The link that the checkpoints of `pipeline` record.
///
/// For a preset it states every field of the pipeline's [`RunPlan`] and, for
/// DVB-T2, the chain's [`DVB_T2_CELL_MAPPING`]. For a pipeline built from a
/// caller's own stages it is the one given to
/// [`Chain::with_link`](crate::graph::Chain::with_link).
///
/// # Errors
///
/// [`BuildError::MissingLink`] for a pipeline of own stages that states none.
/// Such a pipeline has no checkpoints, because [`CheckpointWriter`] and
/// [`CheckpointReader`] require a link.
pub fn pipeline_link(pipeline: &Pipeline) -> Result<LinkIdentity, BuildError> {
    let Some(plan) = pipeline.run_plan() else {
        return pipeline.link().cloned().ok_or(BuildError::MissingLink);
    };
    let mapping = matches!(plan, RunPlan::Dvbt2 { .. }).then_some(DVB_T2_CELL_MAPPING);
    Ok(run_plan_link(&plan, mapping))
}

/// The cell mapping of the DVB-T2 chain's [`RunPlan`]: the
/// `gf2_coding::ldpc::dvb_t2::DvbT2CellMapper` demultiplexer and cell-word
/// mapping of `@/citation/Etsi2015` clause 6.2. It is hashed into
/// [`pipeline_config_hash`], so a checkpoint of a chain with another mapping
/// does not resume.
pub const DVB_T2_CELL_MAPPING: &str = "dvb-t2-cell-demux";

/// [`pipeline_config_hash`] with `link` as the link of the pipeline.
fn pipeline_hash_with_link(
    pipeline: &Pipeline,
    link: Option<&LinkIdentity>,
    hybrid: Option<(u64, NonZeroUsize)>,
) -> ConfigHash {
    let hybrid = hybrid.filter(|_| pipeline.run_plan().is_some());
    let mut hasher = blake3::Hasher::new();
    hash_run_config(&mut hasher, pipeline.config(), hybrid);
    #[cfg(feature = "hip")]
    if hybrid.is_some() {
        hasher.update(b"hybrid-batch:");
        hasher.update(&(crate::executor::BATCH_FRAMES as u64).to_le_bytes());
    }
    if let Some(link) = link {
        hash_link(&mut hasher, link);
    }
    finish_hash(&hasher)
}

fn finish_hash(hasher: &blake3::Hasher) -> ConfigHash {
    ConfigHash::new(HashAlgorithm::Blake3, hasher.finalize().into())
}

/// The destructuring is exhaustive: a field added to [`PipelineConfig`] does
/// not compile until it is hashed or excluded here.
fn hash_run_config(
    hasher: &mut blake3::Hasher,
    config: &PipelineConfig,
    hybrid: Option<(u64, NonZeroUsize)>,
) {
    let PipelineConfig {
        seed,
        es_n0_points_db,
        target_errors,
        max_frames,
        heartbeat_every_frames,
        parallelism,
        gpu_enabled,
        strict_gpu,
        checkpoint_dir: _,
        tracing_log_path: _,
        diagnostic_dump_dir: _,
        inject_gpu_oom_modulus,
        interrupt: _,
    } = config;
    let (seed, parallelism) = hybrid.unwrap_or((*seed, *parallelism));
    hasher.update(&STREAM_SCHEME.to_bytes());
    hasher.update(&seed.to_le_bytes());
    hasher.update(&(es_n0_points_db.len() as u64).to_le_bytes());
    for &db in es_n0_points_db {
        hasher.update(&PointId::from(db).to_bits().to_le_bytes());
    }
    hasher.update(&target_errors.to_le_bytes());
    hasher.update(&max_frames.to_le_bytes());
    hasher.update(&heartbeat_every_frames.to_le_bytes());
    hasher.update(&(parallelism.get() as u64).to_le_bytes());
    hasher.update(&[u8::from(*gpu_enabled)]);
    hasher.update(&[u8::from(*strict_gpu)]);
    hasher.update(
        &inject_gpu_oom_modulus
            .map_or(0, NonZeroU64::get)
            .to_le_bytes(),
    );

    // Older runs without heartbeats checked the error target only at the
    // frame cap. Hybrid runs with heartbeats rounded their checks up to
    // full batches. Such checkpoints can contain too many frames.
    let chunk = config.sweep_chunk_frames();
    #[cfg(feature = "hip")]
    let rounded_hybrid = hybrid.is_some()
        && !chunk.is_multiple_of(crate::executor::BATCH_FRAMES * parallelism.get());
    #[cfg(not(feature = "hip"))]
    let rounded_hybrid = false;
    if *target_errors > 0
        && (chunk as u64) < *max_frames
        && (*heartbeat_every_frames == 0 || rounded_hybrid)
    {
        hasher.update(b"sweep-error-target-boundaries");
    }
}

/// The link that `plan` simulates, with `mapping` as its cell mapping. The
/// destructuring is exhaustive: a field added to [`RunPlan`] does not compile
/// until it is described here. The algorithm is the one that the decoder runs.
fn run_plan_link(plan: &RunPlan, mapping: Option<&str>) -> LinkIdentity {
    let part = |text: String| -> IdentityPart {
        text.parse()
            .expect("a run plan prints as valid identity parts")
    };
    let mapping = mapping.map_or_else(String::new, |mapping| format!(" mapping={mapping}"));
    match plan {
        RunPlan::Dvbt2 {
            rate,
            modulation,
            decoder,
            demap,
        } => LinkIdentity::new(
            part(format!("dvb_t2 frame=normal rate={rate}")),
            part(format!("{modulation} awgn demap={}{mapping}", demap.name())),
            (*decoder).into(),
        ),
        RunPlan::Nr5g(Nr5gRunPlan {
            base_graph,
            lifting_size,
            rate,
            decoder:
                Nr5gDecoderConfig {
                    algorithm,
                    max_iterations,
                },
            modulation,
            demap,
        }) => {
            let (num, den) = rate.num_den();
            LinkIdentity::new(
                part(format!(
                    "nr_5g bg={} z={lifting_size} rate={num}/{den}",
                    base_graph.number()
                )),
                part(format!(
                    "{} awgn demap={}{mapping}",
                    modulation.label(),
                    demap.name()
                )),
                (*algorithm).into(),
            )
            .with_max_iterations(*max_iterations)
        }
    }
}

/// Appends `link` in the form that gf2-coding hashes for its checkpoints.
fn hash_link(hasher: &mut blake3::Hasher, link: &LinkIdentity) {
    hasher.update(b"link:");
    hasher.update(link.to_string().as_bytes());
}

/// The checkpoint file path for SNR point `index` (`<dir>/snr_<NNNN>.json`).
#[must_use]
pub fn checkpoint_path(dir: &Path, index: usize) -> PathBuf {
    dir.join(format!("snr_{index:04}.json"))
}

/// Requires that a checkpoint of `expected` records that link.
fn check_link(
    path: PathBuf,
    loaded: Option<&LinkIdentity>,
    expected: &LinkIdentity,
) -> Result<(), BuildError> {
    if loaded == Some(expected) {
        return Ok(());
    }
    Err(BuildError::LinkMismatch {
        path,
        loaded: loaded.cloned().map(Box::new),
        expected: Box::new(expected.clone()),
    })
}

/// SNR checkpoint-directory adapter over the generic atomic writer, for the
/// sweep of one link.
///
/// Each [`write`](Self::write) selects `snr_<NNNN>.json` from the payload's
/// `snr_index`, then delegates envelope serialization and the complete
/// PID-temp/file-fsync/rename/directory-fsync sequence to
/// [`GenericCheckpointWriter`].
#[derive(Debug, Clone)]
pub struct CheckpointWriter {
    dir: PathBuf,
    link: LinkIdentity,
}

impl CheckpointWriter {
    /// Creates an SNR writer and its checkpoint directory for a sweep that
    /// simulates `link`. The runners record the link in every checkpoint and
    /// require it of those they resume. The caller describes in it every
    /// parameter of the frame closure that affects its results.
    /// [`pipeline_link`] gives the link of a [`Pipeline`].
    ///
    /// # Errors
    ///
    /// Returns the underlying I/O error if the directory cannot be created.
    pub fn new(dir: impl Into<PathBuf>, link: LinkIdentity) -> std::io::Result<Self> {
        let dir = dir.into();
        std::fs::create_dir_all(&dir)?;
        Ok(Self { dir, link })
    }

    /// Returns the checkpoint directory.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Writes an SNR payload through the generic checkpoint mechanism.
    ///
    /// # Errors
    ///
    /// [`std::io::ErrorKind::InvalidInput`] with a [`BuildError::LinkMismatch`]
    /// for a checkpoint that does not record this writer's link. Propagates
    /// serialization and durability errors from the generic writer.
    pub fn write(&self, checkpoint: &CheckpointV5) -> std::io::Result<()> {
        self.generic_writer(checkpoint)?.write_payload(checkpoint)
    }

    /// Writes with a callback at each [`WritePhase`] of the atomic write.
    ///
    /// The callback serves crash-safety tests and is a test seam outside the
    /// supported API; production callers use [`write`](Self::write).
    ///
    /// # Errors
    ///
    /// The same errors as [`write`](Self::write).
    #[doc(hidden)]
    pub fn write_with_phase_hook(
        &self,
        checkpoint: &CheckpointV5,
        on_phase: impl FnMut(WritePhase),
    ) -> std::io::Result<()> {
        self.generic_writer(checkpoint)?
            .write_payload_with_phase_hook(checkpoint, on_phase)
    }

    fn generic_writer(
        &self,
        checkpoint: &CheckpointV5,
    ) -> std::io::Result<GenericCheckpointWriter<CheckpointV5>> {
        self.check_link(checkpoint)?;
        GenericCheckpointWriter::for_payload(
            checkpoint_path(&self.dir, checkpoint.snr_index),
            checkpoint.config_hash,
        )
    }

    fn check_link(&self, checkpoint: &CheckpointV5) -> std::io::Result<()> {
        let path = checkpoint_path(&self.dir, checkpoint.snr_index);
        check_link(path, checkpoint.link.as_ref(), &self.link)
            .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidInput, error))
    }
}

/// SNR checkpoint-directory adapter over the generic validated reader, for the
/// sweep of one link.
#[derive(Debug, Clone)]
pub struct CheckpointReader {
    dir: PathBuf,
    expected_hash: ConfigHash,
    link: LinkIdentity,
}

impl CheckpointReader {
    /// Creates an SNR reader bound to the live configuration hash and the link
    /// given to the [`CheckpointWriter`].
    #[must_use]
    pub fn new(dir: impl Into<PathBuf>, expected_hash: ConfigHash, link: LinkIdentity) -> Self {
        Self {
            dir: dir.into(),
            expected_hash,
            link,
        }
    }

    /// Loads the indexed SNR payload through the generic checkpoint mechanism.
    ///
    /// # Returns
    ///
    /// Returns `Ok(None)` when the file is absent and `Ok(Some(_))` only when
    /// the generic envelope and the payload's retained metadata both match.
    ///
    /// # Errors
    ///
    /// Each is a [`FatalError::BuildError`]:
    /// [`BuildError::CheckpointUnreadable`] for a file that cannot be read,
    /// [`BuildError::CheckpointInvalid`] for one that is no checkpoint,
    /// [`BuildError::CheckpointFormatMismatch`] for another schema version or
    /// payload identity, [`BuildError::LinkMismatch`] for a checkpoint that
    /// records another link or none and [`BuildError::ConfigHashMismatch`] for
    /// one that differs in the rest of the run configuration.
    pub fn load(&self, index: usize) -> Result<Option<CheckpointV5>, FatalError> {
        let path = checkpoint_path(&self.dir, index);
        let load = |hash| {
            GenericCheckpointReader::<CheckpointV5>::for_payload(path.clone(), hash).load_payload()
        };
        // A file of another hash is read under its own, for the link it names.
        let (loaded, file_hash) = match load(self.expected_hash) {
            Err(CheckpointLoadError::ConfigHashMismatch { loaded, .. }) => (load(loaded), loaded),
            loaded => (loaded, self.expected_hash),
        };
        let Some(checkpoint) = loaded.map_err(|error| load_error(path.clone(), error))? else {
            return Ok(None);
        };

        if checkpoint.schema_version != SCHEMA_VERSION {
            return Err(schema_mismatch(checkpoint.schema_version));
        }
        check_link(path, checkpoint.link.as_ref(), &self.link).map_err(FatalError::BuildError)?;
        for loaded in [file_hash, checkpoint.config_hash] {
            if loaded != self.expected_hash {
                return Err(FatalError::BuildError(BuildError::ConfigHashMismatch {
                    loaded,
                    expected: self.expected_hash,
                }));
            }
        }
        Ok(Some(checkpoint))
    }
}

fn load_error(path: PathBuf, error: CheckpointLoadError) -> FatalError {
    FatalError::BuildError(match error {
        CheckpointLoadError::Io(source) => BuildError::CheckpointUnreadable { path, source },
        CheckpointLoadError::Invalid(source) => BuildError::CheckpointInvalid { path, source },
        CheckpointLoadError::SchemaVersionMismatch { loaded, .. } => {
            return schema_mismatch(loaded);
        }
        CheckpointLoadError::PayloadIdentityMismatch { loaded, expected } => {
            BuildError::CheckpointFormatMismatch {
                loaded: format!("payload identity {loaded}"),
                expected: format!("payload identity {expected}"),
            }
        }
        CheckpointLoadError::ConfigHashMismatch { loaded, expected } => {
            BuildError::ConfigHashMismatch { loaded, expected }
        }
    })
}

fn schema_mismatch(loaded: u32) -> FatalError {
    FatalError::BuildError(BuildError::CheckpointFormatMismatch {
        loaded: format!("schema version {loaded}"),
        expected: format!("schema version {SCHEMA_VERSION}"),
    })
}

/// Microseconds-since-epoch for the `drain_committed_since_epoch_us` stamp.
fn now_us() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_micros())
        .unwrap_or(0)
}

/// The outcome of a checkpointed SNR-point run.
///
/// Returned by [`run_snr_point_checkpointed`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckpointedRun {
    /// The aggregate counters for the point (resumed partial + freshly run).
    pub counters: WorkerCounters,
    /// `true` if the point reached `target_errors` or `max_frames`.
    pub completed: bool,
    /// `true` if the run stopped early on an interrupt request.
    pub interrupted: bool,
}

/// Runs one SNR point with heartbeat, SNR-boundary and interrupt
/// checkpointing.
///
/// The runner decides completion through the config's
/// [`StopRule`](crate::parallel::StopRule), at the same boundaries as
/// [`Pipeline::run`] and, without a heartbeat, as
/// [`run_snr_point`](crate::parallel::run_snr_point). It writes a [`CheckpointV5`] at each configured heartbeat,
/// at completion, and when [`PipelineConfig::interrupt`] stops the run after new progress.
/// Each checkpoint records the counters and cumulative per-worker frame counts.
///
/// With `resume = Some(ckpt)` the runner continues from
/// `ckpt.frames_completed` and folds the loaded counters into the result;
/// `tests::test_checkpointed_resume_byte_identical_smoke` checks that the
/// counters equal those of an uninterrupted run. A `resume` that is
/// `completed` or has `frames_completed >= max_frames` returns its loaded
/// counters immediately.
///
/// `on_heartbeat_flush(snr_index, frames_completed)` fires after each
/// heartbeat write that leaves the point incomplete.
///
/// # Errors
///
/// Returns a [`std::io::Error`] if a checkpoint write fails, or before the
/// first frame if `resume` does not record the link of `writer`
/// ([`std::io::ErrorKind::InvalidInput`] with a [`BuildError::LinkMismatch`]).
///
/// # Complexity
///
/// `O(frames_run)` frame closures across `config.parallelism` workers.
#[allow(clippy::too_many_arguments)]
pub fn run_snr_point_checkpointed<S, M, F, H>(
    config: &PipelineConfig,
    snr_index: usize,
    es_n0_db: EsN0Db,
    writer: &CheckpointWriter,
    expected_hash: ConfigHash,
    resume: Option<CheckpointV5>,
    make_state: M,
    sim_frame: F,
    on_heartbeat_flush: H,
) -> std::io::Result<CheckpointedRun>
where
    M: Fn() -> S + Sync,
    F: Fn(usize, &mut WorkerCtx, &mut S) -> FrameOutcome + Sync,
    H: FnMut(usize, u64),
{
    try_run_snr_point_checkpointed(
        config,
        snr_index,
        es_n0_db,
        writer,
        expected_hash,
        resume,
        make_state,
        |g, ctx, state| Ok(sim_frame(g, ctx, state)),
        on_heartbeat_flush,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn try_run_snr_point_checkpointed<S, M, F, H, E>(
    config: &PipelineConfig,
    snr_index: usize,
    es_n0_db: EsN0Db,
    writer: &CheckpointWriter,
    expected_hash: ConfigHash,
    resume: Option<CheckpointV5>,
    make_state: M,
    sim_frame: F,
    on_heartbeat_flush: H,
) -> Result<CheckpointedRun, E>
where
    M: Fn() -> S + Sync,
    F: Fn(usize, &mut WorkerCtx, &mut S) -> Result<FrameOutcome, E> + Sync,
    E: From<std::io::Error> + Send,
    H: FnMut(usize, u64),
{
    let parallelism = config.parallelism;
    let num_workers = parallelism.get();
    // `cumulative[w]` counts the frames worker `w` completed across all
    // chunks. It differs from a single `0..frames_completed` striding because
    // each chunk's striding restarts at the chunk's `start`.
    let mut total = WorkerCounters::default();
    let mut cumulative = vec![0u64; num_workers];
    if let Some(ref ck) = resume {
        writer.check_link(ck)?;
        if ck.completed {
            return Ok(CheckpointedRun {
                counters: loaded_counters(ck),
                completed: true,
                interrupted: false,
            });
        }
        total = loaded_counters(ck);
        // Loaded entries map by `worker_idx`; entries at or above
        // `num_workers` are ignored.
        for ws in &ck.worker_states {
            if ws.worker_idx < num_workers {
                cumulative[ws.worker_idx] = ws.frames_in_worker;
            }
        }
    }

    run_checkpointed_chunks(
        config,
        config.checkpoint_chunk_frames(1),
        snr_index,
        es_n0_db,
        writer,
        expected_hash,
        total,
        &mut cumulative,
        |frames, cumulative| {
            let out = try_run_snr_point_range(
                config.seed,
                es_n0_db.into(),
                frames,
                parallelism,
                &make_state,
                &sim_frame,
            )?;
            for (done, chunk_frames) in cumulative.iter_mut().zip(out.per_worker_frames) {
                *done += chunk_frames;
            }
            Ok(out.counters)
        },
        on_heartbeat_flush,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn run_checkpointed_chunks<E: From<std::io::Error>>(
    config: &PipelineConfig,
    chunk: usize,
    snr_index: usize,
    es_n0_db: EsN0Db,
    writer: &CheckpointWriter,
    expected_hash: ConfigHash,
    initial: WorkerCounters,
    worker_frames: &mut [u64],
    run_range: impl FnMut(Range<usize>, &mut [u64]) -> Result<WorkerCounters, E>,
    mut on_heartbeat_flush: impl FnMut(usize, u64),
) -> Result<CheckpointedRun, E> {
    let flush = |total: &WorkerCounters, worker_frames: &[u64], completed| {
        writer.write(&build_checkpoint(
            config,
            snr_index,
            es_n0_db,
            expected_hash,
            Some(writer.link.clone()),
            total,
            worker_frames,
            completed,
        ))
    };
    let heartbeat = config.heartbeat_every_frames > 0;
    let run = run_point_chunks(
        config,
        chunk,
        initial,
        worker_frames,
        run_range,
        |total, worker_frames, completed| {
            if completed || heartbeat {
                flush(total, worker_frames, completed)?;
            }
            if heartbeat && !completed {
                on_heartbeat_flush(snr_index, total.frames);
            }
            Ok(())
        },
        || config.interrupt.load(Ordering::SeqCst),
    )?;
    if run.interrupted && !heartbeat && run.counters.frames > initial.frames {
        flush(&run.counters, worker_frames, false)?;
    }
    Ok(run)
}

/// The outcome of a full checkpointed SNR sweep ([`run_sweep_checkpointed`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SweepRun {
    /// One [`CheckpointedRun`] per SNR point that was run or loaded, in
    /// SNR-point order, ending at the interrupted point if any.
    pub per_point: Vec<CheckpointedRun>,
    /// `true` if the sweep stopped early on an interrupt request.
    pub interrupted: bool,
}

/// Runs an SNR sweep with per-point checkpoint/resume and interrupt-aware
/// early stop.
///
/// SNR points run serially. For point `idx` the sweep loads `snr_<idx>.json`
/// from the writer's directory when `resume` is set (a missing file is a
/// fresh point, and one that records another link than the writer's or none is
/// refused), obtains `(make_state, sim_frame)` from
/// `make_point(idx, es_n0_db)`, and runs [`run_snr_point_checkpointed`]. An
/// interrupted point ends the sweep with `interrupted: true`.
///
/// `on_point_complete(snr_idx, es_n0_db, &run)` fires once per point that was
/// not interrupted; `on_heartbeat_flush` is passed to
/// [`run_snr_point_checkpointed`].
///
/// # Errors
///
/// [`SweepError::Load`] for a present checkpoint that is malformed or
/// mismatched, [`SweepError::Io`] for a failed checkpoint write.
///
/// # Complexity
///
/// `O(sum over points of frames_run)` frame closures, `config.parallelism`
/// workers per point.
///
/// # Examples
///
/// ```no_run
/// use std::num::NonZeroUsize;
/// use gf2_sim::PipelineConfig;
/// use gf2_sim::snr_checkpoint::{kernel_config_hash, run_sweep_checkpointed, CheckpointWriter};
/// use gf2_sim::parallel::{FrameOutcome, WorkerCtx};
/// use gf2_coding::simulation::LinkIdentity;
/// use rand::Rng as _;
///
/// let config = PipelineConfig {
///     seed: 7,
///     es_n0_points_db: vec![gf2_sim::EsN0Db(3.0), gf2_sim::EsN0Db(3.5), gf2_sim::EsN0Db(4.0)],
///     target_errors: 0,
///     max_frames: 8,
///     heartbeat_every_frames: 4,
///     checkpoint_dir: Some("/tmp/sweep".into()),
///     tracing_log_path: None,
///     parallelism: NonZeroUsize::new(2).unwrap(),
///     gpu_enabled: false,
///     strict_gpu: false,
///     diagnostic_dump_dir: None,
///     inject_gpu_oom_modulus: None,
///     interrupt: Default::default(),
/// };
/// // Names the code, channel and decoder that the frame closure simulates.
/// let link = LinkIdentity::new(
///     "coin bits=8".parse().unwrap(),
///     "noiseless".parse().unwrap(),
///     "none".parse().unwrap(),
/// );
/// let h = kernel_config_hash(&config, &link);
/// let writer = CheckpointWriter::new("/tmp/sweep", link).unwrap();
/// let sweep = run_sweep_checkpointed(&config, &writer, h, false,
///     |_idx, _esn0| {
///         (
///             || (),
///             |_g: usize, ctx: &mut WorkerCtx, _s: &mut ()| {
///                 let x: u64 = ctx.rng_mut().random();
///                 FrameOutcome { errored: x & 1 == 1, iterations: 1, info_bits: 8, bit_errors: x & 1, extra: () }
///             },
///         )
///     },
///     |_idx, _esn0, _run| {}, // per-point completion callback (unused here)
///     |_idx, _frames| {},     // per-heartbeat-flush callback (unused here)
/// )
/// .unwrap();
/// assert_eq!(sweep.per_point.len(), 3);
/// ```
pub fn run_sweep_checkpointed<S, M, F, P, C, H>(
    config: &PipelineConfig,
    writer: &CheckpointWriter,
    expected_hash: ConfigHash,
    resume: bool,
    make_point: P,
    mut on_point_complete: C,
    mut on_heartbeat_flush: H,
) -> Result<SweepRun, SweepError>
where
    M: Fn() -> S + Sync,
    F: Fn(usize, &mut WorkerCtx, &mut S) -> FrameOutcome + Sync,
    P: Fn(usize, EsN0Db) -> (M, F),
    C: FnMut(usize, EsN0Db, &CheckpointedRun),
    H: FnMut(usize, u64),
{
    let reader = CheckpointReader::new(writer.dir(), expected_hash, writer.link.clone());
    let mut per_point = Vec::with_capacity(config.es_n0_points_db.len());
    let mut interrupted = false;

    for (idx, &es_n0_db) in config.es_n0_points_db.iter().enumerate() {
        let loaded = if resume {
            reader.load(idx).map_err(SweepError::Load)?
        } else {
            None
        };

        let (make_state, sim_frame) = make_point(idx, es_n0_db);
        let run = run_snr_point_checkpointed(
            config,
            idx,
            es_n0_db,
            writer,
            expected_hash,
            loaded,
            make_state,
            sim_frame,
            &mut on_heartbeat_flush,
        )
        .map_err(SweepError::Io)?;

        let was_interrupted = run.interrupted;
        if !was_interrupted {
            on_point_complete(idx, es_n0_db, &run);
        }
        per_point.push(run);
        if was_interrupted {
            interrupted = true;
            break;
        }
    }

    Ok(SweepRun {
        per_point,
        interrupted,
    })
}

/// Error from a checkpointed sweep.
#[derive(Debug)]
pub enum SweepError {
    /// A loaded checkpoint was invalid (see [`CheckpointReader::load`]).
    Load(FatalError),
    /// A checkpoint write failed.
    Io(std::io::Error),
    /// A pipeline stage faulted during the hybrid CPU+GPU sweep
    /// ([`Scheduler::run_sweep_checkpointed`](crate::Scheduler::run_sweep_checkpointed)):
    /// a GPU decode fault, a failed per-stream drain, or a config validation
    /// error (e.g. a missing `checkpoint_dir`).
    Stage(StageError),
}

impl From<std::io::Error> for SweepError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}

impl std::fmt::Display for SweepError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SweepError::Load(e) => write!(f, "checkpoint load failed: {e}"),
            SweepError::Io(e) => write!(f, "checkpoint write failed: {e}"),
            SweepError::Stage(e) => write!(f, "checkpointed run stage fault: {e}"),
        }
    }
}

impl std::error::Error for SweepError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Load(error) => Some(error),
            Self::Io(error) => Some(error),
            Self::Stage(error) => Some(error),
        }
    }
}

/// Reconstructs the running [`WorkerCounters`] from a loaded checkpoint.
pub(crate) fn loaded_counters(ck: &CheckpointV5) -> WorkerCounters {
    WorkerCounters {
        frames: ck.frames_completed,
        errors: ck.errors_accumulated,
        total_iterations: ck.total_iterations,
        total_bits: ck.total_bits,
        total_bit_errors: ck.total_bit_errors,
        extra: (),
    }
}

/// Builds a [`CheckpointV5`] from the running totals and the per-worker
/// cumulative completed-frame counts.
///
/// `per_worker_frames[w]` is recorded verbatim: under the CPU chunked dispatch
/// the striding restarts at each chunk's `start`, so the counts differ from a
/// single `0..frames_completed` striding
/// (`tests::test_worker_states_record_authoritative_chunked_distribution`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_checkpoint(
    config: &PipelineConfig,
    snr_index: usize,
    es_n0_db: EsN0Db,
    expected_hash: ConfigHash,
    link: Option<LinkIdentity>,
    total: &WorkerCounters,
    per_worker_frames: &[u64],
    completed: bool,
) -> CheckpointV5 {
    let worker_states: Vec<WorkerState> = per_worker_frames
        .iter()
        .enumerate()
        .map(|(worker_idx, &frames_in_worker)| WorkerState {
            worker_idx,
            frames_in_worker,
        })
        .collect();

    CheckpointV5 {
        schema_version: SCHEMA_VERSION,
        snr_index,
        es_n0_db,
        config_hash: expected_hash,
        link,
        frames_target: config.max_frames,
        errors_target: config.target_errors,
        max_frames: config.max_frames,
        frames_completed: total.frames,
        errors_accumulated: total.errors,
        total_iterations: total.total_iterations,
        total_queries: total.frames,
        total_bits: total.total_bits,
        total_bit_errors: total.total_bit_errors,
        completed,
        worker_states,
        drain_committed_since_epoch_us: now_us(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::Rng as _;
    use std::num::NonZeroUsize;

    fn test_config(parallelism: usize) -> PipelineConfig {
        PipelineConfig {
            seed: 0xC0FFEE,
            es_n0_points_db: vec![EsN0Db(6.25)],
            target_errors: 0, // 0 ⇒ run all frames, no early stop
            max_frames: 40,
            heartbeat_every_frames: 7,
            checkpoint_dir: None,
            tracing_log_path: None,
            parallelism: NonZeroUsize::new(parallelism).unwrap(),
            gpu_enabled: false,
            strict_gpu: false,
            diagnostic_dump_dir: None,
            inject_gpu_oom_modulus: None,
            interrupt: Default::default(),
        }
    }

    fn test_link() -> LinkIdentity {
        LinkIdentity::uncoded("synthetic".parse().unwrap())
    }

    fn synth_frame(_g: usize, ctx: &mut WorkerCtx, _s: &mut ()) -> FrameOutcome {
        let u1: f64 = ctx.rng_mut().random();
        let u2: f64 = ctx.rng_mut().random();
        let errored = (u1 + u2) > 1.0;
        FrameOutcome {
            errored,
            iterations: if errored { 5 } else { 1 },
            info_bits: 32,
            bit_errors: u64::from(errored),
            extra: (),
        }
    }

    #[test]
    fn test_config_hash_excludes_paths() {
        let cfg = test_config(4);
        let with_paths = PipelineConfig {
            checkpoint_dir: Some("/tmp/a".into()),
            tracing_log_path: Some("/tmp/b.jsonl".into()),
            ..cfg.clone()
        };
        assert_eq!(config_hash(&cfg), config_hash(&with_paths));
        let diff_seed = PipelineConfig {
            seed: 1,
            ..cfg.clone()
        };
        assert_ne!(config_hash(&cfg), config_hash(&diff_seed));
    }

    #[test]
    fn test_kernel_config_hash_separates_identities() {
        let cfg = test_config(4);
        let hash = |channel: &str| {
            let part = |text: &str| text.parse().unwrap();
            let link = LinkIdentity::new(part("uncoded"), part(channel), part("none"));
            kernel_config_hash(&cfg, &link)
        };
        let a = hash("awgn");
        assert_eq!(a, hash("awgn"));
        assert_ne!(a, hash("rayleigh"));
        assert_ne!(a, config_hash(&cfg));
    }

    #[test]
    fn test_config_hash_includes_gpu_enabled() {
        let cfg = test_config(4);
        let gpu = PipelineConfig {
            gpu_enabled: true,
            ..cfg.clone()
        };
        assert_ne!(
            config_hash(&cfg),
            config_hash(&gpu),
            "gpu_enabled must be part of the config hash"
        );
    }

    #[test]
    fn test_checkpoint_v2_roundtrip_json() {
        let cfg = test_config(2);
        let total = WorkerCounters {
            frames: 14,
            errors: 3,
            total_iterations: 40,
            total_bits: 448,
            total_bit_errors: 3,
            extra: (),
        };
        // 8/6: the 2-worker, 2-chunk distribution of 14 frames.
        let per_worker_frames = [8u64, 6u64];
        let ckpt = build_checkpoint(
            &cfg,
            0,
            EsN0Db(6.25),
            config_hash(&cfg),
            Some(test_link()),
            &total,
            &per_worker_frames,
            false,
        );
        let json = serde_json::to_string(&ckpt).unwrap();
        let back: CheckpointV5 = serde_json::from_str(&json).unwrap();
        assert_eq!(ckpt, back);
        assert!(json.contains("\"es_n0_db\":6.25"));
        assert!(json.contains("\"drain_committed_since_epoch_us\":"));
        assert_eq!(back.worker_states.len(), 2);
        assert_eq!(back.worker_states[0].frames_in_worker, 8);
        assert_eq!(back.worker_states[1].frames_in_worker, 6);
        let sum: u64 = back.worker_states.iter().map(|w| w.frames_in_worker).sum();
        assert_eq!(sum, back.frames_completed);
    }

    #[test]
    fn test_checkpoint_v2_is_a_generic_payload_instantiation() {
        let dir = tempdir();
        let path = dir.path().join("snr-payload.json");
        let cfg = test_config(1);
        let hash = config_hash(&cfg);
        let payload = build_checkpoint(
            &cfg,
            0,
            EsN0Db(6.25),
            hash,
            Some(test_link()),
            &WorkerCounters::default(),
            &[0],
            false,
        );
        GenericCheckpointWriter::<CheckpointV5>::for_payload(&path, hash)
            .unwrap()
            .write_payload(&payload)
            .unwrap();
        let loaded = GenericCheckpointReader::<CheckpointV5>::for_payload(&path, hash)
            .load_payload()
            .unwrap();
        assert_eq!(loaded, Some(payload));
    }

    #[test]
    fn test_reader_rejects_other_schema_versions() {
        let dir = tempdir();
        let cfg = test_config(1);
        let h = config_hash(&cfg);
        let mut ckpt = build_checkpoint(
            &cfg,
            0,
            EsN0Db(6.25),
            h,
            Some(test_link()),
            &WorkerCounters::default(),
            &[0],
            false,
        );
        ckpt.schema_version = 4;
        let writer = CheckpointWriter::new(dir.path(), test_link()).unwrap();
        writer.write(&ckpt).unwrap();
        let reader = CheckpointReader::new(dir.path(), h, test_link());
        match reader.load(0) {
            Err(FatalError::BuildError(BuildError::CheckpointFormatMismatch {
                loaded,
                expected,
            })) => {
                assert_eq!(loaded, "schema version 4");
                assert_eq!(expected, "schema version 5");
            }
            other => panic!("expected CheckpointFormatMismatch, got {other:?}"),
        }
    }

    #[test]
    fn test_resume_from_the_former_format_explains_the_refusal() {
        let dir = tempdir();
        let cfg = test_config(1);
        let h = config_hash(&cfg);
        let path = checkpoint_path(dir.path(), 0);
        for (schema, identity, found) in [
            (4, "gf2-sim/snr-checkpoint-v4", "schema version 4"),
            (5, "gf2-sim/snr-checkpoint-v4", "snr-checkpoint-v4"),
        ] {
            let former = serde_json::json!({
                "schema_version": schema,
                "payload_identity": identity,
                "config_hash": h,
                "payload": {},
            });
            std::fs::write(&path, former.to_string()).unwrap();
            let message = run_sweep_checkpointed(
                &cfg,
                &CheckpointWriter::new(dir.path(), test_link()).unwrap(),
                h,
                true,
                |_, _| {
                    (
                        || (),
                        |_: usize, _: &mut WorkerCtx, _: &mut ()| -> FrameOutcome {
                            panic!("a refused resume simulates no frame")
                        },
                    )
                },
                |_, _, _| {},
                |_, _| {},
            )
            .unwrap_err()
            .to_string();
            for part in [found, "other random streams", "from the start"] {
                assert!(message.contains(part), "{part:?} missing in {message:?}");
            }
            assert_eq!(std::fs::read_to_string(&path).unwrap(), former.to_string());
        }
    }

    #[test]
    fn test_config_hash_takes_points_by_identity() {
        let at = |db| {
            config_hash(&PipelineConfig {
                es_n0_points_db: vec![EsN0Db(db)],
                ..test_config(1)
            })
        };
        assert_eq!(at(-0.0), at(0.0));
        assert_ne!(at(0.0), at(f64::MIN_POSITIVE));
    }

    #[test]
    fn test_reader_rejects_hash_mismatch() {
        let dir = tempdir();
        let cfg = test_config(1);
        let writer = CheckpointWriter::new(dir.path(), test_link()).unwrap();
        let ckpt = build_checkpoint(
            &cfg,
            0,
            EsN0Db(6.25),
            config_hash(&test_config(2)),
            Some(test_link()),
            &WorkerCounters::default(),
            &[0],
            false,
        );
        writer.write(&ckpt).unwrap();
        let reader = CheckpointReader::new(dir.path(), config_hash(&cfg), test_link());
        assert!(matches!(
            reader.load(0),
            Err(FatalError::BuildError(
                BuildError::ConfigHashMismatch { .. }
            ))
        ));
    }

    /// A checkpoint of the chain hashed without a cell mapping, or with the
    /// generic Gray square-QAM one, does not resume.
    #[test]
    fn test_resume_refuses_checkpoint_of_another_cell_mapping() {
        use crate::presets::{dvb_t2::Modcod, Channel};
        use gf2_coding::ldpc::dvb_t2::bit_interleaver::DvbT2Modulation;
        use gf2_coding::ldpc::{DecoderAlgorithm, DecoderConfig};
        use gf2_coding::modem::DemapMethod;
        use gf2_coding::CodeRate;

        let dir = tempdir();
        let mut pipeline = Pipeline::dvb_t2()
            .modcod(Modcod::Normal {
                rate: CodeRate::Rate1_2,
                modulation: DvbT2Modulation::Qam16,
            })
            .decoder(DecoderConfig::new(DecoderAlgorithm::SumProduct, true))
            .demap(DemapMethod::MaxLog)
            .channel(Channel::awgn(EsN0Db(6.0)))
            .checkpoint_dir(Some(dir.path().to_path_buf()))
            .build()
            .unwrap();
        pipeline.config_mut().es_n0_points_db = vec![EsN0Db(6.0)];
        pipeline.config_mut().max_frames = 1;
        let current = pipeline_link(&pipeline).unwrap();
        let plan = pipeline.run_plan().unwrap();

        for mapping in [None, Some("gray-square-qam")] {
            let link = run_plan_link(&plan, mapping);
            let stale = pipeline_hash_with_link(&pipeline, Some(&link), None);
            assert_ne!(stale, pipeline_config_hash(&pipeline));
            let ckpt = build_checkpoint(
                pipeline.config(),
                0,
                EsN0Db(6.0),
                stale,
                Some(link.clone()),
                &WorkerCounters::default(),
                &[0],
                true,
            );
            CheckpointWriter::new(dir.path(), link.clone())
                .unwrap()
                .write(&ckpt)
                .unwrap();
            let outcome = crate::Scheduler::from_pipeline(&pipeline)
                .unwrap()
                .run_sweep_checkpointed(&pipeline, true, &|_, _| {
                    panic!("a refused resume simulates no frame")
                });
            match outcome {
                Err(SweepError::Load(FatalError::BuildError(BuildError::LinkMismatch {
                    loaded,
                    expected,
                    ..
                }))) => {
                    assert_eq!(loaded.as_deref(), Some(&link));
                    assert_eq!(*expected, current);
                }
                other => panic!("expected LinkMismatch, got {other:?}"),
            }
        }
    }

    /// The link is compared before the hash, which covers the rest of the run.
    #[test]
    fn test_reader_names_the_links_that_differ() {
        let dir = tempdir();
        let link = |channel: &str| LinkIdentity::uncoded(channel.parse().unwrap());
        let (cfg, other_cfg) = (test_config(1), test_config(2));
        let store = |hash, link| {
            let total = WorkerCounters::default();
            let point = build_checkpoint(&cfg, 0, EsN0Db(6.25), hash, link, &total, &[0], false);
            GenericCheckpointWriter::for_payload(checkpoint_path(dir.path(), 0), hash)
                .unwrap()
                .write_payload(&point)
                .unwrap();
        };
        let hash = kernel_config_hash(&cfg, &link("awgn"));
        let reader = CheckpointReader::new(dir.path(), hash, link("awgn"));

        store(hash, Some(link("awgn")));
        assert!(reader.load(0).unwrap().is_some());

        let rayleigh = kernel_config_hash(&cfg, &link("rayleigh"));
        for (stored_hash, stored, named) in [
            (rayleigh, Some(link("rayleigh")), "rayleigh"),
            (hash, Some(link("rayleigh")), "rayleigh"),
            (hash, None, "records no link"),
        ] {
            store(stored_hash, stored);
            let path = checkpoint_path(dir.path(), 0);
            let before = std::fs::read(&path).unwrap();
            let error = reader.load(0).unwrap_err();
            assert!(
                matches!(
                    error,
                    FatalError::BuildError(BuildError::LinkMismatch { .. })
                ),
                "{error}"
            );
            let message = error.to_string();
            for part in [named, "awgn", "snr_0000.json"] {
                assert!(message.contains(part), "{part:?} missing in {message}");
            }
            assert_eq!(std::fs::read(&path).unwrap(), before);
        }

        store(
            kernel_config_hash(&other_cfg, &link("awgn")),
            Some(link("awgn")),
        );
        assert!(matches!(
            reader.load(0),
            Err(FatalError::BuildError(
                BuildError::ConfigHashMismatch { .. }
            ))
        ));
    }

    /// A writer takes no checkpoint of another link, to write or to continue.
    #[test]
    fn test_writer_refuses_checkpoints_of_another_link() {
        let dir = tempdir();
        let cfg = test_config(1);
        let writer = CheckpointWriter::new(dir.path(), test_link()).unwrap();
        for link in [None, Some(LinkIdentity::uncoded("awgn".parse().unwrap()))] {
            let hash = config_hash(&cfg);
            let total = WorkerCounters::default();
            let other = build_checkpoint(&cfg, 0, EsN0Db(6.25), hash, link, &total, &[0], false);
            let write = writer.write(&other).unwrap_err();
            let resume = run_snr_point_checkpointed(
                &cfg,
                0,
                EsN0Db(6.25),
                &writer,
                hash,
                Some(other),
                || (),
                |_, _, _| panic!("a refused resume simulates no frame"),
                |_, _| {},
            )
            .unwrap_err();
            for error in [write, resume] {
                assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
                assert!(error.to_string().contains("synthetic"), "{error}");
            }
            assert!(!checkpoint_path(dir.path(), 0).exists());
        }
    }

    #[test]
    fn test_reader_missing_file_is_none() {
        let dir = tempdir();
        let reader = CheckpointReader::new(dir.path(), config_hash(&test_config(1)), test_link());
        assert_eq!(reader.load(3).unwrap(), None);
    }

    #[test]
    fn test_reader_rejects_non_v2_shaped_file() {
        let dir = tempdir();
        let not_v4 = r#"{ "snr_index": 0, "eb_n0_db": 1.99, "frames_completed": 100,
            "rng_word_pos": "13060800", "completed": true,
            "config_hash": "blake3:ef56" }"#;
        std::fs::write(checkpoint_path(dir.path(), 0), not_v4).unwrap();
        let reader = CheckpointReader::new(dir.path(), config_hash(&test_config(1)), test_link());
        assert!(matches!(
            reader.load(0),
            Err(FatalError::BuildError(BuildError::CheckpointInvalid { path, .. }))
                if path == checkpoint_path(dir.path(), 0)
        ));
    }

    #[test]
    fn test_reader_keeps_the_io_error_of_an_unreadable_file() {
        let dir = tempdir();
        std::fs::create_dir(checkpoint_path(dir.path(), 0)).unwrap();
        let reader = CheckpointReader::new(dir.path(), config_hash(&test_config(1)), test_link());
        assert!(matches!(
            reader.load(0),
            Err(FatalError::BuildError(BuildError::CheckpointUnreadable { source, .. }))
                if source.kind() == std::io::ErrorKind::IsADirectory
        ));
    }

    #[test]
    fn test_atomic_write_no_partial_on_existing() {
        let dir = tempdir();
        let cfg = test_config(1);
        let h = config_hash(&cfg);
        let writer = CheckpointWriter::new(dir.path(), test_link()).unwrap();
        let c1 = build_checkpoint(
            &cfg,
            0,
            EsN0Db(6.25),
            h,
            Some(test_link()),
            &WorkerCounters::default(),
            &[0],
            false,
        );
        writer.write(&c1).unwrap();
        let total = WorkerCounters {
            frames: 10,
            ..Default::default()
        };
        let c2 = build_checkpoint(
            &cfg,
            0,
            EsN0Db(6.25),
            h,
            Some(test_link()),
            &total,
            &[10],
            true,
        );
        writer.write(&c2).unwrap();
        let reader = CheckpointReader::new(dir.path(), h, test_link());
        let loaded = reader.load(0).unwrap().unwrap();
        assert_eq!(loaded.frames_completed, 10);
        assert!(loaded.completed);
        assert!(!dir.path().join("snr_0000.tmp").exists());
    }

    #[test]
    fn test_atomic_write_crash_mid_flush_leaves_previous_state() {
        let dir = tempdir();
        let cfg = test_config(1);
        let h = config_hash(&cfg);
        let writer = CheckpointWriter::new(dir.path(), test_link()).unwrap();

        let prev = WorkerCounters {
            frames: 7,
            ..Default::default()
        };
        let c_prev = build_checkpoint(
            &cfg,
            0,
            EsN0Db(6.25),
            h,
            Some(test_link()),
            &prev,
            &[7],
            false,
        );
        writer.write(&c_prev).unwrap();

        let tmp = dir
            .path()
            .join(format!("snr_0000.{}.tmp", std::process::id()));
        std::fs::write(
            &tmp,
            b"{ \"schema_version\": 2, \"snr_index\": 0, \"frames_comp",
        )
        .unwrap();

        let reader = CheckpointReader::new(dir.path(), h, test_link());
        let loaded = reader
            .load(0)
            .expect("canonical checkpoint must still be a valid file")
            .expect("canonical checkpoint must exist");
        assert_eq!(loaded.frames_completed, 7);
        assert!(!loaded.completed);
        assert!(
            tmp.exists(),
            "the half-written tmp is still on disk (orphaned)"
        );
    }

    #[test]
    fn frame_error_keeps_last_complete_heartbeat() {
        let cfg = test_config(2);
        let hash = config_hash(&cfg);
        let dir = tempdir();
        let writer = CheckpointWriter::new(dir.path(), test_link()).unwrap();
        let result = try_run_snr_point_checkpointed(
            &cfg,
            0,
            EsN0Db(6.25),
            &writer,
            hash,
            None,
            || (),
            |g, ctx, state| {
                if g == 9 {
                    return Err(std::io::Error::other("frame failed"));
                }
                Ok(synth_frame(g, ctx, state))
            },
            |_, _| {},
        );
        assert_eq!(result.unwrap_err().to_string(), "frame failed");
        let saved = CheckpointReader::new(dir.path(), hash, test_link())
            .load(0)
            .unwrap()
            .unwrap();
        assert_eq!(saved.frames_completed, cfg.heartbeat_every_frames);
        assert!(!saved.completed);
    }

    #[test]
    fn test_checkpointed_resume_byte_identical_smoke() {
        let cfg = test_config(2);
        let h = config_hash(&cfg);

        let dir_ref = tempdir();
        let w_ref = CheckpointWriter::new(dir_ref.path(), test_link()).unwrap();
        let reference = run_snr_point_checkpointed(
            &cfg,
            0,
            EsN0Db(6.25),
            &w_ref,
            h,
            None,
            || (),
            synth_frame,
            |_, _| {},
        )
        .unwrap();
        assert!(reference.completed);

        let dir = tempdir();
        let writer = CheckpointWriter::new(dir.path(), test_link()).unwrap();
        let interrupt_cfg = PipelineConfig {
            max_frames: 7, // first chunk only
            ..cfg.clone()
        };
        let partial = run_snr_point_checkpointed(
            &interrupt_cfg,
            0,
            EsN0Db(6.25),
            &writer,
            h,
            None,
            || (),
            synth_frame,
            |_, _| {},
        )
        .unwrap();
        assert!(partial.completed); // hit its (reduced) max_frames

        let reader = CheckpointReader::new(dir.path(), h, test_link());
        let mut loaded = reader.load(0).unwrap().unwrap();
        loaded.completed = false; // continue the point under the full budget
        let resumed = run_snr_point_checkpointed(
            &cfg,
            0,
            EsN0Db(6.25),
            &writer,
            h,
            Some(loaded),
            || (),
            synth_frame,
            |_, _| {},
        )
        .unwrap();

        assert_eq!(
            resumed.counters, reference.counters,
            "checkpoint resume must be byte-identical to the uninterrupted run"
        );
        assert!(resumed.completed);
    }

    #[test]
    fn test_checkpointed_run_stops_where_the_in_memory_runner_stops() {
        for heartbeat_every_frames in [0, 3] {
            let cfg = PipelineConfig {
                target_errors: 5,
                max_frames: 1_000,
                heartbeat_every_frames,
                ..test_config(3)
            };
            let h = config_hash(&cfg);
            let dir = tempdir();
            let writer = CheckpointWriter::new(dir.path(), test_link()).unwrap();
            let checkpointed = run_snr_point_checkpointed(
                &cfg,
                0,
                EsN0Db(6.25),
                &writer,
                h,
                None,
                || (),
                synth_frame,
                |_, _| {},
            )
            .unwrap();
            assert!(checkpointed.completed);
            assert!(checkpointed.counters.frames < cfg.max_frames);
            if heartbeat_every_frames == 0 {
                let in_memory = crate::parallel::run_snr_point(
                    cfg.seed,
                    EsN0Db(6.25).into(),
                    cfg.stop_rule(),
                    cfg.parallelism,
                    || (),
                    synth_frame,
                );
                assert_eq!(checkpointed.counters, in_memory);
            } else {
                assert_eq!(checkpointed.counters.frames % heartbeat_every_frames, 0);
            }
        }
    }

    #[test]
    fn test_worker_states_record_authoritative_chunked_distribution() {
        // For 14 frames as chunks 0..7 then 7..14 with 2 workers, the per-chunk
        // striding restarts at each chunk's `start`:
        //   chunk 0..7  : worker0 = {0,2,4,6}   = 4, worker1 = {1,3,5}    = 3
        //   chunk 7..14 : worker0 = {7,9,11,13} = 4, worker1 = {8,10,12}  = 3
        //   cumulative  : worker0 = 8,             worker1 = 6
        // where a single dispatch gives 7/7.
        let cfg = PipelineConfig {
            max_frames: 14,
            heartbeat_every_frames: 7,
            target_errors: 0,
            ..test_config(2)
        };
        let h = config_hash(&cfg);
        let dir = tempdir();
        let writer = CheckpointWriter::new(dir.path(), test_link()).unwrap();
        let run = run_snr_point_checkpointed(
            &cfg,
            0,
            EsN0Db(6.25),
            &writer,
            h,
            None,
            || (),
            synth_frame,
            |_, _| {},
        )
        .unwrap();
        assert!(run.completed);
        assert_eq!(run.counters.frames, 14);

        let loaded = CheckpointReader::new(dir.path(), h, test_link())
            .load(0)
            .unwrap()
            .unwrap();
        assert_eq!(loaded.worker_states.len(), 2);
        assert_eq!(
            loaded.worker_states[0].frames_in_worker, 8,
            "worker 0 must record its real chunked count (8), not the analytic 7"
        );
        assert_eq!(
            loaded.worker_states[1].frames_in_worker, 6,
            "worker 1 must record its real chunked count (6), not the analytic 7"
        );
        let sum: u64 = loaded
            .worker_states
            .iter()
            .map(|w| w.frames_in_worker)
            .sum();
        assert_eq!(sum, loaded.frames_completed);
        assert_eq!(sum, 14);
    }

    #[test]
    fn test_sigint_before_run_stops_immediately() {
        let cfg = test_config(2);
        let h = config_hash(&cfg);
        let dir = tempdir();
        let writer = CheckpointWriter::new(dir.path(), test_link()).unwrap();
        cfg.interrupt.store(true, Ordering::SeqCst);
        let run = run_snr_point_checkpointed(
            &cfg,
            0,
            EsN0Db(6.25),
            &writer,
            h,
            None,
            || (),
            synth_frame,
            |_, _| {},
        )
        .unwrap();
        assert!(run.interrupted);
        assert!(!run.completed);
        assert_eq!(run.counters.frames, 0);
    }

    #[test]
    fn test_sigint_mid_run_flushes_resumable_checkpoint() {
        let cfg = test_config(1); // single worker, heartbeat = 7, max = 40
        let h = config_hash(&cfg);
        let dir = tempdir();
        let writer = CheckpointWriter::new(dir.path(), test_link()).unwrap();

        let trip_at = 6usize; // last frame of the first 7-frame chunk (0..7)
        let interrupt = std::sync::Arc::clone(&cfg.interrupt);
        let frame = move |g: usize, ctx: &mut WorkerCtx, s: &mut ()| {
            let out = synth_frame(g, ctx, s);
            if g == trip_at {
                interrupt.store(true, Ordering::SeqCst);
            }
            out
        };

        let run = run_snr_point_checkpointed(
            &cfg,
            0,
            EsN0Db(6.25),
            &writer,
            h,
            None,
            || (),
            frame,
            |_, _| {},
        )
        .unwrap();

        assert!(run.interrupted, "the mid-run SIGINT must stop the run");
        assert!(!run.completed);
        assert_eq!(run.counters.frames, 7);

        let loaded = CheckpointReader::new(dir.path(), h, test_link())
            .load(0)
            .unwrap()
            .expect("a checkpoint must have been flushed before the halt");
        assert_eq!(loaded.frames_completed, 7);
        assert!(!loaded.completed);
        assert_eq!(loaded.worker_states[0].frames_in_worker, 7);
    }

    /// Two concurrent campaigns: interrupting one leaves the other running.
    /// The second campaign waits at its first heartbeat until the first has
    /// stopped, so it reads its token after the first token is set.
    #[test]
    fn test_concurrent_campaigns_are_interrupted_independently() {
        let stopped = test_config(1);
        let running = test_config(1);
        let h = config_hash(&stopped);
        let (dir_a, dir_b) = (tempdir(), tempdir());
        let (tx, rx) = std::sync::mpsc::channel();
        let (a, b) = std::thread::scope(|scope| {
            let a = scope.spawn(|| {
                let writer = CheckpointWriter::new(dir_a.path(), test_link()).unwrap();
                let run = run_snr_point_checkpointed(
                    &stopped,
                    0,
                    EsN0Db(6.25),
                    &writer,
                    h,
                    None,
                    || (),
                    synth_frame,
                    |_, _| stopped.interrupt.store(true, Ordering::SeqCst),
                )
                .unwrap();
                tx.send(()).unwrap();
                run
            });
            let (running, dir_b) = (&running, &dir_b);
            let b = scope.spawn(move || {
                let writer = CheckpointWriter::new(dir_b.path(), test_link()).unwrap();
                let mut first = true;
                run_snr_point_checkpointed(
                    running,
                    0,
                    EsN0Db(6.25),
                    &writer,
                    h,
                    None,
                    || (),
                    synth_frame,
                    |_, _| {
                        if std::mem::take(&mut first) {
                            rx.recv().unwrap();
                        }
                    },
                )
                .unwrap()
            });
            (a.join().unwrap(), b.join().unwrap())
        });
        assert!(a.interrupted && !a.completed);
        assert_eq!(a.counters.frames, stopped.heartbeat_every_frames);
        assert!(b.completed && !b.interrupted);
        assert_eq!(b.counters.frames, running.max_frames);
    }

    fn tempdir() -> gf2_core::test_scratch::Scratch {
        gf2_core::test_scratch::scratch("gf2sim-ck")
    }
}

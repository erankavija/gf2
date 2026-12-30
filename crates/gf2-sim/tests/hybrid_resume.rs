//! Hybrid CPU+GPU checkpoint/resume parity: a sweep interrupted while GPU
//! batches are active drains, flushes a checkpoint, and resumes with every
//! counter equal to an uninterrupted hybrid run. The interrupt is the
//! pipeline's interrupt token, set from the
//! `Scheduler::run_sweep_checkpointed` frame observer at a fixed
//! `(snr_idx, global_frame)`.

#![cfg(feature = "hip")]

use std::num::{NonZeroU64, NonZeroUsize};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use gf2_sim::error::{BuildError, FatalError};
use gf2_sim::snr_checkpoint::{
    checkpoint_path, pipeline_config_hash, pipeline_link, CheckpointReader, CheckpointV5,
    SweepError,
};
use gf2_sim::{EsN0Db, Pipeline, Scheduler, SimulationResults};

mod common;
use common::WATERFALL;

fn sweep(
    points: &[EsN0Db],
    workers: usize,
    max_frames: u64,
    heartbeat: u64,
    dir: &Path,
) -> (Pipeline, Scheduler) {
    let mut pipeline = common::dvb_t2_waterfall_sweep(points, true);
    let config = pipeline.config_mut();
    config.parallelism = NonZeroUsize::new(workers).unwrap();
    config.max_frames = max_frames;
    config.heartbeat_every_frames = heartbeat;
    config.checkpoint_dir = Some(dir.to_path_buf());
    let scheduler = Scheduler::from_pipeline(&pipeline).unwrap();
    assert!(scheduler.gpu_active());
    (pipeline, scheduler)
}

/// Runs the sweep until frame `frame` of point `point` is prepared, and
/// returns that point's checkpoint.
fn interrupt_at(
    pipeline: &Pipeline,
    scheduler: &Scheduler,
    (point, frame): (usize, usize),
) -> CheckpointV5 {
    let interrupt = &pipeline.config().interrupt;
    let partial = scheduler
        .run_sweep_checkpointed(pipeline, false, &|snr_idx, g| {
            if (snr_idx, g) == (point, frame) {
                interrupt.store(true, Ordering::SeqCst);
            }
        })
        .expect("interrupted hybrid sweep");
    assert!(partial.interrupted);
    interrupt.store(false, Ordering::SeqCst);

    let dir = pipeline.config().checkpoint_dir.as_ref().unwrap();
    let link = pipeline_link(pipeline).unwrap();
    CheckpointReader::new(dir, pipeline_config_hash(pipeline), link)
        .load(point)
        .expect("the checkpoint loads")
        .expect("the checkpoint was flushed")
}

fn frames_in_workers(checkpoint: &CheckpointV5) -> Vec<u64> {
    checkpoint
        .worker_states
        .iter()
        .map(|worker| worker.frames_in_worker)
        .collect()
}

#[track_caller]
fn assert_mixed(results: &SimulationResults) {
    let (errors, frames) = results
        .per_point
        .iter()
        .fold((0, 0), |(e, f), p| (e + p.errors, f + p.frames));
    assert!(0 < errors && errors < frames, "{errors} of {frames}");
}

/// The batches in flight at the interrupt commit, so point 0 completes and the
/// sweep stops at the entry of point 1.
#[test]
fn hybrid_sweep_resumes_after_a_completed_point() {
    let dir = common::tempdir("hybres");
    let points = [WATERFALL, EsN0Db(WATERFALL.0 + 0.1)];
    let (pipeline, scheduler) = sweep(&points, 3, 7, 0, dir.path());
    let checkpoint = interrupt_at(&pipeline, &scheduler, (0, 6));
    assert!(checkpoint.completed);
    assert_eq!(frames_in_workers(&checkpoint), [3, 2, 2]);

    let resumed = pipeline.run_checkpointed(true).expect("resumed sweep");
    assert!(!resumed.interrupted);
    let reference = pipeline.run().expect("hybrid reference run");
    assert_mixed(&reference);
    assert_eq!(resumed.results, reference);
}

/// The worker decodes a batch of 16 frames and a batch of one. The interrupt in
/// the first batch stops it between the two.
#[test]
fn hybrid_point_resumes_between_the_batches_of_a_worker() {
    let dir = common::tempdir("hybres");
    let (pipeline, scheduler) = sweep(&[WATERFALL], 1, 17, 0, dir.path());
    let checkpoint = interrupt_at(&pipeline, &scheduler, (0, 4));
    assert!(!checkpoint.completed);
    assert_eq!(checkpoint.frames_completed, 16);
    assert_eq!(frames_in_workers(&checkpoint), [16]);

    let frames_seen = AtomicU64::new(0);
    let resumed = scheduler
        .run_sweep_checkpointed(&pipeline, true, &|_, _| {
            frames_seen.fetch_add(1, Ordering::Relaxed);
        })
        .expect("resumed hybrid sweep");
    assert!(!resumed.interrupted);
    assert_eq!(frames_seen.into_inner(), 1, "the resume runs frame 16 only");

    let reference = pipeline.run().expect("uninterrupted hybrid reference run");
    assert_eq!(reference.per_point[0].frames, 17);
    assert_mixed(&reference);
    assert_eq!(resumed.results, reference);
}

/// An error target sets the chunk to the heartbeat, so the two workers resume
/// at frame 3, within the point, after unequal prefixes.
#[test]
fn two_workers_resume_at_a_later_chunk_of_a_point() {
    let dir = common::tempdir("hybres");
    let (mut pipeline, scheduler) = sweep(&[WATERFALL], 2, 7, 3, dir.path());
    pipeline.config_mut().target_errors = 7;
    let checkpoint = interrupt_at(&pipeline, &scheduler, (0, 0));
    assert!(!checkpoint.completed);
    assert_eq!(frames_in_workers(&checkpoint), [2, 1]);

    let frames_seen = Mutex::new(Vec::new());
    let resumed = scheduler
        .run_sweep_checkpointed(&pipeline, true, &|_, g| frames_seen.lock().unwrap().push(g))
        .expect("resumed hybrid sweep");
    let mut frames_seen = frames_seen.into_inner().unwrap();
    frames_seen.sort_unstable();
    assert_eq!(frames_seen, [3, 4, 5, 6]);

    let reference = pipeline.run().expect("uninterrupted hybrid reference run");
    assert_eq!(reference.per_point[0].frames, 7);
    assert_mixed(&reference);
    assert_eq!(resumed.results, reference);
}

/// The batch of the first heartbeat round falls back to the CPU and the resumed
/// tail decodes on the device, as in the uninterrupted run.
#[test]
fn checkpointed_fallback_reproduces_uninterrupted_result_columns() {
    let dir = common::tempdir("hybres");
    let (mut pipeline, scheduler) = sweep(&[WATERFALL], 1, 17, 16, dir.path());
    pipeline.config_mut().inject_gpu_oom_modulus = NonZeroU64::new(32);
    let checkpoint = interrupt_at(&pipeline, &scheduler, (0, 4));
    assert!(!checkpoint.completed);
    assert_eq!(checkpoint.frames_completed, 16);
    let stage = pipeline
        .stages()
        .iter()
        .find_map(|stage| {
            stage
                .stage_as_any()?
                .downcast_ref::<gf2_sim::gpu::ldpc_bp::GpuLdpcBp>()
        })
        .expect("preset GPU LDPC stage");
    // The fallback reports the iteration cap for each frame.
    let cap = stage.max_iterations() as u64;
    assert_eq!(checkpoint.total_iterations, 16 * cap);

    let seed = pipeline.config().seed;
    for (workers, seed) in [(2, seed), (1, seed + 1)] {
        let other = Scheduler::new(NonZeroUsize::new(workers).unwrap(), true, seed).unwrap();
        assert!(other.gpu_active());
        assert_ne!(
            other.checkpoint_hash(&pipeline),
            scheduler.checkpoint_hash(&pipeline)
        );
    }
    // Completed CPU/GPU batches in the prefix are aligned, so only the
    // effective routing identity can reject a CPU-degraded scheduler here.
    let degraded = Scheduler::new(NonZeroUsize::MIN, false, seed).unwrap();
    let before = std::fs::read(checkpoint_path(dir.path(), 0)).unwrap();
    let error = degraded
        .run_sweep_checkpointed(&pipeline, true, &|_, _| {
            panic!("cross-route resume ran a frame")
        })
        .unwrap_err();
    assert!(
        matches!(&error, SweepError::Load(FatalError::BuildError(
            BuildError::ConfigHashMismatch { loaded, expected }
        )) if *loaded == scheduler.checkpoint_hash(&pipeline)
            && *expected == degraded.checkpoint_hash(&pipeline)),
        "{error}"
    );
    assert_eq!(
        before,
        std::fs::read(checkpoint_path(dir.path(), 0)).unwrap()
    );

    let resumed = pipeline
        .run_checkpointed(true)
        .expect("resume with the same fallback schedule");
    assert!(!resumed.interrupted);
    let reference = pipeline.run().expect("uninterrupted scheduler fallback");
    assert_eq!(reference.per_point[0].frames, 17);
    assert_mixed(&reference);
    assert!(reference.per_point[0].total_iterations < 17 * cap);
    assert_eq!(resumed.results, reference);
}

//! Checkpoints of pipelines assembled from a caller's own stages: a resume
//! continues only the sweep of the same link.

use std::error::Error;
use std::num::NonZeroUsize;
use std::path::Path;
use std::sync::atomic::Ordering;

use rand::Rng as _;

use gf2_coding::simulation::LinkIdentity;
use gf2_sim::graph::Chain;
use gf2_sim::parallel::{FrameOutcome, WorkerCtx};
use gf2_sim::snr_checkpoint::{
    checkpoint_path, pipeline_config_hash, pipeline_link, run_sweep_checkpointed, CheckpointWriter,
    SweepRun,
};
use gf2_sim::stage::{erase, BatchSize, ExecutionClass, Stage};
use gf2_sim::{EsN0Db, Pipeline, PipelineConfig, Scheduler, StageError, TopologyExecutor};

/// Noisy samples of one bit sent `REPEATS` times.
#[derive(Clone)]
struct Samples(Vec<f64>);

#[derive(Clone)]
struct Decision(bool);

impl BatchSize for Samples {
    fn batch_size(&self) -> usize {
        1
    }
}

impl BatchSize for Decision {
    fn batch_size(&self) -> usize {
        1
    }
}

const REPEATS: usize = 5;

/// Decides a repeated bit from the sum of its first `combined` samples.
struct RepetitionDecoder {
    combined: usize,
}

impl Stage<Samples, Decision> for RepetitionDecoder {
    type Scratch = ();
    type CpuFallback = Self;

    fn process(&self, input: &Samples, _: &mut ()) -> Result<Decision, StageError> {
        Ok(Decision(input.0[..self.combined].iter().sum::<f64>() < 0.0))
    }

    fn execution_class(&self) -> ExecutionClass {
        ExecutionClass::CpuOnly
    }
}

fn config() -> PipelineConfig {
    PipelineConfig {
        seed: 0xDB63,
        es_n0_points_db: vec![EsN0Db(0.0)],
        target_errors: 0,
        max_frames: 200,
        heartbeat_every_frames: 50,
        checkpoint_dir: None,
        tracing_log_path: None,
        parallelism: NonZeroUsize::new(2).unwrap(),
        gpu_enabled: false,
        strict_gpu: false,
        diagnostic_dump_dir: None,
        inject_gpu_oom_modulus: None,
        interrupt: Default::default(),
    }
}

fn decoder_chain(combined: usize) -> Chain {
    let mut chain = Chain::new().with_config(config());
    chain.add(erase(RepetitionDecoder { combined }));
    chain
}

fn pipeline(combined: usize) -> Pipeline {
    let link = LinkIdentity::new(
        format!("repetition n={REPEATS}").parse().unwrap(),
        "uniform noise".parse().unwrap(),
        format!("sum combined={combined}").parse().unwrap(),
    );
    decoder_chain(combined).with_link(link).build().unwrap()
}

/// Sweeps `pipeline` with checkpoints in `dir`.
fn sweep(
    pipeline: &Pipeline,
    dir: &Path,
    resume: bool,
    on_heartbeat: impl FnMut(usize, u64),
) -> Result<SweepRun, Box<dyn Error>> {
    let writer = CheckpointWriter::new(dir, pipeline_link(pipeline)?)?;
    let scheduler = Scheduler::new(NonZeroUsize::MIN, false, 0)?;
    let scheduler = &scheduler;
    Ok(run_sweep_checkpointed(
        pipeline.config(),
        &writer,
        pipeline_config_hash(pipeline),
        resume,
        |_, _| {
            let frame = move |_: usize, ctx: &mut WorkerCtx, (): &mut ()| {
                let samples = (0..REPEATS)
                    .map(|_| 1.0 + 4.0 * (ctx.rng_mut().random::<f64>() - 0.5))
                    .collect();
                let decided =
                    TopologyExecutor::run(pipeline, scheduler, Box::new(Samples(samples)))
                        .unwrap()
                        .into_single()
                        .unwrap();
                let errored = decided.as_any().downcast_ref::<Decision>().unwrap().0;
                FrameOutcome {
                    errored,
                    iterations: 1,
                    info_bits: 1,
                    bit_errors: u64::from(errored),
                    extra: (),
                }
            };
            (|| (), frame)
        },
        |_, _, _| {},
        on_heartbeat,
    )?)
}

/// Sweeps `pipeline` up to its first heartbeat and returns the checkpoint.
fn interrupted_sweep(pipeline: &Pipeline, dir: &Path) -> String {
    let interrupt = &pipeline.config().interrupt;
    let run = sweep(pipeline, dir, false, |_, _| {
        interrupt.store(true, Ordering::SeqCst);
    })
    .unwrap();
    interrupt.store(false, Ordering::SeqCst);
    assert!(run.interrupted);
    std::fs::read_to_string(checkpoint_path(dir, 0)).unwrap()
}

/// Asserts that `pipeline` refuses the checkpoint in `dir`, names `parts` and
/// leaves the file as it is.
#[track_caller]
fn assert_refused(pipeline: &Pipeline, dir: &Path, parts: &[&str]) {
    let path = checkpoint_path(dir, 0);
    let before = std::fs::read_to_string(&path).unwrap();
    let message = match sweep(pipeline, dir, true, |_, _| {}) {
        Ok(run) => panic!("the sweep continued the checkpoint: {run:?}"),
        Err(error) => error.to_string(),
    };
    for part in parts {
        assert!(message.contains(part), "{part:?} missing in {message:?}");
    }
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
}

#[test]
fn a_custom_pipeline_resumes_its_own_checkpoint() {
    let dir = gf2_core::test_scratch::scratch("gf2sim-custom-same");
    let reference = sweep(&pipeline(3), &dir.path().join("whole"), false, |_, _| {}).unwrap();
    let counters = &reference.per_point[0].counters;
    assert!(0 < counters.errors && counters.errors < counters.frames);

    interrupted_sweep(&pipeline(3), dir.path());
    let resumed = sweep(&pipeline(3), dir.path(), true, |_, _| {}).unwrap();
    assert_eq!(resumed, reference);
}

#[test]
fn a_custom_pipeline_refuses_the_checkpoint_of_another_decoder() {
    let dir = gf2_core::test_scratch::scratch("gf2sim-custom-other");
    interrupted_sweep(&pipeline(1), dir.path());
    assert_refused(&pipeline(5), dir.path(), &["combined=1", "combined=5"]);
}

#[test]
fn a_custom_pipeline_refuses_a_checkpoint_without_a_link() {
    let dir = gf2_core::test_scratch::scratch("gf2sim-custom-none");
    let written = interrupted_sweep(&pipeline(3), dir.path());
    let mut stored: serde_json::Value = serde_json::from_str(&written).unwrap();
    stored["payload"]["link"] = serde_json::Value::Null;
    std::fs::write(checkpoint_path(dir.path(), 0), stored.to_string()).unwrap();
    assert_refused(
        &pipeline(3),
        dir.path(),
        &["records no link", "snr_0000.json"],
    );
}

#[test]
fn a_custom_pipeline_without_a_link_writes_no_checkpoint() {
    let root = gf2_core::test_scratch::scratch("gf2sim-custom-unlinked");
    let dir = root.path().join("checkpoints");
    let unlinked = decoder_chain(3).build().unwrap();
    for resume in [false, true] {
        let message = match sweep(&unlinked, &dir, resume, |_, _| {}) {
            Ok(run) => panic!("the sweep ran without a link: {run:?}"),
            Err(error) => error.to_string(),
        };
        assert!(message.contains("Chain::with_link"), "{message:?}");
        assert!(!dir.exists());
    }
}

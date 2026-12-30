//! A coding sweep must return control to the caller while a second campaign
//! sharing its interrupt token still has an unflushed chunk.

use std::path::Path;
use std::process::Command;
use std::sync::atomic::Ordering;
use std::sync::{mpsc, Mutex};

use gf2_coding::simulation::{
    LinkIdentity, SimulationConfig, SimulationError, SimulationResult, SimulationRunner,
};
use gf2_coding::EbN0Db;
use gf2_sim::parallel::FrameOutcome;
use gf2_sim::snr_checkpoint::{
    config_hash, run_snr_point_checkpointed, CheckpointReader, CheckpointV5, CheckpointWriter,
    CheckpointedRun,
};
use gf2_sim::PipelineConfig;

/// The link of both campaigns.
fn synthetic_link() -> LinkIdentity {
    let part = |text: &str| text.parse().unwrap();
    LinkIdentity::new(part("synthetic"), part("none"), part("synthetic"))
}

fn configs(root: &Path) -> (SimulationConfig, PipelineConfig) {
    let coding = SimulationConfig {
        link: Some(synthetic_link()),
        eb_n0_points_db: vec![EbN0Db(0.0), EbN0Db(1.0)],
        min_errors: 2,
        max_frames: 5,
        checkpoint_dir: Some(root.join("coding")),
        ..SimulationConfig::quick_test()
    };
    let mut sim = PipelineConfig::from_simulation_config(&coding, 1.0, 1);
    sim.checkpoint_dir = Some(root.join("sim"));
    (coding, sim)
}

fn run_sim(
    sim: &PipelineConfig,
    resume: Option<CheckpointV5>,
    observe: impl Fn(usize) + Sync,
) -> CheckpointedRun {
    let writer =
        CheckpointWriter::new(sim.checkpoint_dir.as_ref().unwrap(), synthetic_link()).unwrap();
    run_snr_point_checkpointed(
        sim,
        0,
        sim.es_n0_points_db[0],
        &writer,
        config_hash(sim),
        resume,
        || (),
        |frame, _, _| {
            observe(frame);
            FrameOutcome {
                errored: false,
                iterations: frame as u64 + 1,
                info_bits: 1,
                bit_errors: 0,
                extra: (),
            }
        },
        |_, _| panic!("heartbeats disabled"),
    )
    .unwrap()
}

fn point(db: EbN0Db, n: usize) -> SimulationResult {
    SimulationResult::from_coded_counts(db, n, 0, n, 0, n, None)
}

fn interrupt_both(coding: &SimulationConfig, sim: &PipelineConfig) {
    std::thread::scope(|scope| {
        let (started, running) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let wait = Mutex::new(wait);
        let worker = scope.spawn(move || {
            run_sim(sim, None, |frame| {
                if frame == 0 {
                    started.send(()).unwrap();
                    wait.lock().unwrap().recv().unwrap();
                }
            })
        });

        running.recv().unwrap();
        let result = SimulationRunner::run_points(coding, |index, db, _| {
            assert_eq!(index, 0);
            coding.interrupt.store(true, Ordering::SeqCst);
            point(db, coding.max_frames)
        });
        release.send(()).unwrap();
        let run = worker.join().unwrap();
        assert!(matches!(result, Err(SimulationError::Interrupted)));
        assert!(coding.interrupt.load(Ordering::SeqCst));
        assert!(run.interrupted);
        assert!(!run.completed);
    });
}

#[test]
fn shared_interrupt_flushes_both_campaigns() {
    const CHILD: &str = "GF2_SHARED_INTERRUPT_CHILD";
    if let Some(dir) = std::env::var_os(CHILD) {
        let (coding, sim) = configs(Path::new(&dir));
        interrupt_both(&coding, &sim);
        return;
    }

    // The parent can inspect both directories even if a runner exits the process.
    let root = gf2_core::test_scratch::scratch("shared-interrupt");
    let status = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "shared_interrupt_flushes_both_campaigns"])
        .env(CHILD, root.path())
        .status()
        .unwrap();
    let (coding, sim) = configs(root.path());
    let dir = coding.checkpoint_dir.as_ref().unwrap();
    assert!(dir.join("snr_0000.json").is_file());
    assert!(!dir.join("snr_0001.json").exists());
    // With no heartbeat and zero errors, the first two-frame chunk can
    // persist only through the interrupt flush.
    let saved = CheckpointReader::new(
        sim.checkpoint_dir.as_ref().unwrap(),
        config_hash(&sim),
        synthetic_link(),
    )
    .load(0)
    .unwrap()
    .unwrap_or_else(|| panic!("missing gf2-sim interrupt checkpoint (child {status})"));
    assert_eq!(saved.frames_completed, sim.target_errors);
    assert!(!saved.completed);
    assert!(status.success(), "{status}");

    let (fresh_coding, fresh_sim) = configs(&root.path().join("fresh"));
    let expected =
        SimulationRunner::run_points(&fresh_coding, |_, db, _| point(db, fresh_coding.max_frames))
            .unwrap();
    let mut ran = Vec::new();
    let resumed = SimulationRunner::run_points(&coding, |i, db, _| {
        ran.push(i);
        point(db, coding.max_frames)
    })
    .unwrap();
    assert_eq!(ran, [1]);
    assert_eq!(resumed.to_csv(true), expected.to_csv(true));

    let frames = Mutex::new(Vec::new());
    let resumed = run_sim(&sim, Some(saved), |frame| {
        frames.lock().unwrap().push(frame)
    });
    assert_eq!(frames.into_inner().unwrap(), [2, 3, 4]);
    assert_eq!(resumed, run_sim(&fresh_sim, None, |_| {}));
}

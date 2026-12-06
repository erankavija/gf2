//! Interrupt-and-resume of a checkpointed sequential sweep in a subprocess:
//! `sim_checkpoint_helper` is run to completion, then run again, interrupted
//! and resumed, and the resumed run's `results.csv` must equal the
//! uninterrupted one byte for byte.
//! An interrupted sweep exits its process, so every case runs in a child.
#![cfg(feature = "sim-observability")]

use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

fn helper(dir: &Path, args: &[&str]) -> Option<i32> {
    Command::new(env!("CARGO_BIN_EXE_sim_checkpoint_helper"))
        .arg(dir)
        .args(args)
        .status()
        .expect("spawn the helper")
        .code()
}

fn checkpoint_completed(dir: &Path, index: usize) -> Option<bool> {
    let bytes = fs::read(dir.join(format!("snr_{index:04}.json"))).ok()?;
    let row: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    Some(row["completed"].as_bool().unwrap())
}

/// The token is set from another thread during the third frame of point 1.
/// Without a heartbeat, point 1 finishes and the sweep stops before point 2;
/// with one, point 1 stops at once and its partial checkpoint is flushed.
/// Every point finished before the stop is in the checkpoints and the CSV,
/// and the resumed sweep reproduces the uninterrupted one.
fn assert_interrupt_keeps_finished_points(heartbeat: bool) {
    let mode: &[&str] = if heartbeat { &[] } else { &["--no-heartbeat"] };
    let root = tempfile::tempdir().unwrap();
    let (reference, dir) = (root.path().join("ref"), root.path().join("run"));
    assert_eq!(helper(&reference, mode), Some(0));
    let expected = fs::read_to_string(reference.join("results.csv")).unwrap();

    let interrupt = [mode, &["--interrupt-in-point", "1"]].concat();
    assert_eq!(helper(&dir, &interrupt), Some(1));
    let finished = if heartbeat { 1 } else { 2 };
    for index in 0..finished {
        assert_eq!(
            checkpoint_completed(&dir, index),
            Some(true),
            "point {index}"
        );
    }
    let partial = checkpoint_completed(&dir, finished);
    assert_eq!(partial, heartbeat.then_some(false));
    assert_eq!(checkpoint_completed(&dir, 2), None);
    let rows = fs::read_to_string(dir.join("results.csv")).unwrap();
    let expected_rows: Vec<_> = expected.lines().take(1 + finished).collect();
    assert_eq!(rows.lines().collect::<Vec<_>>(), expected_rows);

    assert_eq!(helper(&dir, mode), Some(0));
    assert_eq!(
        fs::read_to_string(dir.join("results.csv")).unwrap(),
        expected
    );
}

#[test]
fn interrupt_without_heartbeat_finishes_the_point_and_resumes_exactly() {
    assert_interrupt_keeps_finished_points(false);
}

#[test]
fn interrupt_with_heartbeat_flushes_the_point_and_resumes_exactly() {
    assert_interrupt_keeps_finished_points(true);
}

#[test]
#[ignore = "slow: reference run, interrupted run and resumed run of the checkpoint helper"]
fn test_resume_after_interrupt() {
    let helper_bin = Path::new(env!("CARGO_BIN_EXE_sim_checkpoint_helper"));

    let tmpdir = tempfile::tempdir().unwrap();
    let ref_dir = tmpdir.path().join("ref");
    let resume_dir = tmpdir.path().join("resume");
    std::fs::create_dir_all(&ref_dir).unwrap();
    std::fs::create_dir_all(&resume_dir).unwrap();

    let ref_status = Command::new(helper_bin)
        .arg(&ref_dir)
        .status()
        .unwrap_or_else(|e| panic!("failed to spawn helper: {e}"));
    assert!(
        ref_status.success(),
        "reference run did not exit with code 0: {ref_status}"
    );
    let ref_csv = std::fs::read(ref_dir.join("results.csv"))
        .expect("reference results.csv must exist after successful run");

    let mut child = Command::new(helper_bin)
        .arg(&resume_dir)
        .arg("--throttle")
        .spawn()
        .unwrap_or_else(|e| panic!("failed to spawn helper: {e}"));

    let pid = child.id();

    // The helper writes snr_0000.json after every 5 frames; a helper that
    // never writes it is ended by the runner's limits.
    let ckpt_file = resume_dir.join("snr_0000.json");
    while !ckpt_file.exists() {
        if let Some(status) = child.try_wait().expect("poll the helper") {
            panic!(
                "helper exited ({status}) before SIGINT; checkpoint present: {}",
                ckpt_file.exists()
            );
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    let kill_status = Command::new("kill")
        .args(["-INT", &pid.to_string()])
        .status()
        .unwrap_or_else(|e| panic!("failed to send SIGINT: {e}"));
    assert!(
        kill_status.success(),
        "kill -INT returned non-zero: {kill_status}"
    );

    let interrupted_status = child.wait().expect("failed to wait for interrupted helper");
    assert_eq!(
        interrupted_status.code(),
        Some(1),
        "interrupted helper must exit with code 1, got: {interrupted_status}"
    );

    assert!(
        ckpt_file.exists(),
        "partial checkpoint must persist after SIGINT"
    );

    let resume_status = Command::new(helper_bin)
        .arg(&resume_dir)
        .status()
        .unwrap_or_else(|e| panic!("failed to spawn resumed helper: {e}"));
    assert!(
        resume_status.success(),
        "resumed run must exit with code 0, got: {resume_status}"
    );

    let resume_csv = std::fs::read(resume_dir.join("results.csv"))
        .expect("resume results.csv must exist after resumed run");
    assert_eq!(
        ref_csv, resume_csv,
        "resumed results.csv must be byte-identical to the reference run"
    );
}

/// Selects the child half of [`set_token_admits_no_uncoded_point`].
const UNCODED_CHILD: &str = "GF2_UNCODED_INTERRUPT_CHILD";

/// An uncoded sweep whose token is set before it starts admits no point: the
/// child exits with status 1 before its channel, which panics, is called.
#[test]
fn set_token_admits_no_uncoded_point() {
    use gf2_coding::simulation::{ChannelModel, SimulationConfig, SimulationRunner};
    use gf2_coding::{EbN0Db, Llr};
    use rand::SeedableRng as _;

    struct UnusedChannel;
    impl ChannelModel for UnusedChannel {
        fn transmit_and_demodulate<R: rand::Rng>(
            &self,
            _: &gf2_core::BitVec,
            eb_n0_db: EbN0Db,
            _: f64,
            _: &mut R,
        ) -> Vec<Llr> {
            panic!("admitted the point at {eb_n0_db:?}")
        }
    }

    if std::env::var_os(UNCODED_CHILD).is_some() {
        let config = SimulationConfig::quick_test();
        config
            .interrupt
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let mut rng = rand::rngs::StdRng::seed_from_u64(1);
        SimulationRunner::run_uncoded_ber_with_channel(&UnusedChannel, &config, &mut rng);
        return;
    }
    let status = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "set_token_admits_no_uncoded_point"])
        .env(UNCODED_CHILD, "1")
        .status()
        .expect("spawn the child test");
    assert_eq!(status.code(), Some(1), "{status}");
}

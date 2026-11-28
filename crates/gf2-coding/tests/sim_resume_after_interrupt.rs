//! Interrupt-and-resume of a checkpointed simulation run in a subprocess:
//! `sim_checkpoint_helper` is run to completion, then run again, stopped with
//! SIGINT after its first checkpoint and resumed, and the resumed run's
//! `results.csv` must equal the uninterrupted one byte for byte.
#![cfg(feature = "sim-observability")]

use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

#[test]
#[ignore = "slow: subprocess SIGINT timing may exceed 5 s on slow hosts"]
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
        .spawn()
        .unwrap_or_else(|e| panic!("failed to spawn helper: {e}"));

    let pid = child.id();

    // The helper writes snr_0000.json after every 5 frames.
    let ckpt_file = resume_dir.join("snr_0000.json");
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if ckpt_file.exists() {
            break;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            panic!(
                "timed out waiting for heartbeat checkpoint in {}",
                resume_dir.display()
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

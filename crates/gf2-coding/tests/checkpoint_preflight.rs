//! A bad later checkpoint must be reported before a sweep changes any point.
#![cfg(feature = "sim-observability")]

use gf2_coding::simulation::{SimulationConfig, SimulationResult, SimulationRunner};
use gf2_coding::EbN0Db;
use std::fs;
use std::path::Path;

const HASH: &str = "blake3:40bf75111e0ac70f1dfe85f0cdc281583011c517c0202fef4c57217570c9509e";

fn config(dir: &Path) -> SimulationConfig {
    SimulationConfig {
        checkpoint_dir: Some(dir.to_owned()),
        eb_n0_points_db: vec![EbN0Db(1.3), EbN0Db(-0.0)],
        min_errors: 3,
        max_frames: 50,
        max_decoder_iterations: 7,
        rng_seed: Some(42),
        ..SimulationConfig::quick_test()
    }
}

fn point(db: EbN0Db) -> SimulationResult {
    SimulationResult::from_coded_counts(db, 100, 2, 50, 1, 150, 200)
}

#[test]
fn invalid_later_point_precedes_any_work_or_writes() {
    for invalid in [b"{".as_slice(), b"\xff"] {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = config(dir.path());
        drop(SimulationRunner::run_points(&cfg, |_, db, _| point(db)));
        let first = dir.path().join("snr_0000.json");
        let later = dir.path().join("snr_0001.json");
        fs::remove_file(&first).unwrap();
        fs::write(&later, invalid).unwrap();
        let output = dir.path().join("out.csv");
        let trace = dir.path().join("trace.jsonl");
        cfg.output_path = Some(output.clone());
        cfg.tracing_log_path = Some(trace.clone());

        let mut calls = 0;
        drop(SimulationRunner::run_points(&cfg, |_, db, _| {
            calls += 1;
            point(db)
        }));
        assert_eq!(calls, 0);
        assert_eq!(fs::read(later).unwrap(), invalid);
        assert!(!first.exists());
        assert!(!output.exists());
        assert!(!trace.exists());
    }
}

#[test]
fn existing_bytes_resume_and_only_a_missing_point_runs() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path());
    let marker = dir.path().join("config_hash.txt");
    let first = dir.path().join("snr_0000.json");
    let checkpoint = format!(
        r#"{{
  "snr_index": 0,
  "eb_n0_db": 1.3,
  "frames_completed": 50,
  "errors_accumulated": 1,
  "total_iterations": 150,
  "total_queries": 200,
  "total_bits": 100,
  "total_bit_errors": 2,
  "frames_target": 50,
  "errors_target": 3,
  "completed": true,
  "config_hash": "{HASH}"
}}"#
    );
    fs::write(&marker, HASH).unwrap();
    fs::write(&first, &checkpoint).unwrap();
    let mut ran = Vec::new();
    drop(SimulationRunner::run_points(&cfg, |i, db, _| {
        ran.push(i);
        point(db)
    }));
    assert_eq!(ran, [1]);
    fs::remove_file(&marker).unwrap();
    fs::remove_file(&first).unwrap();
    ran.clear();
    drop(SimulationRunner::run_points(&cfg, |i, db, _| {
        ran.push(i);
        point(db)
    }));
    assert_eq!(ran, [0]);
    assert_eq!(fs::read_to_string(marker).unwrap(), HASH);
    assert_eq!(fs::read_to_string(first).unwrap(), checkpoint);
}

#[test]
fn unreadable_point_is_not_missing() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path());
    let later = dir.path().join("snr_0001.json");
    // A directory cannot be read as a checkpoint, even by privileged test runners.
    fs::create_dir(&later).unwrap();
    fs::write(dir.path().join("config_hash.txt"), HASH).unwrap();
    let mut ran = Vec::new();
    drop(SimulationRunner::run_points(&cfg, |i, db, _| {
        ran.push(i);
        point(db)
    }));
    assert!(ran.is_empty());
    assert!(!dir.path().join("snr_0000.json").exists());
    assert!(later.is_dir());
}

#[test]
fn later_point_uses_the_validated_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path());
    drop(SimulationRunner::run_points(&cfg, |_, db, _| point(db)));
    fs::remove_file(dir.path().join("snr_0000.json")).unwrap();
    let later = dir.path().join("snr_0001.json");
    let mut ran = Vec::new();
    drop(SimulationRunner::run_points(&cfg, |i, db, _| {
        ran.push(i);
        if i == 0 {
            fs::remove_file(&later).unwrap();
        }
        point(db)
    }));
    assert_eq!(ran, [0]);
    assert!(!later.exists());
}

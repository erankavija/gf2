//! A bad later checkpoint must be reported before a sweep changes any point.
#![cfg(feature = "sim-observability")]

use gf2_coding::checkpoint::{ConfigHash, HashAlgorithm};
use gf2_coding::simulation::{
    SimulationConfig, SimulationError, SimulationResult, SimulationRunner,
};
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
        SimulationRunner::run_points(&cfg, |_, db, _| point(db)).unwrap();
        let first = dir.path().join("snr_0000.json");
        let later = dir.path().join("snr_0001.json");
        fs::remove_file(&first).unwrap();
        fs::write(&later, invalid).unwrap();
        let output = dir.path().join("out.csv");
        let trace = dir.path().join("trace.jsonl");
        cfg.output_path = Some(output.clone());
        cfg.tracing_log_path = Some(trace.clone());

        let mut calls = 0;
        let error = SimulationRunner::run_points(&cfg, |_, db, _| {
            calls += 1;
            point(db)
        })
        .unwrap_err();
        assert_eq!(calls, 0);
        assert!(std::error::Error::source(&error).is_some());
        assert!(error.to_string().contains(&later.display().to_string()));
        match error {
            SimulationError::InvalidCheckpoint { path, .. } => assert_eq!(path, later),
            SimulationError::Io { path, source } => {
                assert_eq!(path, later);
                assert_eq!(source.kind(), std::io::ErrorKind::InvalidData);
            }
            e => panic!("{e}"),
        }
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
    SimulationRunner::run_points(&cfg, |i, db, _| {
        ran.push(i);
        point(db)
    })
    .unwrap();
    assert_eq!(ran, [1]);
    fs::remove_file(&marker).unwrap();
    fs::remove_file(&first).unwrap();
    ran.clear();
    SimulationRunner::run_points(&cfg, |i, db, _| {
        ran.push(i);
        point(db)
    })
    .unwrap();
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
    let error = SimulationRunner::run_points(&cfg, |i, db, _| {
        ran.push(i);
        point(db)
    })
    .unwrap_err();
    assert!(matches!(error, SimulationError::Io { path, .. } if path == later));
    assert!(ran.is_empty());
    assert!(!dir.path().join("snr_0000.json").exists());
    assert!(later.is_dir());
}

#[test]
fn later_point_uses_the_validated_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path());
    SimulationRunner::run_points(&cfg, |_, db, _| point(db)).unwrap();
    fs::remove_file(dir.path().join("snr_0000.json")).unwrap();
    let later = dir.path().join("snr_0001.json");
    let mut ran = Vec::new();
    SimulationRunner::run_points(&cfg, |i, db, _| {
        ran.push(i);
        if i == 0 {
            fs::remove_file(&later).unwrap();
        }
        point(db)
    })
    .unwrap();
    assert_eq!(ran, [0]);
    assert!(!later.exists());
}

#[test]
fn missing_marker_is_not_rebuilt_over_invalid_data() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path());
    let marker = dir.path().join("config_hash.txt");
    let later = dir.path().join("snr_0001.json");
    fs::write(&later, "{").unwrap();
    let error = SimulationRunner::run_points(&cfg, |_, _, _| unreachable!()).unwrap_err();
    assert!(matches!(error, SimulationError::InvalidCheckpoint { path, .. } if path == later));
    assert!(!marker.exists());
    fs::write(&marker, "broken").unwrap();
    let error = SimulationRunner::run_points(&cfg, |_, _, _| unreachable!()).unwrap_err();
    assert!(matches!(error, SimulationError::InvalidCheckpoint { path, .. } if path == marker));
    assert_eq!(fs::read_to_string(marker).unwrap(), "broken");
}

#[test]
fn mismatches_report_both_identities_before_any_write() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path());
    SimulationRunner::run_points(&cfg, |_, db, _| point(db)).unwrap();
    let marker = dir.path().join("config_hash.txt");
    let first = dir.path().join("snr_0000.json");
    let later = dir.path().join("snr_0001.json");
    fs::remove_file(&first).unwrap();
    let other = ConfigHash::new(HashAlgorithm::Blake3, [0; 32]);
    let expected_hash = HASH.parse::<ConfigHash>().unwrap();
    for file in [&marker, &later] {
        let bytes = fs::read_to_string(file).unwrap();
        let mismatched = bytes.replace(HASH, &other.to_string());
        fs::write(file, &mismatched).unwrap();
        let error = SimulationRunner::run_points(&cfg, |_, _, _| unreachable!()).unwrap_err();
        assert!(
            matches!(error, SimulationError::ConfigHashMismatch { path, loaded, expected }
            if path == *file && loaded == other && expected == expected_hash)
        );
        assert_eq!(fs::read_to_string(file).unwrap(), mismatched);
        assert!(!first.exists());
        fs::write(file, bytes).unwrap();
    }
}

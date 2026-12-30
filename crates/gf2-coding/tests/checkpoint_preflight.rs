//! A bad later checkpoint must be reported before a sweep changes any point.
#![cfg(feature = "sim-observability")]

use gf2_coding::checkpoint::{ConfigHash, HashAlgorithm};
use gf2_coding::simulation::{
    LinkIdentity, SimulationConfig, SimulationError, SimulationResult, SimulationRunner,
};
use gf2_coding::EbN0Db;
use std::fs;
use std::path::Path;

const HASH: &str = "blake3:e5c74b40ee0601f43681844c5dafd7e7f9bae4eef6a707223146783fcb27dc63";

fn link() -> LinkIdentity {
    LinkIdentity::new(
        "synthetic".parse().unwrap(),
        "bpsk awgn".parse().unwrap(),
        "synthetic".parse().unwrap(),
    )
}

/// The content of `config_hash.txt` for [`config`].
fn marker_text() -> String {
    format!("{HASH}\n{}\n", link().with_max_iterations(7))
}

fn config(dir: &Path) -> SimulationConfig {
    SimulationConfig {
        checkpoint_dir: Some(dir.to_owned()),
        eb_n0_points_db: vec![EbN0Db(1.3), EbN0Db(-0.0)],
        min_errors: 3,
        max_frames: 50,
        max_decoder_iterations: 7,
        link: Some(link()),
        rng_seed: Some(42),
        ..SimulationConfig::quick_test()
    }
}

fn point(db: EbN0Db) -> SimulationResult {
    SimulationResult::from_coded_counts(db, 100, 2, 50, 1, 150, Some(200))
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

fn point_file() -> String {
    format!(
        r#"{{
  "snr_index": 0,
  "eb_n0_db": 1.3,
  "frames_completed": 50,
  "errors_accumulated": 1,
  "total_iterations": 150,
  "decoder_queries": 200,
  "total_bits": 100,
  "total_bit_errors": 2,
  "frames_target": 50,
  "errors_target": 3,
  "completed": true,
  "config_hash": "{HASH}",
  "link": "{}"
}}"#,
        link().with_max_iterations(7)
    )
}

#[test]
fn existing_bytes_resume_and_only_a_missing_point_runs() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path());
    let marker = dir.path().join("config_hash.txt");
    let first = dir.path().join("snr_0000.json");
    let checkpoint = point_file();
    fs::write(&marker, marker_text()).unwrap();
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
    assert_eq!(fs::read_to_string(marker).unwrap(), marker_text());
    assert_eq!(fs::read_to_string(first).unwrap(), checkpoint);
}

#[test]
fn unreadable_point_is_not_missing() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path());
    let later = dir.path().join("snr_0001.json");
    // A directory cannot be read as a checkpoint, even by privileged test runners.
    fs::create_dir(&later).unwrap();
    fs::write(dir.path().join("config_hash.txt"), marker_text()).unwrap();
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

#[test]
fn legacy_query_totals_are_refused_before_resume() {
    for completed in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let cfg = config(dir.path());
        let later = dir.path().join("snr_0001.json");
        let first = dir.path().join("snr_0000.json");
        let marker = dir.path().join("config_hash.txt");
        let mut old: serde_json::Value =
            serde_json::from_str(&point_file().replace("decoder_queries", "total_queries"))
                .unwrap();
        old["snr_index"] = 1.into();
        old["completed"] = completed.into();
        if !completed {
            old["frames_completed"] = 1.into();
        }
        let bytes = serde_json::to_vec_pretty(&old).unwrap();
        fs::write(&later, &bytes).unwrap();
        fs::write(&marker, marker_text()).unwrap();
        let error = SimulationRunner::run_points(&cfg, |_, _, _| unreachable!()).unwrap_err();
        assert!(
            matches!(error, SimulationError::InvalidCheckpoint { ref path, .. } if path == &later)
        );
        assert!(error.to_string().contains("decoder_queries"));
        assert!(!first.exists());
        assert_eq!(fs::read(&later).unwrap(), bytes);
        assert_eq!(fs::read_to_string(&marker).unwrap(), marker_text());
    }
}

#[test]
fn query_presence_survives_checkpoint_and_csv_resume() {
    for expected in [None, Some(0.0), Some(2.0)] {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = config(dir.path());
        let csv = dir.path().join("curve.csv");
        cfg.output_path = Some(csv.clone());
        let fresh = SimulationRunner::run_points(&cfg, |_, db, _| {
            let mut result = point(db);
            result.avg_queries_per_bit = expected;
            result
        })
        .unwrap();
        let first = dir.path().join("snr_0000.json");
        let stored: serde_json::Value = serde_json::from_slice(&fs::read(&first).unwrap()).unwrap();
        assert_eq!(
            stored.get("decoder_queries"),
            Some(&serde_json::json!(expected.map(|q| (q * 100.0) as usize)))
        );
        let rows = fs::read(&csv).unwrap();
        for index in 0..2 {
            fs::remove_file(dir.path().join(format!("snr_{index:04}.json"))).unwrap();
            let recovered = SimulationRunner::run_points(&cfg, |_, _, _| unreachable!()).unwrap();
            assert_eq!(recovered.to_json(), fresh.to_json());
            assert_eq!(fs::read(&csv).unwrap(), rows);
        }
        for p in &fresh.points {
            let json: serde_json::Value = serde_json::from_str(&p.to_json()).unwrap();
            let value = json.get("avg_queries_per_bit").unwrap();
            match expected {
                Some(q) => assert_eq!(value.as_f64(), Some(q)),
                None => assert!(value.is_null()),
            }
            assert_eq!(
                p.to_csv_row().split(',').nth(8).unwrap(),
                expected.map_or_else(String::new, |q| q.to_string())
            );
        }
    }
}

#[test]
fn matching_seed_does_not_make_an_ambiguous_query_column_resumable() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config(dir.path());
    let path = dir.path().join("curve.csv");
    cfg.output_path = Some(path.clone());
    let old = concat!(
        "eb_n0_db,ber,bler,num_bits,num_bit_errors,num_frames,num_frame_errors,avg_iterations,avg_queries_per_bit,rng_seed\n",
        "1.3,0.02,0.02,100,2,50,1,3,1.5,42\n",
    );
    fs::write(&path, old).unwrap();
    let (header, row) = old.trim_end().split_once('\n').unwrap();
    assert!(SimulationResult::from_csv_row(header, row).is_none());
    assert!(std::panic::catch_unwind(|| point(EbN0Db(1.3)).append_csv_row_to(&path)).is_err());
    let err = SimulationRunner::run_points(&cfg, |_, db, _| point(db)).unwrap_err();
    assert!(matches!(err, SimulationError::IncompatibleCsv { path: ref p } if p == &path));
    assert!(err.to_string().contains(&path.display().to_string()));
    assert!(err.to_string().contains("avg_queries_per_bit"));
    assert_eq!(fs::read_to_string(&path).unwrap(), old);
    assert!(!dir.path().join("config_hash.txt").exists());
    assert!(!dir.path().join("snr_0001.json").exists());
}

//! Interrupt and resume of checkpointed sequential sweeps.
//! `sim_checkpoint_helper` is run to completion, then run again, interrupted
//! and resumed, and the resumed run's `results.csv` must equal the
//! uninterrupted one byte for byte.
#![cfg(feature = "sim-observability")]

use gf2_coding::simulation::{
    ChannelModel, LinkIdentity, SimulationConfig, SimulationError, SimulationRunner,
};
use gf2_coding::{EbN0Db, Llr};
use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};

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

struct TokenChannel<'a>(Option<&'a AtomicBool>);

impl ChannelModel for TokenChannel<'_> {
    fn transmit_and_demodulate<R: rand::Rng>(
        &self,
        bits: &gf2_core::BitVec,
        _: EbN0Db,
        _: f64,
        _: &mut R,
    ) -> Vec<Llr> {
        self.0
            .expect("unexpected point")
            .store(true, Ordering::SeqCst);
        vec![Llr::new(1.0); bits.len()]
    }
}

#[test]
fn set_token_admits_no_uncoded_point() {
    let config = SimulationConfig::quick_test();
    config.interrupt.store(true, Ordering::SeqCst);
    assert!(matches!(
        SimulationRunner::run_uncoded_ber_with_channel(&TokenChannel(None), &config),
        Err(SimulationError::Interrupted)
    ));
}

#[test]
fn uncoded_interrupt_saves_the_last_point() {
    let dir = tempfile::tempdir().unwrap();
    let link = LinkIdentity::new(
        "uncoded".parse().unwrap(),
        "all-zero llrs".parse().unwrap(),
        "hard_decision".parse().unwrap(),
    );
    let mut config = SimulationConfig {
        checkpoint_dir: Some(dir.path().to_owned()),
        link: Some(link),
        eb_n0_points_db: vec![EbN0Db(0.0)],
        max_frames: 5,
        ..SimulationConfig::quick_test()
    };
    let channel = TokenChannel(Some(&config.interrupt));
    assert!(matches!(
        SimulationRunner::run_uncoded_ber_with_channel(&channel, &config),
        Err(SimulationError::Interrupted)
    ));
    config.interrupt = Default::default();
    let saved =
        SimulationRunner::run_uncoded_ber_with_channel(&TokenChannel(None), &config).unwrap();
    assert_eq!(saved[0].num_bits, config.max_frames);
}

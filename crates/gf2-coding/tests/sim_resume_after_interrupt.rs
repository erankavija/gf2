//! Interrupt-and-resume of a checkpointed sequential sweep in a subprocess:
//! `sim_checkpoint_helper` is run to completion, then run again, interrupted
//! and resumed, and the resumed run's `results.csv` must equal the
//! uninterrupted one byte for byte.
//! An interrupted sweep exits its process, so every case runs in a child.
#![cfg(feature = "sim-observability")]

use std::fs;
use std::path::Path;
use std::process::Command;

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

/// Selects the child half of [`set_token_admits_no_uncoded_point`].
const UNCODED_CHILD: &str = "GF2_UNCODED_INTERRUPT_CHILD";

/// An uncoded sweep whose token is set before it starts admits no point: the
/// child exits with status 1 before its channel, which panics, is called.
#[test]
fn set_token_admits_no_uncoded_point() {
    use gf2_coding::simulation::{ChannelModel, SimulationConfig, SimulationRunner};
    use gf2_coding::{EbN0Db, Llr};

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
        SimulationRunner::run_uncoded_ber_with_channel(&UnusedChannel, &config).unwrap();
        return;
    }
    let status = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "set_token_admits_no_uncoded_point"])
        .env(UNCODED_CHILD, "1")
        .status()
        .expect("spawn the child test");
    assert_eq!(status.code(), Some(1), "{status}");
}

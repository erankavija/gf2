//! Hybrid CPU+GPU sweeps: the counters equal those of the CPU sweep, across
//! the batches a worker double-buffers, and a point's counters are independent
//! of the other points of the sweep.

#![cfg(feature = "hip")]

use std::num::NonZeroUsize;

use gf2_sim::{EsN0Db, Scheduler, TopologyExecutor};

mod common;
use common::{dvb_t2_waterfall_sweep, snr_point_to_counters, WATERFALL};

/// Min-sum runs the same floating-point operations on both backends, so every
/// counter agrees, the iterations included.
#[test]
fn hybrid_sweep_matches_the_cpu_sweep() {
    // One worker decodes a batch of 16 frames and a batch of one.
    const FRAMES: u64 = 17;
    let mut pipeline = dvb_t2_waterfall_sweep(&[WATERFALL], true);
    let config = pipeline.config_mut();
    config.max_frames = FRAMES;
    config.parallelism = NonZeroUsize::MIN;
    assert!(Scheduler::from_pipeline(&pipeline).gpu_active());
    let one_worker = pipeline.run().expect("one-worker hybrid sweep");
    pipeline.config_mut().parallelism = NonZeroUsize::new(3).unwrap();
    let three_workers = pipeline.run().expect("three-worker hybrid sweep");
    pipeline.config_mut().gpu_enabled = false;
    let cpu = pipeline.run().expect("CPU sweep");

    let point = cpu.per_point[0];
    assert_eq!(point.frames, FRAMES);
    assert!(0 < point.errors && point.errors < FRAMES, "{point:?}");
    assert_eq!(one_worker, cpu);
    assert_eq!(three_workers, cpu);
}

#[test]
fn device_stage_graph_point_equals_the_point_of_a_sweep() {
    let [p, q] = [EsN0Db(4.5), EsN0Db(4.0)];
    let mut graph = dvb_t2_waterfall_sweep(&[p], true);
    let frames = graph.config().max_frames as usize;
    let scheduler = Scheduler::from_pipeline(&graph);
    assert!(scheduler.gpu_active());
    let staged = TopologyExecutor::run_dvb_t2_snr_point(&graph, &scheduler, frames).unwrap();
    assert!(staged.total_bit_errors > 0);
    graph.config_mut().es_n0_points_db = vec![q, p];
    let sweep = graph.run().unwrap();
    assert_eq!(staged, snr_point_to_counters(&sweep.per_point[1]));
}

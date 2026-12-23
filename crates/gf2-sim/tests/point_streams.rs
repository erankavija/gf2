//! The counts of a sweep point depend on the seed, the configuration and the
//! point's Es/N0, and not on the other points of the sweep: the CPU routes.
//! `hybrid_scheduler` runs the same check on the hybrid routes.

mod common;

use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Mutex;

use common::{
    assert_point_independent_of_list, dvb_t2_waterfall_sweep, snr_point_to_counters, tempdir,
};
use gf2_coding::modem::DemapMethod;
use gf2_sim::parallel::{FrameOutcome, WorkerCtx};
use gf2_sim::presets::nr_5g::{BaseGraph, Channel, Nr5gDecoderConfig, Nr5gRate, NrModulation};
use gf2_sim::snr_checkpoint::{config_hash, run_sweep_checkpointed, CheckpointWriter};
use gf2_sim::{EsN0Db, Pipeline, Scheduler, SimulationResults, TopologyExecutor};
use rand::Rng as _;

const DVB_POINTS: [EsN0Db; 3] = [EsN0Db(4.5), EsN0Db(4.0), EsN0Db(3.5)];
const NR_POINTS: [EsN0Db; 3] = [EsN0Db(-3.0), EsN0Db(-4.0), EsN0Db(-2.5)];

fn nr_sweep(points: &[EsN0Db], dir: Option<PathBuf>) -> Pipeline {
    let mut pipeline = Pipeline::nr_5g()
        .base_graph(BaseGraph::Bg2)
        .lifting_size(8)
        .rate(Nr5gRate::R1_2)
        .decoder(Nr5gDecoderConfig::normalized_min_sum(6))
        .demap(NrModulation::Qpsk, DemapMethod::ExactLogMap)
        .channel(Channel::awgn(points[0]))
        .parallelism(NonZeroUsize::new(2).unwrap())
        .seed(42)
        .checkpoint_dir(dir)
        .build()
        .unwrap();
    let config = pipeline.config_mut();
    config.es_n0_points_db = points.to_vec();
    config.max_frames = 16;
    config.target_errors = 0;
    config.heartbeat_every_frames = 4;
    pipeline
}

fn checkpointed(sweep: impl Fn(Option<PathBuf>) -> Pipeline) -> SimulationResults {
    let dir = tempdir("points");
    let pipeline = sweep(Some(dir.path().to_path_buf()));
    pipeline.run_checkpointed(false).unwrap().results
}

#[test]
fn dvb_t2_sweep_point_is_independent_of_the_list() {
    let plain = assert_point_independent_of_list("Pipeline::run", DVB_POINTS, |points| {
        dvb_t2_waterfall_sweep(points, false, None).run().unwrap()
    });
    let stored =
        checkpointed(|dir| dvb_t2_waterfall_sweep(&[DVB_POINTS[1], DVB_POINTS[0]], false, dir));
    assert_eq!(
        stored.per_point[1], plain,
        "checkpointed, second in the list"
    );
}

#[test]
fn nr_sweep_point_is_independent_of_the_list() {
    let plain = assert_point_independent_of_list("NR Pipeline::run", NR_POINTS, |points| {
        nr_sweep(points, None).run().unwrap()
    });
    let stored = assert_point_independent_of_list("NR checkpointed", NR_POINTS, |points| {
        checkpointed(|dir| nr_sweep(points, dir))
    });
    assert_eq!(stored, plain);
}

#[test]
fn resumed_point_has_the_counts_of_a_single_point_run() {
    let [p, q, _] = NR_POINTS;
    let dir = tempdir("points");
    let interrupted = nr_sweep(&[q, p], Some(dir.path().to_path_buf()));
    let interrupt = std::sync::Arc::clone(&interrupted.config().interrupt);
    let partial = Scheduler::from_pipeline(&interrupted)
        .run_sweep_checkpointed(&interrupted, false, &|point, frame| {
            if (point, frame) == (1, 5) {
                interrupt.store(true, Ordering::SeqCst);
            }
        })
        .unwrap();
    assert!(partial.interrupted);

    let resumed = nr_sweep(&[q, p], Some(dir.path().to_path_buf()))
        .run_checkpointed(true)
        .unwrap();
    assert!(!resumed.interrupted);
    let alone = nr_sweep(&[p], None).run().unwrap();
    assert_eq!(resumed.results.per_point[1], alone.per_point[0]);
}

#[test]
fn stage_graph_point_equals_the_point_of_a_sweep() {
    let [p, q, _] = DVB_POINTS;
    let graph = dvb_t2_waterfall_sweep(&[p], false, None);
    let frames = graph.config().max_frames as usize;
    let staged =
        TopologyExecutor::run_dvb_t2_snr_point(&graph, &Scheduler::from_pipeline(&graph), frames)
            .unwrap();
    let sweep = dvb_t2_waterfall_sweep(&[q, p], false, None).run().unwrap();
    assert!(staged.total_bit_errors > 0);
    assert_eq!(staged, snr_point_to_counters(&sweep.per_point[1]));
}

/// The first word of every frame of the generic checkpointed sweep, per point.
fn first_words(points: &[EsN0Db]) -> Vec<Vec<u64>> {
    let config = nr_sweep(points, None).config().clone();
    let dir = tempdir("points");
    let writer = CheckpointWriter::new(dir.path()).unwrap();
    let words: Vec<_> = points.iter().map(|_| Mutex::new(vec![0; 16])).collect();
    run_sweep_checkpointed(
        &config,
        &writer,
        &config_hash(&config),
        false,
        |index, _| {
            let words = &words[index];
            let frame = move |g: usize, ctx: &mut WorkerCtx, (): &mut ()| {
                words.lock().unwrap()[g] = ctx.rng_mut().random();
                FrameOutcome {
                    errored: false,
                    iterations: 1,
                    info_bits: 1,
                    bit_errors: 0,
                    extra: (),
                }
            };
            (|| (), frame)
        },
        |_, _, _| {},
        |_, _| {},
    )
    .unwrap();
    words
        .into_iter()
        .map(|words| words.into_inner().unwrap())
        .collect()
}

#[test]
fn points_draw_their_own_words_whichever_runs_hold_them() {
    let [p, q, _] = NR_POINTS;
    let mut p_alone = first_words(&[p]).remove(0);
    let q_alone = first_words(&[q]).remove(0);
    assert_eq!(first_words(&[q, p]), [q_alone.clone(), p_alone.clone()]);

    p_alone.extend(q_alone);
    let drawn = p_alone.len();
    p_alone.sort_unstable();
    p_alone.dedup();
    assert_eq!(p_alone.len(), drawn, "two frames start with one word");
}

//! Seeded NR sweeps against the preset's direct BICM stages and checkpoint path.

mod common;

use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};

use gf2_coding::ldpc::nr_5g::max_payload_for_lifting;
use gf2_coding::modem::DemapMethod;
use gf2_coding::simulation::count_bit_errors;
use gf2_core::BitVec;
use gf2_sim::channels::{es_n0_db_to_n0, Awgn};
use gf2_sim::presets::nr_5g::{BaseGraph, Channel, Nr5gDecoderConfig, Nr5gRate, NrModulation};
use gf2_sim::snr_checkpoint::{clear_interrupt, request_interrupt};
use gf2_sim::stages::batch_decode::BatchDecodeScratch;
use gf2_sim::stages::nr_5g::Nr5gDecode;
use gf2_sim::EsN0Db;
use gf2_sim::{erase, ExecutionClass, LlrBatch, Stage, StageError, SymbolBatch};
use gf2_sim::{
    BitPackedBatch, HardDecisionBatch, Pipeline, Scheduler, SnrPointResult, TopologyExecutor,
    WorkerCounters, WorkerCtx,
};
use rand::Rng;
use rand_chacha::ChaCha20Rng;

const SEED: u64 = 413;
const Z: usize = 2;
const FRAMES: u64 = 6;
const POINTS: [EsN0Db; 2] = [EsN0Db(-8.0), EsN0Db(20.0)];

fn pipeline(es_n0_db: EsN0Db, workers: usize, dir: Option<PathBuf>) -> Pipeline {
    let mut pipeline = Pipeline::nr_5g()
        .base_graph(BaseGraph::Bg2)
        .lifting_size(Z)
        .rate(Nr5gRate::R1_2)
        .decoder(Nr5gDecoderConfig::normalized_min_sum(6))
        .demap(NrModulation::Qpsk, DemapMethod::ExactLogMap)
        .channel(Channel::awgn(es_n0_db))
        .parallelism(NonZeroUsize::new(workers).unwrap())
        .seed(SEED)
        .checkpoint_dir(dir)
        .build()
        .unwrap();
    let config = pipeline.config_mut();
    config.es_n0_points_db = POINTS.to_vec();
    config.max_frames = FRAMES;
    config.target_errors = FRAMES + 1;
    config.heartbeat_every_frames = 2;
    pipeline
}

// TopologyExecutor starts each stage with fresh scratch. Supply the same
// post-message channel stream as the sweep and observe the decoder's own count.
struct PositionedAwgn(Awgn, ChaCha20Rng);

impl Stage<SymbolBatch, SymbolBatch> for PositionedAwgn {
    type Scratch = ();
    type CpuFallback = Self;
    fn process(&self, input: &SymbolBatch, _: &mut ()) -> Result<SymbolBatch, StageError> {
        let mut symbols = input.clone();
        self.0.apply(&mut symbols, &mut self.1.clone());
        Ok(symbols)
    }
    fn execution_class(&self) -> ExecutionClass {
        ExecutionClass::CpuOnly
    }
}

struct ObservedDecode(Nr5gDecode, Arc<AtomicU64>);

impl Stage<LlrBatch, HardDecisionBatch> for ObservedDecode {
    type Scratch = BatchDecodeScratch;
    type CpuFallback = Self;
    fn process(
        &self,
        input: &LlrBatch,
        scratch: &mut Self::Scratch,
    ) -> Result<HardDecisionBatch, StageError> {
        let output = self.0.process(input, scratch)?;
        self.1.store(scratch.iterations[0], Ordering::Relaxed);
        Ok(output)
    }
    fn execution_class(&self) -> ExecutionClass {
        ExecutionClass::CpuOnly
    }
}

fn direct_point(point: usize, db: EsN0Db) -> SnrPointResult {
    let k = max_payload_for_lifting(2, Z);
    let mut ctx = WorkerCtx::new(SEED, point, 0);
    let mut counters = WorkerCounters::default();
    for frame in 0..FRAMES {
        ctx.reseek_to_frame(frame as usize);
        assert!(k < 64);
        let word = ctx.rng_mut().random::<u64>() & ((1 << k) - 1);
        let message = BitVec::from_words(vec![word], k);
        let channel = PositionedAwgn(Awgn::new(db, 2), ctx.rng_mut().clone());
        let iterations = Arc::new(AtomicU64::new(0));
        let graph = common::nr_graph_with_channel_and_decode(
            2,
            2 * k,
            k,
            2,
            DemapMethod::ExactLogMap,
            es_n0_db_to_n0(db),
            SEED,
            NonZeroUsize::MIN,
            erase(channel),
            |code| erase(ObservedDecode(Nr5gDecode::new(code, 6), iterations.clone())),
        );
        let batch = Box::new(BitPackedBatch::new(vec![message.clone()]));
        let output = TopologyExecutor::run(&graph, &Scheduler::from_pipeline(&graph), batch)
            .unwrap()
            .into_single()
            .unwrap();
        let decoded = &output
            .as_any()
            .downcast_ref::<HardDecisionBatch>()
            .unwrap()
            .frames[0];
        let errors = count_bit_errors(&message, decoded) as u64;
        counters.record_frame(
            errors > 0,
            iterations.load(Ordering::Relaxed),
            k as u64,
            errors,
        );
    }
    SnrPointResult::from_counters(db, counters)
}

#[test]
fn nr_sweep_matches_direct_frames_and_resumes_at_a_heartbeat() {
    let reference = pipeline(EsN0Db(0.0), 1, None)
        .run()
        .expect("NR preset sweep");
    let expected = POINTS
        .into_iter()
        .enumerate()
        .map(|(i, db)| direct_point(i, db))
        .collect::<Vec<_>>();
    assert_eq!(reference.per_point, expected);
    assert!(expected[0].total_bit_errors > 0);
    assert_eq!(expected[1].total_bit_errors, 0);
    assert_eq!(pipeline(EsN0Db(0.0), 3, None).run().unwrap(), reference);

    let dir = gf2_core::test_scratch::scratch("gf2sim-nr-resume");
    let with_checkpoint = || pipeline(EsN0Db(0.0), 3, Some(dir.path().to_path_buf()));
    let interrupted = with_checkpoint();
    clear_interrupt();
    let partial = Scheduler::from_pipeline(&interrupted).run_sweep_checkpointed(
        &interrupted,
        false,
        &|point, frame| {
            if (point, frame) == (0, 0) {
                request_interrupt();
            }
        },
    );
    clear_interrupt();
    let partial = partial.unwrap();
    assert!(partial.interrupted);
    assert_eq!(partial.results.per_point[0].frames, 2);
    let resumed = with_checkpoint().run_checkpointed(true).unwrap();
    assert!(!resumed.interrupted);
    assert_eq!(resumed.results, reference);
}

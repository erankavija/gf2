//! The stage-driven DVB-T2 chain (`TopologyExecutor::run_dvb_t2_snr_point`)
//! matches `run_snr_point` over the `DvbT2BicmFrameSim` frame kernel: every
//! counter on the CPU-only chain, and `fer` / `frames` / `errors` with the GPU
//! LDPC stage, where `mean_iters` is logged only.

mod common;

use std::num::NonZeroUsize;

use gf2_coding::ldpc::dvb_t2::bit_interleaver::DvbT2Modulation;
use gf2_coding::ldpc::{DecoderAlgorithm, DecoderConfig};
use gf2_coding::modem::DemapMethod;
use gf2_coding::CodeRate;

use gf2_sim::frame_sim::DvbT2BicmFrameSim;
use gf2_sim::parallel::{run_snr_point, StopRule, WorkerCounters};
use gf2_sim::presets::{dvb_t2::Modcod, Channel};
use gf2_sim::{EsN0Db, Pipeline, Scheduler, TopologyExecutor};

/// The counters of the staged chain and of the frame kernel at a point where
/// one of the two frames fails and one decodes.
fn staged_and_kernel(gpu: bool) -> (WorkerCounters, WorkerCounters) {
    const SEED: u64 = 0xC0DE_F00D;
    const ES_N0: EsN0Db = EsN0Db(5.9_f32 as f64);
    const FRAMES: usize = 2;
    let workers = NonZeroUsize::new(2).unwrap();
    let (rate, modulation) = (CodeRate::Rate1_2, DvbT2Modulation::Qam16);
    let decoder = DecoderConfig::new(DecoderAlgorithm::SumProduct, true);
    let demap = DemapMethod::ExactLogMap;

    let pipeline = Pipeline::dvb_t2()
        .modcod(Modcod::Normal { rate, modulation })
        .decoder(decoder)
        .demap(demap)
        .channel(Channel::awgn(ES_N0))
        .parallelism(workers)
        .seed(SEED)
        .with_gpu(gpu)
        .build()
        .expect("in-scope MODCOD builds");
    // The GPU chain splits the decode into the LDPC stage and the BCH tail.
    assert_eq!(pipeline.stage_count(), if gpu { 8 } else { 7 });
    let scheduler = Scheduler::from_pipeline(&pipeline).unwrap();
    assert_eq!(scheduler.gpu_active(), gpu);
    let staged = TopologyExecutor::run_dvb_t2_snr_point(&pipeline, &scheduler, FRAMES)
        .expect("stage-driven sweep runs");

    let template = DvbT2BicmFrameSim::new(rate, modulation, ES_N0, decoder, demap).unwrap();
    let kernel = run_snr_point(
        SEED,
        ES_N0.into(),
        StopRule::frames(FRAMES as u64),
        workers,
        || template.clone(),
        |_, ctx, sim| sim.simulate_frame(ctx),
    );
    assert_eq!((kernel.frames, kernel.errors), (FRAMES as u64, 1));
    (staged, kernel)
}

#[test]
fn cpu_chain_matches_the_frame_kernel() {
    let (staged, kernel) = staged_and_kernel(false);
    assert_eq!(staged, kernel);
}

#[cfg(feature = "hip")]
#[test]
fn gpu_chain_matches_the_frame_kernel() {
    let (staged, kernel) = staged_and_kernel(true);
    common::assert_three_columns_byte_identical_log_mean_iters(
        &staged,
        &kernel,
        "stage-driven GPU chain",
    );
}

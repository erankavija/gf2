//! CPU-path [`Pipeline::run`] over the DVB-T2 preset produces the same
//! `fer` / `frames` / `errors` / `mean_iters` as a direct [`run_snr_point`]
//! over the same [`DvbT2BicmFrameSim`] kernel.

use std::num::NonZeroUsize;

use gf2_coding::ldpc::dvb_t2::bit_interleaver::DvbT2Modulation;
use gf2_coding::ldpc::{DecoderAlgorithm, DecoderConfig};
use gf2_coding::modem::DemapMethod;
use gf2_coding::CodeRate;
use gf2_sim::frame_sim::DvbT2BicmFrameSim;
use gf2_sim::parallel::{run_snr_point, StopRule};
use gf2_sim::presets::dvb_t2::{Channel, Modcod};
use gf2_sim::{Pipeline, Scheduler};

mod common;
use common::{assert_four_columns_byte_identical, snr_point_to_counters};

const SEED: u64 = 0x75C2_2FA8;
const ES_N0: gf2_sim::EsN0Db = gf2_sim::EsN0Db(9.0); // well above the r1/2 16-QAM waterfall

fn build(workers: usize, frames: u64) -> Pipeline {
    Pipeline::dvb_t2()
        .modcod(Modcod::Normal {
            rate: CodeRate::Rate1_2,
            modulation: DvbT2Modulation::Qam16,
        })
        .decoder(DecoderConfig::new(DecoderAlgorithm::SumProduct, true))
        .demap(DemapMethod::ExactLogMap)
        .channel(Channel::awgn(ES_N0))
        .es_n0_points_db([ES_N0])
        .target_errors(0)
        .max_frames(frames)
        .parallelism(NonZeroUsize::new(workers).unwrap())
        .seed(SEED)
        .build()
        .expect("in-scope MODCOD builds")
}

#[test]
fn pipeline_run_cpu_single_frame_decodes() {
    let p = build(1, 1);
    let r = p.run().expect("cpu run");
    assert_eq!(r.per_point.len(), 1);
    assert_eq!(r.per_point[0].frames, 1);
    assert_eq!(
        r.per_point[0].errors, 0,
        "frame above threshold must decode"
    );
}

#[test]
fn pipeline_run_cpu_matches_run_snr_point_ssot() {
    let frames = 4u64;
    let p = build(4, frames);
    let via_pipeline = p.run().expect("cpu run").per_point[0];

    let template = DvbT2BicmFrameSim::new(
        CodeRate::Rate1_2,
        DvbT2Modulation::Qam16,
        ES_N0,
        DecoderConfig::new(DecoderAlgorithm::SumProduct, true),
        DemapMethod::ExactLogMap,
    );
    let direct = run_snr_point(
        SEED,
        ES_N0.into(),
        StopRule::frames(frames),
        NonZeroUsize::new(4).unwrap(),
        || template.clone(),
        |g, ctx, sim| sim.simulate_frame(g, ctx),
    );

    assert_four_columns_byte_identical(
        &snr_point_to_counters(&via_pipeline),
        &direct,
        "Pipeline::run vs run_snr_point SSOT",
    );
}

#[test]
fn scheduler_run_matches_run_snr_point_ssot() {
    let frames = 4u64;
    let p = build(4, frames);
    let via_scheduler = Scheduler::from_pipeline(&p)
        .run(&p)
        .expect("scheduler run")
        .per_point[0];

    let template = DvbT2BicmFrameSim::new(
        CodeRate::Rate1_2,
        DvbT2Modulation::Qam16,
        ES_N0,
        DecoderConfig::new(DecoderAlgorithm::SumProduct, true),
        DemapMethod::ExactLogMap,
    );
    let direct = run_snr_point(
        SEED,
        ES_N0.into(),
        StopRule::frames(frames),
        NonZeroUsize::new(4).unwrap(),
        || template.clone(),
        |g, ctx, sim| sim.simulate_frame(g, ctx),
    );

    assert_four_columns_byte_identical(
        &snr_point_to_counters(&via_scheduler),
        &direct,
        "Scheduler::run vs run_snr_point SSOT",
    );
}

#[test]
fn scheduler_run_instrumented_matches_run() {
    let p = build(2, 3);
    let scheduler = Scheduler::from_pipeline(&p);
    let plain = scheduler.run(&p).expect("scheduler run").per_point[0];
    let (instrumented, _timeline) = scheduler.run_instrumented(&p).expect("instrumented run");

    assert_eq!(instrumented.per_point.len(), 1);
    assert_four_columns_byte_identical(
        &snr_point_to_counters(&instrumented.per_point[0]),
        &snr_point_to_counters(&plain),
        "Scheduler::run_instrumented vs Scheduler::run",
    );
}

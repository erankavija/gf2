//! CPU-path [`Pipeline::run`] over the DVB-T2 preset produces the counters of
//! a one-worker [`run_snr_point`] over the same [`DvbT2BicmFrameSim`] kernel.

use std::num::NonZeroUsize;

use gf2_coding::ldpc::dvb_t2::bit_interleaver::DvbT2Modulation;
use gf2_coding::ldpc::{DecoderAlgorithm, DecoderConfig};
use gf2_coding::modem::DemapMethod;
use gf2_coding::CodeRate;
use gf2_sim::frame_sim::DvbT2BicmFrameSim;
use gf2_sim::parallel::{run_snr_point, StopRule};
use gf2_sim::presets::{dvb_t2::Modcod, Channel};
use gf2_sim::{EsN0Db, Pipeline};

mod common;
use common::snr_point_to_counters;

#[test]
fn two_worker_sweep_matches_the_one_worker_frame_kernel() {
    /// One of the first two frames fails at [`ES_N0`] and one decodes.
    const SEED: u64 = 0xC0DE_F00D;
    const ES_N0: EsN0Db = EsN0Db(5.9_f32 as f64);
    const FRAMES: u64 = 2;
    let (rate, modulation) = (CodeRate::Rate1_2, DvbT2Modulation::Qam16);
    let decoder = DecoderConfig::new(DecoderAlgorithm::SumProduct, true);
    let demap = DemapMethod::ExactLogMap;

    let template = DvbT2BicmFrameSim::new(rate, modulation, ES_N0, decoder, demap).unwrap();
    let direct = run_snr_point(
        SEED,
        ES_N0.into(),
        StopRule::frames(FRAMES),
        NonZeroUsize::MIN,
        || template.clone(),
        |_, ctx, sim| sim.simulate_frame(ctx),
    );
    assert_eq!((direct.frames, direct.errors), (FRAMES, 1));

    let pipeline = Pipeline::dvb_t2()
        .modcod(Modcod::Normal { rate, modulation })
        .decoder(decoder)
        .demap(demap)
        .channel(Channel::awgn(ES_N0))
        .es_n0_points_db([ES_N0])
        .target_errors(0)
        .max_frames(FRAMES)
        .parallelism(NonZeroUsize::new(2).unwrap())
        .seed(SEED)
        .build()
        .expect("in-scope MODCOD builds");
    let swept = pipeline.run().expect("cpu run").per_point[0];
    assert_eq!(snr_point_to_counters(&swept), direct);
}

//! Block error rate of the rate-matched 5G NR (256,121) code at 3 dB under normalized min-sum
//! (α = 0.75) and plain min-sum (scale 1.0).
use gf2_coding::ldpc::nr_5g::Nr5gRateMatchedDecoder;
use gf2_coding::ldpc::nr_5g::NrBaseGraph;
use gf2_coding::ldpc::{DecoderAlgorithm, DecoderConfig, QuasiCyclicLdpc};
use gf2_coding::simulation::{BpskAwgnChannel, SimulationConfig, SimulationRunner};
use gf2_coding::EbN0Db;

fn main() -> Result<(), gf2_coding::simulation::SimulationError> {
    let rm_code = QuasiCyclicLdpc::nr_5g_rate_matched(NrBaseGraph::Bg2, 256, 121).unwrap();
    println!("Code: n={}, k={}", rm_code.n(), rm_code.k());

    let mut decoder_nms = Nr5gRateMatchedDecoder::new(rm_code.clone());
    let mut decoder_min_sum = Nr5gRateMatchedDecoder::with_config(
        rm_code.clone(),
        DecoderConfig::new(DecoderAlgorithm::MinSum, true),
    );

    let channel = BpskAwgnChannel;
    let config = SimulationConfig {
        eb_n0_points_db: vec![EbN0Db(3.0)],
        min_errors: 50,
        max_frames: 50_000,
        max_decoder_iterations: 50,
        link: None,
        rng_seed: Some(42),
        output_path: None,
        checkpoint_dir: None,
        tracing_log_path: None,
        heartbeat_every_frames: None,
        interrupt: Default::default(),
    };

    let nms = SimulationRunner::run_coded_iterative(&rm_code, &mut decoder_nms, &channel, &config)?;
    println!(
        "NMS @3dB: BLER={:.4e}, BER={:.4e}, frames={}, errors={}",
        nms.points[0].bler,
        nms.points[0].ber,
        nms.points[0].num_frames,
        nms.points[0].num_frame_errors
    );

    let min_sum =
        SimulationRunner::run_coded_iterative(&rm_code, &mut decoder_min_sum, &channel, &config)?;
    println!(
        "Min-sum @3dB: BLER={:.4e}, BER={:.4e}, frames={}, errors={}",
        min_sum.points[0].bler,
        min_sum.points[0].ber,
        min_sum.points[0].num_frames,
        min_sum.points[0].num_frame_errors
    );
    Ok(())
}

//! Smoke tests for the product-code and NR LDPC AWGN pipelines.

use gf2_coding::ldpc::nr_5g::Nr5gRateMatchedDecoder;
use gf2_coding::ldpc::nr_5g::NrBaseGraph;
use gf2_coding::ldpc::QuasiCyclicLdpc;
use gf2_coding::product::{
    ComponentEngine, ExtendedBchComponent, ProductCode, TurboDecoder, TurboDecoderConfig,
};
use gf2_coding::simulation::{BpskAwgnChannel, ChannelModel, SimulationConfig, SimulationRunner};
use gf2_coding::traits::block::BlockEncoder;
use gf2_coding::traits::IterativeSoftDecoder;
use gf2_coding::EbN0Db;
use gf2_core::BitVec;
use rand::rngs::StdRng;
use rand::SeedableRng;

#[test]
fn test_fig3_ebch_product_code_construction() {
    let component = ExtendedBchComponent::ebch_16_11();
    let product = ProductCode::new(component);
    assert_eq!(product.n(), 256);
    assert_eq!(product.k(), 121);
}

fn fig3_turbo_config() -> TurboDecoderConfig {
    TurboDecoderConfig {
        max_iterations: 5,
        alpha: 0.5,
        engine: ComponentEngine::Sogrand,
        list_size: 2,
        max_queries: 100_000,
        list_bler_threshold: None,
        alpha_final: None,
        extrinsic_clamp: None,
        no_early_termination: false,
        pyndiah_extrinsic: false,
    }
}

#[test]
fn test_fig3_ebch_product_encode_decode() {
    let component = ExtendedBchComponent::ebch_16_11();
    let product = ProductCode::new(component.clone());

    let turbo = TurboDecoder::with_config(component, fig3_turbo_config()).unwrap();

    let channel = BpskAwgnChannel;
    let mut rng = StdRng::seed_from_u64(12345);

    let k = product.k();
    let n = product.n();
    let rate = product.rate();

    let eb_n0_db = 4.0;
    for _ in 0..3 {
        let message = BitVec::random(k, &mut rng);
        let codeword = product.encode(&message).unwrap();
        assert_eq!(codeword.len(), n);

        let llrs = channel.transmit_and_demodulate(&codeword, EbN0Db(eb_n0_db), rate, &mut rng);
        assert_eq!(llrs.len(), n);

        let result = turbo.decode(&llrs);
        assert_eq!(result.decoded_bits.len(), k);
        assert!(result.iterations > 0);
        let bit_errors = count_bit_errors(&message, &result.decoded_bits);
        let ber = bit_errors as f64 / k as f64;
        assert!(ber.is_finite(), "BER must be finite, got {ber}");
    }
}

#[test]
fn test_fig3_nr5g_ldpc_construction() {
    let rm_code = QuasiCyclicLdpc::nr_5g_rate_matched(NrBaseGraph::Bg2, 256, 121).unwrap();
    assert_eq!(rm_code.n(), 256);
    assert_eq!(rm_code.k(), 121);
    assert_eq!(rm_code.params().base_graph, NrBaseGraph::Bg2);
    assert_eq!(rm_code.params().lifting_factor, 22);
}

#[test]
fn test_fig3_nr5g_ldpc_encode_decode() {
    let rm_code = QuasiCyclicLdpc::nr_5g_rate_matched(NrBaseGraph::Bg2, 256, 121).unwrap();
    let mut decoder = Nr5gRateMatchedDecoder::new(rm_code.clone());

    let channel = BpskAwgnChannel;
    let mut rng = StdRng::seed_from_u64(54321);

    let k = rm_code.k();
    let n = rm_code.n();
    let rate = rm_code.rate();

    let eb_n0_db = 4.0;
    for _ in 0..3 {
        let message = BitVec::random(k, &mut rng);
        let codeword = rm_code.encode(&message).unwrap();
        assert_eq!(codeword.len(), n);

        let llrs = channel.transmit_and_demodulate(&codeword, EbN0Db(eb_n0_db), rate, &mut rng);
        assert_eq!(llrs.len(), n);

        decoder.reset();
        let result = decoder.decode_iterative(&llrs, 50);
        assert_eq!(result.decoded_bits.len(), k);

        let bit_errors = count_bit_errors(&message, &result.decoded_bits);
        let ber = bit_errors as f64 / k as f64;
        assert!(ber.is_finite(), "BER must be finite, got {ber}");
    }
}

#[test]
fn test_fig3_ldpc_simulation_runner() {
    let rm_code = QuasiCyclicLdpc::nr_5g_rate_matched(NrBaseGraph::Bg2, 256, 121).unwrap();
    let encoder = rm_code.clone();
    let mut decoder = Nr5gRateMatchedDecoder::new(rm_code);
    let channel = BpskAwgnChannel;

    let config = SimulationConfig {
        eb_n0_points_db: vec![EbN0Db(3.0)],
        min_errors: 1,
        max_frames: 5,
        max_decoder_iterations: 50,
        link: None,
        rng_seed: Some(99),
        output_path: None,
        checkpoint_dir: None,
        tracing_log_path: None,
        heartbeat_every_frames: None,
        interrupt: Default::default(),
    };

    let results =
        SimulationRunner::run_coded_iterative(&encoder, &mut decoder, &channel, &config).unwrap();
    assert_eq!(results.points.len(), 1);
    let point = &results.points[0];
    assert!((point.eb_n0_db.0 - 3.0).abs() < 1e-10);
    assert!(point.ber.is_finite());
    assert!(point.bler.is_finite());
    assert!(point.num_frames > 0);
    assert!(point.num_frames <= 5);
}

#[test]
fn test_fig1_nr5g_ldpc_construction() {
    let rm_code = QuasiCyclicLdpc::nr_5g_rate_matched(NrBaseGraph::Bg2, 1024, 441).unwrap();
    assert_eq!(rm_code.n(), 1024);
    assert_eq!(rm_code.k(), 441);
    assert_eq!(rm_code.params().base_graph, NrBaseGraph::Bg2);
}

#[test]
fn test_fig1_nr5g_ldpc_encode_decode() {
    let rm_code = QuasiCyclicLdpc::nr_5g_rate_matched(NrBaseGraph::Bg2, 1024, 441).unwrap();
    let mut decoder = Nr5gRateMatchedDecoder::new(rm_code.clone());

    let channel = BpskAwgnChannel;
    let mut rng = StdRng::seed_from_u64(11111);

    let k = rm_code.k();
    let n = rm_code.n();
    let rate = rm_code.rate();

    let eb_n0_db = 3.0;
    for _ in 0..3 {
        let message = BitVec::random(k, &mut rng);
        let codeword = rm_code.encode(&message).unwrap();
        assert_eq!(codeword.len(), n);

        let llrs = channel.transmit_and_demodulate(&codeword, EbN0Db(eb_n0_db), rate, &mut rng);
        assert_eq!(llrs.len(), n);

        decoder.reset();
        let result = decoder.decode_iterative(&llrs, 50);
        assert_eq!(result.decoded_bits.len(), k);

        let bit_errors = count_bit_errors(&message, &result.decoded_bits);
        let ber = bit_errors as f64 / k as f64;
        assert!(ber.is_finite(), "BER must be finite, got {ber}");
    }
}

#[test]
fn test_csv_output_format() {
    use gf2_coding::simulation::{LinkIdentity, SimulationResults};

    let decoder =
        TurboDecoder::with_config(ExtendedBchComponent::ebch_16_11(), fig3_turbo_config()).unwrap();
    let link = LinkIdentity::new(
        "product component=ebch_16_11".parse().unwrap(),
        "bpsk awgn".parse().unwrap(),
        (&decoder).into(),
    );
    let results = SimulationResults {
        points: vec![gf2_coding::simulation::SimulationResult {
            eb_n0_db: EbN0Db(2.5),
            ber: 0.01,
            bler: 0.05,
            avg_iterations: Some(8.3),
            avg_queries_per_bit: Some(12.5),
            num_bits: 1000,
            num_bit_errors: 10,
            num_frames: 50,
            num_frame_errors: 3,
            rng_seed: Some(42),
            link: Some(link.clone()),
        }],
    };

    let csv = results.to_csv(true);
    assert!(csv.contains("eb_n0_db"));
    assert!(csv.contains("2.5"));
    assert!(csv.contains("0.01"));
    assert!(csv.trim_end().ends_with(&link.to_string()), "{csv}");
}

use gf2_coding::simulation::count_bit_errors;

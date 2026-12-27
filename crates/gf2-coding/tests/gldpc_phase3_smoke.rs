//! Smoke tests for the GLDPC and NR LDPC pipelines.

use gf2_coding::gldpc::{GldpcDecoder, QcGldpcCode};
use gf2_coding::ldpc::nr_5g::Nr5gRateMatchedDecoder;
use gf2_coding::ldpc::nr_5g::NrBaseGraph;
use gf2_coding::ldpc::QuasiCyclicLdpc;
use gf2_coding::simulation::{BpskAwgnChannel, SimulationConfig, SimulationRunner};
use gf2_coding::traits::block::BlockCode;
use gf2_coding::EbN0Db;

#[test]
fn test_gldpc_1024_construction() {
    let code = QcGldpcCode::lentmaier_1024();
    assert_eq!(code.n(), 1024);
    assert_eq!(code.k(), 646);
}

#[test]
fn test_gldpc_1024_encode_decode_pipeline() {
    let code = QcGldpcCode::lentmaier_1024();
    let mut decoder = GldpcDecoder::new(code.clone());
    let channel = BpskAwgnChannel;

    let mut config = SimulationConfig::quick_test();
    config.eb_n0_points_db = vec![EbN0Db(6.0)];
    config.max_frames = 3;
    config.min_errors = 1;

    let results =
        SimulationRunner::run_coded_iterative(&code, &mut decoder, &channel, &config).unwrap();
    assert_eq!(results.points.len(), 1);
    assert!(results.points[0].num_frames > 0);
}

#[test]
fn test_nr5g_ldpc_1024_646_pipeline() {
    let rm_code = QuasiCyclicLdpc::nr_5g_rate_matched(NrBaseGraph::Bg1, 1024, 646).unwrap();
    let mut decoder = Nr5gRateMatchedDecoder::new(rm_code.clone());
    let channel = BpskAwgnChannel;

    let mut config = SimulationConfig::quick_test();
    config.eb_n0_points_db = vec![EbN0Db(6.0)];
    config.max_frames = 3;
    config.min_errors = 1;

    let results =
        SimulationRunner::run_coded_iterative(&rm_code, &mut decoder, &channel, &config).unwrap();
    assert_eq!(results.points.len(), 1);
    assert!(results.points[0].num_frames > 0);
}

#[test]
fn test_gldpc_and_ldpc_matching_parameters() {
    let gldpc = QcGldpcCode::lentmaier_1024();
    let ldpc = QuasiCyclicLdpc::nr_5g_rate_matched(NrBaseGraph::Bg1, 1024, 646).unwrap();

    assert_eq!(gldpc.n(), 1024);
    assert_eq!(ldpc.n(), 1024);
    assert_eq!(gldpc.k(), ldpc.k());
}

//! A point's result depends on the seed, the configuration and the point
//! alone: sweeps of product, LDPC and GLDPC codes over other point lists, in
//! other orders and resumed from CSV rows or checkpoints reproduce it.

use gf2_coding::gldpc::{GldpcDecoder, QcGldpcCode};
use gf2_coding::grand::OrbGrandConfig;
use gf2_coding::ldpc::nr_5g::{Nr5gRateMatchedCode, Nr5gRateMatchedDecoder};
use gf2_coding::ldpc::QuasiCyclicLdpc;
use gf2_coding::product::{ExtendedBchComponent, ProductCode, TurboDecoder, TurboDecoderConfig};
use gf2_coding::simulation::{
    BpskAwgnChannel, SimulationConfig, SimulationResult, SimulationResults, SimulationRunner,
};
use gf2_coding::EbN0Db;

/// The sweep of one code with each runner that takes it.
type Sweep = fn(&SimulationConfig) -> SimulationResults;

fn product(config: &SimulationConfig) -> SimulationResults {
    let decoder = TurboDecoder::new(
        ExtendedBchComponent::ebch_16_11(),
        TurboDecoderConfig {
            max_iterations: 1,
            list_size: 1,
            max_queries: 10,
            ..TurboDecoderConfig::default()
        },
    );
    let code = ProductCode::new(ExtendedBchComponent::ebch_16_11());
    let decode = |llrs: &[_]| decoder.decode(llrs).into();
    SimulationRunner::run_with_decoder(&code, decode, &BpskAwgnChannel, config)
}

fn ldpc_decoder() -> (Nr5gRateMatchedCode, Nr5gRateMatchedDecoder) {
    let code = QuasiCyclicLdpc::nr_5g_rate_matched(2, 32, 8);
    (code.clone(), Nr5gRateMatchedDecoder::new(code))
}

fn ldpc(config: &SimulationConfig) -> SimulationResults {
    let (code, mut decoder) = ldpc_decoder();
    SimulationRunner::run_coded_iterative(&code, &mut decoder, &BpskAwgnChannel, config)
}

fn ldpc_parallel(config: &SimulationConfig) -> SimulationResults {
    let (code, _) = ldpc_decoder();
    let make = || ldpc_decoder().1;
    SimulationRunner::run_coded_iterative_parallel(&code, make, &BpskAwgnChannel, config)
}

fn gldpc_decoder(code: &QcGldpcCode) -> GldpcDecoder {
    let orb = OrbGrandConfig {
        list_size: 1,
        max_queries: 10,
        ..OrbGrandConfig::default()
    };
    GldpcDecoder::with_config(code.clone(), orb, Default::default())
}

fn gldpc(config: &SimulationConfig) -> SimulationResults {
    let code = QcGldpcCode::lentmaier_1024();
    let mut decoder = gldpc_decoder(&code);
    SimulationRunner::run_coded_iterative(&code, &mut decoder, &BpskAwgnChannel, config)
}

fn gldpc_parallel(config: &SimulationConfig) -> SimulationResults {
    let code = QcGldpcCode::lentmaier_1024();
    let make = || gldpc_decoder(&code);
    SimulationRunner::run_coded_iterative_parallel(&code, make, &BpskAwgnChannel, config)
}

const POINTS: [f64; 4] = [-2.0, 0.0, 1.3, 2.5];

fn config(points: &[f64]) -> SimulationConfig {
    let mut config = SimulationConfig::quick_test();
    config.eb_n0_points_db = points.iter().copied().map(EbN0Db).collect();
    config.min_errors = 2;
    config.max_frames = 3;
    config.max_decoder_iterations = 1;
    config
}

fn rows(points: &[SimulationResult]) -> Vec<String> {
    points.iter().map(SimulationResult::to_csv_row).collect()
}

/// The rows of `full`, the sweep over [`POINTS`], for the points of `list`.
fn select(full: &[String], list: &[f64]) -> Vec<String> {
    let index = |db| POINTS.iter().position(|p| *p == db).unwrap();
    list.iter().map(|&db| full[index(db)].clone()).collect()
}

fn assert_points_stand_alone(name: &str, sweep: Sweep) -> Vec<String> {
    let full = rows(&sweep(&config(&POINTS)).points);
    let lists: [&[f64]; 6] = [
        &[2.5, 1.3, 0.0, -2.0],
        &[1.3, -2.0, 2.5, 0.0],
        &[0.0, 2.5],
        &[1.3],
        &[2.5],
        &[1.3, 1.3],
    ];
    for list in lists {
        let points = sweep(&config(list)).points;
        assert_eq!(rows(&points), select(&full, list), "{name}, list {list:?}");
    }

    // Stored rows in any order leave the other points to compute.
    let header = SimulationResults { points: Vec::new() }.to_csv(true);
    let stored_sets: [&[f64]; 4] = [&[-2.0], &[1.3, -2.0], &[0.0], &[2.5, 0.0, 1.3]];
    for stored in stored_sets {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("curve.csv");
        let partial = select(&full, stored).join("\n");
        std::fs::write(&path, format!("{header}{partial}\n")).unwrap();
        let mut config = config(&POINTS);
        config.output_path = Some(path.clone());
        let points = sweep(&config).points;
        assert_eq!(rows(&points), full, "{name}, stored {stored:?}");
        let written = std::fs::read_to_string(&path).unwrap();
        assert_eq!(written, format!("{header}{}\n", full.join("\n")));
    }
    full
}

/// A checkpoint folder and a resume from it leave the counts unchanged.
#[cfg(feature = "sim-observability")]
fn assert_checkpoints_change_nothing(name: &str, sweep: Sweep, full: &[String]) {
    let dir = tempfile::tempdir().unwrap();
    let mut config = config(&POINTS);
    config.checkpoint_dir = Some(dir.path().to_owned());
    assert_eq!(rows(&sweep(&config).points), full, "{name}, checkpoints");
    for lost in [0, 2] {
        std::fs::remove_file(dir.path().join(format!("snr_{lost:04}.json"))).unwrap();
        assert_eq!(rows(&sweep(&config).points), full, "{name}, lost {lost}");
    }
}

fn assert_curve(name: &str, sweep: Sweep) -> Vec<String> {
    let full = assert_points_stand_alone(name, sweep);
    #[cfg(feature = "sim-observability")]
    assert_checkpoints_change_nothing(name, sweep, &full);
    full
}

#[test]
fn product_points_stand_alone() {
    assert_curve("product", product);
}

#[test]
fn ldpc_points_stand_alone_in_both_runners() {
    let sequential = assert_curve("ldpc", ldpc);
    assert_eq!(assert_curve("ldpc parallel", ldpc_parallel), sequential);
}

#[test]
fn gldpc_points_stand_alone_in_both_runners() {
    let sequential = assert_curve("gldpc", gldpc);
    assert_eq!(assert_curve("gldpc parallel", gldpc_parallel), sequential);
}

//! A point's result depends on the seed, the configuration and the point
//! alone: sweeps of product, LDPC and GLDPC codes over other point lists, in
//! other orders and resumed from CSV rows or checkpoints reproduce it.

use gf2_coding::gldpc::{GldpcDecoder, GldpcDecoderConfig, QcGldpcCode};
use gf2_coding::grand::OrbGrandConfig;
use gf2_coding::ldpc::nr_5g::NrBaseGraph;
use gf2_coding::ldpc::nr_5g::{Nr5gRateMatchedCode, Nr5gRateMatchedDecoder};
use gf2_coding::ldpc::QuasiCyclicLdpc;
use gf2_coding::product::{ExtendedBchComponent, ProductCode, TurboDecoder, TurboDecoderConfig};
use gf2_coding::simulation::{
    BpskAwgnChannel, LinkIdentity, SimulationConfig, SimulationError, SimulationResult,
    SimulationResults, SimulationRunner,
};
use gf2_coding::EbN0Db;
use rand::Rng;

/// The sweep of one code with each runner that takes it.
type Sweep = fn(&SimulationConfig) -> Result<SimulationResults, SimulationError>;

fn product(config: &SimulationConfig) -> Result<SimulationResults, SimulationError> {
    let decoder = TurboDecoder::with_config(
        ExtendedBchComponent::ebch_16_11(),
        TurboDecoderConfig {
            max_iterations: 1,
            list_size: 1,
            max_queries: 10,
            ..TurboDecoderConfig::default()
        },
    )
    .unwrap();
    let code = ProductCode::new(ExtendedBchComponent::ebch_16_11());
    let decode = |llrs: &[_]| decoder.decode(llrs).into();
    SimulationRunner::run_with_decoder(&code, decode, &BpskAwgnChannel, config)
}

fn ldpc_decoder() -> (Nr5gRateMatchedCode, Nr5gRateMatchedDecoder) {
    let code = QuasiCyclicLdpc::nr_5g_rate_matched(NrBaseGraph::Bg2, 32, 8).unwrap();
    (code.clone(), Nr5gRateMatchedDecoder::new(code))
}

fn ldpc(config: &SimulationConfig) -> Result<SimulationResults, SimulationError> {
    let (code, mut decoder) = ldpc_decoder();
    SimulationRunner::run_coded_iterative(&code, &mut decoder, &BpskAwgnChannel, config)
}

fn ldpc_parallel(config: &SimulationConfig) -> Result<SimulationResults, SimulationError> {
    let (code, _) = ldpc_decoder();
    let make = || ldpc_decoder().1;
    SimulationRunner::run_coded_iterative_parallel(&code, make, &BpskAwgnChannel, config)
}

fn gldpc_decoder(code: &QcGldpcCode) -> GldpcDecoder {
    let config = GldpcDecoderConfig {
        component: OrbGrandConfig {
            list_size: 1,
            max_queries: 10,
            ..OrbGrandConfig::default()
        },
        ..GldpcDecoderConfig::for_code(code)
    };
    GldpcDecoder::with_config(code.clone(), config)
}

fn gldpc(config: &SimulationConfig) -> Result<SimulationResults, SimulationError> {
    let code = QcGldpcCode::lentmaier_1024();
    let mut decoder = gldpc_decoder(&code);
    SimulationRunner::run_coded_iterative(&code, &mut decoder, &BpskAwgnChannel, config)
}

fn gldpc_parallel(config: &SimulationConfig) -> Result<SimulationResults, SimulationError> {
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
    // Every sweep of this file writes to a directory of its own.
    let part = |text: &str| text.parse().unwrap();
    config.link = Some(LinkIdentity::new(
        part("test code"),
        part("bpsk awgn"),
        part("test decoder"),
    ));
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
    let full = rows(&sweep(&config(&POINTS)).unwrap().points);
    let lists: [&[f64]; 6] = [
        &[2.5, 1.3, 0.0, -2.0],
        &[1.3, -2.0, 2.5, 0.0],
        &[0.0, 2.5],
        &[1.3],
        &[2.5],
        &[1.3, 1.3],
    ];
    for list in lists {
        let points = sweep(&config(list)).unwrap().points;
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
        let points = sweep(&config).unwrap().points;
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
    assert_eq!(
        rows(&sweep(&config).unwrap().points),
        full,
        "{name}, checkpoints"
    );
    for lost in [0, 2] {
        std::fs::remove_file(dir.path().join(format!("snr_{lost:04}.json"))).unwrap();
        assert_eq!(
            rows(&sweep(&config).unwrap().points),
            full,
            "{name}, lost {lost}"
        );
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

fn run_points(config: &SimulationConfig) -> Result<SimulationResults, SimulationError> {
    SimulationRunner::run_points(config, |_, eb_n0_db, stream| {
        let errors = usize::from(stream.frame_rng(0).gen::<u8>()) + 1;
        SimulationResult::from_coded_counts(eb_n0_db, 1000, errors, 3, 3, 3, Some(3))
    })
}

const CODED: [(&str, Sweep); 2] = [("sequential", ldpc), ("parallel", ldpc_parallel)];

fn resumable() -> impl Iterator<Item = (&'static str, Sweep)> {
    CODED
        .into_iter()
        .chain([("run_points", run_points as Sweep)])
}

/// A sweep over [`POINTS`] that finds `stored` as its CSV: the CSV it leaves,
/// or the message of its refusal, which leaves the file as it was.
fn resume(sweep: Sweep, stored: &str, seed: Option<u64>) -> Result<String, String> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("curve.csv");
    std::fs::write(&path, stored).unwrap();
    let mut config = config(&POINTS);
    config.rng_seed = seed;
    config.output_path = Some(path.clone());
    let outcome = std::panic::catch_unwind(|| sweep(&config));
    let left = std::fs::read_to_string(&path).unwrap();
    match outcome {
        Ok(results) => {
            let results = results.unwrap();
            assert_eq!(results.to_csv(true), left);
            Ok(left)
        }
        Err(message) => {
            assert_eq!(left, stored);
            Err(*message.downcast::<String>().unwrap())
        }
    }
}

/// The CSV of a sweep at `seed` and its first `rows` rows with the header.
fn full_and_prefix(sweep: Sweep, seed: u64, rows: usize) -> (String, String) {
    let mut config = config(&POINTS);
    config.rng_seed = Some(seed);
    let full = sweep(&config).unwrap().to_csv(true);
    let prefix = full.lines().take(rows + 1).map(|l| format!("{l}\n"));
    let prefix = prefix.collect();
    (full, prefix)
}

#[test]
fn a_csv_resumes_only_with_the_seed_it_records() {
    for (name, sweep) in resumable() {
        let (full, stored) = full_and_prefix(sweep, 42, 2);
        assert_eq!(resume(sweep, &stored, Some(42)), Ok(full.clone()), "{name}");
        assert_eq!(resume(sweep, &stored, None), Ok(full), "{name}");
        let refusal = resume(sweep, &stored, Some(43)).unwrap_err();
        for part in [
            "seed mismatch",
            "stored:    42",
            "requested: 43",
            "rows stay valid as counts over their own frames",
            "start a fresh file",
        ] {
            assert!(refusal.contains(part), "{name}: {refusal}");
        }
    }
}

#[test]
fn a_csv_without_one_recorded_seed_is_refused() {
    for (name, sweep) in resumable() {
        let (_, stored) = full_and_prefix(sweep, 42, 2);
        // The layout without the seed column, and an empty seed field.
        let with_seed = |line: &str, seed: &str| {
            let mut fields: Vec<_> = line.split(',').collect();
            fields[9] = seed;
            fields.join(",") + "\n"
        };
        let cut = |line: &str| line.rsplitn(3, ',').last().unwrap().to_owned();
        let old: String = stored.lines().map(|l| cut(l) + "\n").collect();
        let mut lines = stored.lines();
        let mut blank = format!("{}\n", lines.next().unwrap());
        blank.extend(lines.map(|l| with_seed(l, "")));
        for file in [&old, &blank] {
            for seed in [Some(42), None] {
                let refusal = resume(sweep, file, seed).unwrap_err();
                assert!(refusal.contains("stored:    no seed"), "{name}: {refusal}");
            }
        }
        let (_, other) = full_and_prefix(sweep, 43, 1);
        let mixed = format!("{stored}{}\n", other.lines().last().unwrap());
        for seed in [Some(42), Some(43), None] {
            let refusal = resume(sweep, &mixed, seed).unwrap_err();
            assert!(refusal.contains("seed mismatch"), "{name}: {refusal}");
        }
    }
}

/// Without a configured seed the CSV's seed also has to match the checkpoints.
#[cfg(feature = "sim-observability")]
fn assert_csv_and_checkpoint_seeds(name: &str, sweep: Sweep) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("curve.csv");
    let mut config = config(&POINTS);
    config.rng_seed = Some(42);
    config.output_path = Some(path.clone());
    config.checkpoint_dir = Some(dir.path().join("checkpoints"));
    let full = sweep(&config).unwrap().to_csv(true);
    config.rng_seed = None;
    assert_eq!(sweep(&config).unwrap().to_csv(true), full, "{name}");

    let (_, other) = full_and_prefix(sweep, 43, 2);
    std::fs::write(&path, &other).unwrap();
    for seed in [None, Some(42), Some(43)] {
        config.rng_seed = seed;
        if seed == Some(42) {
            // The configured seed disagrees with the CSV before checkpoint preflight.
            let refused = std::panic::catch_unwind(|| sweep(&config)).unwrap_err();
            let message = refused.downcast::<String>().unwrap();
            assert!(message.contains("seed mismatch"), "{name}: {message}");
        } else {
            assert!(
                matches!(
                    sweep(&config),
                    Err(SimulationError::ConfigHashMismatch { .. })
                ),
                "{name}"
            );
        }
        assert_eq!(std::fs::read_to_string(&path).unwrap(), other);
    }
}

#[cfg(feature = "sim-observability")]
#[test]
fn csv_and_checkpoints_agree_on_the_seed() {
    for (name, sweep) in CODED {
        assert_csv_and_checkpoint_seeds(name, sweep);
    }
}

#[cfg(feature = "sim-observability")]
#[test]
fn csv_and_checkpoints_agree_on_the_seed_synthetic() {
    assert_csv_and_checkpoint_seeds("run_points", run_points);
}

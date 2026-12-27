//! Integration tests for uncoded BPSK transmission over AWGN: the error
//! probability and CSV export.

use gf2_coding::simulation::{SimulationConfig, SimulationRunner};
use gf2_coding::EbN0Db;

#[test]
fn uncoded_bpsk_ber_matches_the_awgn_error_probability() {
    let mut config = SimulationConfig::quick_test();
    config.eb_n0_points_db = vec![EbN0Db(3.0), EbN0Db(6.0)];
    config.max_frames = 32_768; // In the uncoded runner, each frame is one bit.
    config.min_errors = config.max_frames; // Fixed sample size at each SNR.
    for point in SimulationRunner::run_uncoded_ber(&config).unwrap() {
        let n = point.num_bits as f64;
        assert_eq!(point.num_bits, config.max_frames);
        // Q(sqrt(2 Eb/N0)) = erfc(sqrt(Eb/N0))/2 for antipodal signaling.
        let p = 0.5 * libm::erfc(10f64.powf(point.eb_n0_db.0 / 20.0));
        let sigma = (p * (1.0 - p) / n).sqrt();
        assert!(
            (point.ber - p).abs() <= 6.0 * sigma,
            "at {} dB: observed {}, expected {p} ± {}",
            point.eb_n0_db,
            point.ber,
            6.0 * sigma
        );
    }
}

#[test]
fn test_csv_export_format() {
    let mut config = SimulationConfig::quick_test();
    config.eb_n0_points_db = vec![EbN0Db(3.0)];
    config.min_errors = 50;

    let results = SimulationRunner::run_uncoded_ber(&config).unwrap();

    let csv = SimulationRunner::results_to_csv(&results, true);

    assert!(csv.contains("eb_n0_db"));
    assert!(csv.contains("ber"));
    assert!(csv.contains("num_bits"));
    assert!(csv.contains("num_bit_errors"));

    let lines: Vec<&str> = csv.lines().collect();
    assert_eq!(lines.len(), 2, "Should have header + 1 data row");
}

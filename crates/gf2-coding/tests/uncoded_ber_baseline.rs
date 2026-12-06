//! Integration tests for uncoded BPSK transmission over AWGN: BER bounds and
//! CSV export.

use gf2_coding::info_theory::bi_awgn_capacity;
use gf2_coding::simulation::{SimulationConfig, SimulationRunner, QUICK_TEST_SEED};
use gf2_coding::EbN0Db;
use gf2_coding::EsN0Db;
use rand::{rngs::StdRng, SeedableRng};

#[test]
#[ignore = "sim: uncoded BPSK BER baseline, 100 000 frames"]
fn test_uncoded_ber_at_high_snr() {
    let mut config = SimulationConfig::quick_test();
    config.eb_n0_points_db = vec![EbN0Db(10.0)];
    config.min_errors = 10;
    config.max_frames = 100_000;

    let mut rng = StdRng::seed_from_u64(QUICK_TEST_SEED);
    let results = SimulationRunner::run_uncoded_ber(&config, &mut rng);

    assert_eq!(results.len(), 1);
    assert!(
        results[0].ber < 0.001,
        "BER at 10 dB should be < 0.1%, got {}",
        results[0].ber
    );
}

#[test]
#[ignore = "sim: BER monotonicity, 3 SNR points x 100 000 frames"]
fn test_uncoded_ber_decreases_monotonically() {
    let mut config = SimulationConfig::quick_test();
    config.eb_n0_points_db = vec![EbN0Db(0.0), EbN0Db(3.0), EbN0Db(6.0)];
    config.min_errors = 100;
    config.max_frames = 100_000;

    let mut rng = StdRng::seed_from_u64(QUICK_TEST_SEED);
    let results = SimulationRunner::run_uncoded_ber(&config, &mut rng);

    assert_eq!(results.len(), 3);
    assert!(
        results[1].ber < results[0].ber,
        "BER should decrease: {} > {}",
        results[0].ber,
        results[1].ber
    );
    assert!(
        results[2].ber < results[1].ber,
        "BER should decrease: {} > {}",
        results[1].ber,
        results[2].ber
    );
}

#[test]
fn uncoded_bpsk_ber_matches_the_awgn_error_probability() {
    let mut config = SimulationConfig::quick_test();
    config.eb_n0_points_db = vec![EbN0Db(3.0), EbN0Db(6.0)];
    config.max_frames = 32_768; // In the uncoded runner, each frame is one bit.
    config.min_errors = config.max_frames; // Fixed sample size at each SNR.
    let mut rng = StdRng::seed_from_u64(QUICK_TEST_SEED);
    for point in SimulationRunner::run_uncoded_ber(&config, &mut rng) {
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
#[ignore = "sim: BER vs Shannon, 100 000 frames"]
fn test_ber_far_from_shannon_limit() {
    let mut config = SimulationConfig::quick_test();
    config.eb_n0_points_db = vec![EbN0Db(3.0)];
    config.min_errors = 100;
    config.max_frames = 100_000;

    let mut rng = StdRng::seed_from_u64(QUICK_TEST_SEED);
    let results = SimulationRunner::run_uncoded_ber(&config, &mut rng);

    // Uncoded (rate 1): Es/N0 = Eb/N0 = 3 dB, where capacity is ~0.91 bit,
    // below the transmitted rate 1.0
    let capacity = bi_awgn_capacity(EsN0Db(3.0));
    assert!(
        capacity > 0.9 && capacity < 0.92,
        "Capacity at Es/N0 = 3 dB should be ~0.91, got {}",
        capacity
    );

    assert!(
        results[0].ber > 0.001,
        "BER should be significant at 3 dB for rate 1.0"
    );
}

#[test]
fn test_csv_export_format() {
    let mut config = SimulationConfig::quick_test();
    config.eb_n0_points_db = vec![EbN0Db(3.0)];
    config.min_errors = 50;

    let mut rng = StdRng::seed_from_u64(QUICK_TEST_SEED);
    let results = SimulationRunner::run_uncoded_ber(&config, &mut rng);

    let csv = SimulationRunner::results_to_csv(&results, true);

    assert!(csv.contains("eb_n0_db"));
    assert!(csv.contains("ber"));
    assert!(csv.contains("num_bits"));
    assert!(csv.contains("num_bit_errors"));

    let lines: Vec<&str> = csv.lines().collect();
    assert_eq!(lines.len(), 2, "Should have header + 1 data row");
}

#[cfg(test)]
mod property_tests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        #[ignore = "sim: proptest Monte Carlo, 20+ SNR points x 10 000 frames each"]
        fn ber_bounded_by_half(eb_n0_db in -5.0..20.0) {
            let mut config = SimulationConfig::quick_test();
            config.eb_n0_points_db = vec![EbN0Db(eb_n0_db)];
            config.min_errors = 10;
            config.max_frames = 10_000;

            let mut rng = StdRng::seed_from_u64(QUICK_TEST_SEED);
            let results = SimulationRunner::run_uncoded_ber(&config, &mut rng);

            prop_assert!(results[0].ber <= 0.5,
                "BER {} exceeds 0.5 at Eb/N0 = {} dB", results[0].ber, eb_n0_db);
            prop_assert!(results[0].ber >= 0.0,
                "BER {} is negative at Eb/N0 = {} dB", results[0].ber, eb_n0_db);
        }
    }
}

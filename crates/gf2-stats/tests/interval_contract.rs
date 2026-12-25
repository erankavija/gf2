//! Contract of the confidence intervals.

use gf2_stats::intervals::{
    clopper_pearson_interval, wilson_interval, CriticalValue, CriticalValueError,
};
use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};

const LEVEL_95: f64 = 0.95;
const ENDPOINT_TOLERANCE: f64 = 3e-12;

#[test]
fn z_95_is_the_full_precision_two_sided_critical_value() {
    assert_eq!(CriticalValue::Z_95.get(), 1.959_963_984_540_054);
}

#[test]
fn critical_value_admits_finite_non_negative_numbers() {
    for z in [0.0, 1.0, f64::MAX] {
        assert_eq!(CriticalValue::new(z).map(CriticalValue::get), Ok(z));
    }
    for z in [-1.0, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(CriticalValue::new(z), Err(CriticalValueError(z)));
    }
    assert!(CriticalValue::new(f64::NAN).is_err());
}

#[test]
fn count_api_matches_a_hand_computed_zero_count() {
    let (lower, upper) = wilson_interval(0, 50, CriticalValue::Z_95);
    assert_eq!(lower, 0.0);
    assert!((upper - 0.071_347_599_133_358_72).abs() <= 1e-12);
}

#[test]
fn count_api_matches_a_hand_computed_all_success_count() {
    let (lower, upper) = wilson_interval(50, 50, CriticalValue::Z_95);
    assert!((lower - 0.928_652_400_866_641_4).abs() <= 1e-12);
    assert_eq!(upper, 1.0);
}

#[test]
fn count_api_does_not_require_sample_storage() {
    let successes = 2_857_143;
    let trials = 20_000_000;
    let (lower, upper) = wilson_interval(successes, trials, CriticalValue::Z_95);
    assert!(lower <= successes as f64 / trials as f64);
    assert!(successes as f64 / trials as f64 <= upper);
}

/// Computes a binomial probability by its finite recurrence.  This is kept in
/// the contract test rather than sharing the estimator's beta-CDF routine, so
/// that it independently validates the defining binomial-tail equations.
fn binomial_probability(successes: u64, trials: u64, probability: f64) -> f64 {
    let mut term = (1.0 - probability).powf(trials as f64);
    for k in 0..successes {
        term *= (trials - k) as f64 / (k + 1) as f64;
        term *= probability / (1.0 - probability);
    }
    term
}

fn binomial_lower_tail(successes: u64, trials: u64, probability: f64) -> f64 {
    (0..=successes)
        .map(|k| binomial_probability(k, trials, probability))
        .sum()
}

fn binomial_upper_tail(successes: u64, trials: u64, probability: f64) -> f64 {
    (successes..=trials)
        .map(|k| binomial_probability(k, trials, probability))
        .sum()
}

/// Independently inverts the finite binomial tails that define the equal-tailed
/// Clopper-Pearson interval.  The small trial counts below avoid underflow in
/// this direct probability recurrence.
fn binomial_tail_interval(successes: u64, trials: u64, level: f64) -> (f64, f64) {
    let tail_probability = (1.0 - level) / 2.0;

    let lower = if successes == 0 {
        0.0
    } else {
        let mut low = 0.0;
        let mut high = 1.0;
        for _ in 0..100 {
            let midpoint = (low + high) / 2.0;
            if binomial_upper_tail(successes, trials, midpoint) < tail_probability {
                low = midpoint;
            } else {
                high = midpoint;
            }
        }
        (low + high) / 2.0
    };

    let upper = if successes == trials {
        1.0
    } else {
        let mut low = 0.0;
        let mut high = 1.0;
        for _ in 0..100 {
            let midpoint = (low + high) / 2.0;
            if binomial_lower_tail(successes, trials, midpoint) > tail_probability {
                low = midpoint;
            } else {
                high = midpoint;
            }
        }
        (low + high) / 2.0
    };

    (lower, upper)
}

#[test]
fn clopper_pearson_matches_independent_binomial_tail_inversion() {
    for (successes, trials) in [(0, 50), (17, 50), (50, 50)] {
        let actual = clopper_pearson_interval(successes, trials, LEVEL_95);
        let expected = binomial_tail_interval(successes, trials, LEVEL_95);
        assert!(
            (actual.0 - expected.0).abs() <= ENDPOINT_TOLERANCE,
            "lower endpoint differs for {successes}/{trials}: {actual:?} vs {expected:?}"
        );
        assert!(
            (actual.1 - expected.1).abs() <= ENDPOINT_TOLERANCE,
            "upper endpoint differs for {successes}/{trials}: {actual:?} vs {expected:?}"
        );
    }
}

#[test]
fn clopper_pearson_is_well_formed_at_large_counts() {
    let (lower, upper) = clopper_pearson_interval(2_857_143, 20_000_000, LEVEL_95);
    assert!(lower.is_finite() && upper.is_finite());
    assert!(0.0 <= lower && lower <= upper && upper <= 1.0);
}

#[test]
fn clopper_pearson_empirically_covers_small_probability_regime() {
    // A fixed seed makes this a repeatable simulation.  At N = 20 and p =
    // 0.01, the 95% Clopper-Pearson interval has ample conservative coverage;
    // 20,000 repeated binomial draws retain that margin without a flaky test.
    const TRIALS: u64 = 20;
    const PROBABILITY: f64 = 0.01;
    const REPLICATES: u64 = 20_000;

    let intervals: Vec<_> = (0..=TRIALS)
        .map(|successes| clopper_pearson_interval(successes, TRIALS, LEVEL_95))
        .collect();
    let mut rng = StdRng::seed_from_u64(0xD1B6_A182_95C0_0001);
    let mut covered = 0;
    for _ in 0..REPLICATES {
        let successes = (0..TRIALS)
            .filter(|_| rng.gen::<f64>() < PROBABILITY)
            .count() as u64;
        let (lower, upper) = intervals[successes as usize];
        covered += u64::from(lower <= PROBABILITY && PROBABILITY <= upper);
    }

    let empirical_coverage = covered as f64 / REPLICATES as f64;
    assert!(
        empirical_coverage >= LEVEL_95,
        "coverage {empirical_coverage} is below nominal {LEVEL_95}"
    );
}

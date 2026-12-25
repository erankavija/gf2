//! Contract of the weighted-run reduction.

use gf2_stats::weighted::{
    ExactRatio, ExponentHistogram, ScaledStudentInterval, WeightedError, WeightedRuns,
};

fn ratio(numerator: u64, denominator: u64) -> ExactRatio {
    ExactRatio::new(numerator, denominator).unwrap()
}

#[test]
fn exact_ratios_are_reduced_ordered_and_refuse_a_zero_denominator() {
    let half = ratio(32, 64);
    assert_eq!(half, ratio(1, 2));
    assert_eq!(half.numerator(), &1_u8.into());
    assert_eq!(half.denominator(), &2_u8.into());
    assert_eq!(half.decimal_pair(), ("1".into(), "2".into()));
    assert_eq!(ratio(0, 65).decimal_pair(), ("0".into(), "1".into()));
    assert!(ratio(63, 65) < ratio(64, 65));
    assert!(ratio(1, 2) > ratio(1, 3));
    assert_eq!(
        ExactRatio::new(1_u8, 0_u8),
        Err(WeightedError::ZeroDenominator)
    );
}

#[test]
fn exact_exponent_histograms_drive_weighted_run_statistics() {
    let mut first = ExponentHistogram::new(3, 12).unwrap();
    first.record_many(2, 3).unwrap();
    first.record(5).unwrap();
    let mut second = ExponentHistogram::new(3, 12).unwrap();
    second.record_many(3, 4).unwrap();

    let summary = WeightedRuns::from_histograms(vec![first, second]).unwrap();
    assert_eq!(summary.sample_count(), 8);
    assert_eq!(summary.weight_sum(), &ratio(118, 243));
    assert_eq!(summary.squared_weight_sum(), &ratio(2_512, 59_049));
    assert_eq!(summary.mean(), &ratio(59, 972));
    assert_eq!(summary.run_means(), [ratio(41, 486), ratio(1, 27)]);
    assert_eq!(summary.final_weight_ess(), &ratio(3_481, 628));
    assert_eq!(summary.ess_fraction(), ratio(3_481, 5_024));
    assert_eq!(summary.largest_weight_share(), ratio(27, 118));
    assert_eq!(summary.largest_run_mean_share(), ratio(41, 59));
    assert!(summary.ess_fraction_at_least(&ratio(1, 100)));
    assert!(summary.ess_fraction_at_least(&ratio(3_481, 5_024)));
    assert!(!summary.ess_fraction_at_least(&ratio(3_482, 5_024)));
    assert_eq!(summary.run_count(), 2);
}

#[test]
fn scaled_student_interval_contains_without_absolute_float_conversion() {
    let mut runs = Vec::new();
    for exponent in 1_000..1_032 {
        let mut histogram = ExponentHistogram::new(3, 3_072).unwrap();
        histogram.record_many(exponent, 16).unwrap();
        runs.push(histogram);
    }
    let summary = WeightedRuns::from_histograms(runs).unwrap();
    let critical = ratio(1_019_756_723, 500_000_000);
    let interval = summary.student_interval(critical.clone()).unwrap();

    assert!(interval.contains_exact(summary.mean()));
    assert!(interval.render_outward(18).unwrap().lower.contains('e'));

    let reconstructed = ScaledStudentInterval::from_exact_independent_runs(
        summary.mean().clone(),
        summary.independent_run_variance().unwrap().clone(),
        critical,
        32,
        3,
        1_000,
    )
    .unwrap();
    assert_eq!(
        reconstructed.render_outward(18).unwrap(),
        interval.render_outward(18).unwrap()
    );
}

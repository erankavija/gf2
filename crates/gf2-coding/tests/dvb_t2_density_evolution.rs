//! Numerical comparisons for `@/issue/52a71049`.

use gf2_coding::ldpc::density_evolution::{DeConfig, DeThreshold, Ensemble};
use gf2_coding::ldpc::dvb_t2::{density_evolution, FrameSize};
use gf2_coding::ldpc::LdpcCode;
use gf2_coding::CodeRate;
use gf2_coding::EbN0Db;
use std::collections::BTreeMap;

const SAMPLE_COUNT: usize = 65_536;
const TARGET: f64 = 1e-4;

fn plain_ensemble(code: &LdpcCode) -> Ensemble {
    fn edge_weights(degrees: impl Iterator<Item = usize>) -> Vec<(usize, f64)> {
        let mut counts = BTreeMap::<_, usize>::new();
        for degree in degrees {
            *counts.entry(degree).or_default() += degree;
        }
        counts
            .into_iter()
            .map(|(degree, edges)| (degree, edges as f64))
            .collect()
    }

    let h = code.parity_check_matrix();
    let lambda = edge_weights((0..h.cols()).map(|col| h.col_iter(col).len()));
    let rho = edge_weights((0..h.rows()).map(|row| h.row_iter(row).len()));
    Ensemble::degree_distributions(&lambda, &rho).unwrap()
}

fn assert_valid_threshold(result: DeThreshold, config: &DeConfig) {
    assert!(result.failing_eb_n0_db.0.is_finite() && result.passing_eb_n0_db.0.is_finite());
    assert!(result.failing_eb_n0_db < result.passing_eb_n0_db);
    assert!(result.passing_eb_n0_db.0 - result.failing_eb_n0_db.0 <= config.threshold_precision_db);
}

fn normal_thresholds(cap: usize) {
    let rate = CodeRate::Rate1_2;
    let config = DeConfig::dvb_t2(SAMPLE_COUNT, cap, TARGET, [EbN0Db(0.0), EbN0Db(2.0)]);
    let code = LdpcCode::dvb_t2_normal(rate);
    let models = [
        ("plain", plain_ensemble(&code)),
        (
            "staircase",
            density_evolution::ensemble(FrameSize::Normal, rate).unwrap(),
        ),
    ];
    eprintln!("DVB-T2 normal rate 1/2 {config:?}");
    for (name, ensemble) in models {
        let threshold = ensemble.threshold(&config, 0.875).unwrap();
        eprintln!("{name}: {threshold:?}");
        assert_valid_threshold(threshold, &config);
    }
}

#[test]
#[ignore = "slow: DVB-T2 normal rate 1/2 NMS 0.875 threshold at cap 50 in both ensembles"]
fn normal_rate_1_2_cap_50() {
    normal_thresholds(50);
}

#[test]
#[ignore = "slow: DVB-T2 normal rate 1/2 NMS 0.875 threshold at cap 200 in both ensembles"]
fn normal_rate_1_2_cap_200() {
    normal_thresholds(200);
}

fn short_factor_search(name: &str, ensemble: Ensemble) {
    let config = DeConfig::dvb_t2(SAMPLE_COUNT, 200, TARGET, [EbN0Db(0.0), EbN0Db(4.0)]);
    eprintln!("Short (16200, 7200) {name} {config:?}");
    let result = ensemble.optimal_factor(&config).unwrap();
    eprintln!("{name}: {result:?}");
    assert_eq!(result.per_factor.len(), config.factor_grid.len());
    for (&factor, &threshold) in config.factor_grid.iter().zip(&result.per_factor) {
        assert_eq!(threshold.factor, factor);
        assert_valid_threshold(threshold, &config);
    }
}

#[test]
#[ignore = "slow: full NMS factor grid for the DVB-T2 (16200, 7200) plain ensemble"]
fn short_rate_1_2_plain_factor_search() {
    short_factor_search(
        "plain",
        plain_ensemble(&LdpcCode::dvb_t2_short(CodeRate::Rate1_2)),
    );
}

#[test]
#[ignore = "slow: full NMS factor grid for the DVB-T2 (16200, 7200) staircase ensemble"]
fn short_rate_1_2_staircase_factor_search() {
    short_factor_search(
        "staircase",
        density_evolution::ensemble(FrameSize::Short, CodeRate::Rate1_2).unwrap(),
    );
}

#[test]
#[ignore = "slow: full NMS factor grid for the published Zhang (16200, 7200) plain ensemble"]
fn zhang_16200_7200_plain_factor_search() {
    // Zhang et al., GLOBECOM 2005, doi:10.1109/glocom.2005.1577841, §VII.
    let lambda = [(1, 0.00002), (2, 0.38803), (3, 0.31344), (8, 0.29851)];
    let rho = [
        (3, 0.00006),
        (4, 0.14917),
        (5, 0.29851),
        (6, 0.44777),
        (7, 0.10449),
    ];
    short_factor_search(
        "Zhang et al. plain",
        Ensemble::degree_distributions(&lambda, &rho).unwrap(),
    );
}

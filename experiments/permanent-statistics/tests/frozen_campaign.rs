//! Mathematical anchors and disjoint validation streams of the campaign.
use gf2_algebra::permanent::try_visit_permanent_anchor_matrices;
use permanent_statistics::campaign::CampaignConfig;
use serde::Deserialize;
use std::path::PathBuf;

/// Address namespace of the validation evidence in `@/issue/02b8137c`.
const SEPTEMBER_ROOT_SEED: u64 = 0x4453_4b2f_0000_0001;
const SEPTEMBER_STREAM_INDEX: u64 = 0;

#[derive(Deserialize)]
struct Preregistration {
    disjoint_from: Prior,
    anchors: Vec<Anchor>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Prior {
    issue: String,
    root_seed: u64,
    stream_index: u64,
}
#[derive(Deserialize)]
struct Anchor {
    q: u8,
    n: u16,
    expected_permanent_zero_count: u64,
}

fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}
fn config() -> CampaignConfig {
    CampaignConfig::load(&crate_dir().join("config/campaign.json")).unwrap()
}
fn preregistration() -> Preregistration {
    let bytes = std::fs::read(crate_dir().join("preregistration.json")).unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[test]
fn validation_addresses_differ_from_the_september_ones() {
    let config = config();
    let validation = &config.validation;
    assert_ne!(validation.root_seed, SEPTEMBER_ROOT_SEED);
    assert_ne!(validation.root_seed, config.root_seed);
    let anchors: Vec<_> = validation.anchors.iter().map(|a| (a.q, a.n)).collect();
    let september: Vec<_> = [(3, 1..=4), (5, 1..=3), (7, 1..=3)]
        .into_iter()
        .flat_map(|(q, orders)| orders.map(move |n| (q, n)))
        .collect();
    assert_eq!(anchors, september);
    let mut indices = Vec::new();
    for anchor in &validation.anchors {
        assert_ne!(anchor.stream_index, SEPTEMBER_STREAM_INDEX);
        indices.push(anchor.stream_index);
    }
    indices.sort_unstable();
    indices.dedup();
    assert_eq!(indices.len(), anchors.len());
    let prior = preregistration().disjoint_from;
    assert_eq!(prior.issue, "02b8137c");
    assert_eq!(prior.root_seed, SEPTEMBER_ROOT_SEED);
    assert_eq!(prior.stream_index, SEPTEMBER_STREAM_INDEX);
}

#[test]
fn tractable_preregistered_zero_counts_match_enumeration() {
    fn zeros<const Q: u64>(n: usize) -> String {
        try_visit_permanent_anchor_matrices::<Q, std::convert::Infallible, _>(n, |_, _| Ok(()))
            .unwrap()
            .zero_count()
            .to_string()
    }
    for anchor in preregistration().anchors {
        let count = match (anchor.q, anchor.n) {
            (3, 1..=3) => zeros::<3>(usize::from(anchor.n)),
            (5, 1..=2) => zeros::<5>(usize::from(anchor.n)),
            (7, 1..=2) => zeros::<7>(usize::from(anchor.n)),
            _ => continue,
        };
        assert_eq!(count, anchor.expected_permanent_zero_count.to_string());
    }
}

//! The driver measures only a gf2 arm whose checked build matches it.

use std::fs;
use std::path::Path;
use std::process::Command;

use experiments_common::Sha256Digest;
use serde_json::{json, Value};

/// Runs a zero-deadline indication from a copy of the driver beside stand-in
/// executables and returns its diagnostic and its run records.
fn indicate(root: &Path, record: Option<Value>) -> (String, Vec<Value>) {
    let bin = root.join("bin");
    let results = root.join("results");
    fs::create_dir_all(&bin).unwrap();
    let driver = bin.join("gfpn-compare");
    fs::copy(env!("CARGO_BIN_EXE_gfpn-compare"), &driver).unwrap();
    for name in ["gfpn-gf2-arm", "gfpn-fixture"] {
        fs::write(bin.join(name), name).unwrap();
    }
    let path = bin.join("gfpn-gf2-arm.build.json");
    match record {
        Some(record) => fs::write(path, record.to_string()).unwrap(),
        None => assert!(!path.exists()),
    }
    let output = Command::new(driver)
        .env("GF2_EXT_ROOT", root)
        .env("GF2_GFPN_COMPARE_OUT", &results)
        .args(["indicate", "7^2/gemm/n64", "--deadline-s", "0"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let log = fs::read_to_string(results.join("indication/execution.jsonl")).unwrap_or_default();
    let records = log
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    (String::from_utf8(output.stderr).unwrap(), records)
}

#[test]
fn an_arm_without_a_checked_build_is_refused_before_a_run_record() {
    let digest = Sha256Digest::of(b"gfpn-gf2-arm");
    let other = Sha256Digest::of(b"other");
    for (record, reason) in [
        (None, "no build record"),
        (
            Some(json!({
                "sha256": other,
                "gf2_core_features": [["parallel"]],
                "gf2_kernels_simd_features": [[]],
            })),
            "changed after its checked build",
        ),
        (
            Some(json!({
                "sha256": digest,
                "gf2_core_features": [[], ["parallel", "test-support"]],
                "gf2_kernels_simd_features": [[]],
            })),
            "gf2-core was built with test-support",
        ),
        (
            Some(json!({
                "sha256": digest,
                "gf2_core_features": [["parallel"]],
                "gf2_kernels_simd_features": [["test-support"]],
            })),
            "gf2-kernels-simd was built with test-support",
        ),
        (
            Some(json!({"sha256": digest, "gf2_core_features": [["parallel"]]})),
            "no gf2-kernels-simd features",
        ),
    ] {
        let root = tempfile::tempdir().unwrap();
        let (diagnostic, records) = indicate(root.path(), record);
        assert!(diagnostic.contains(reason), "{diagnostic}");
        assert!(records.is_empty(), "{records:?}");
    }
}

#[test]
fn a_run_record_states_the_features_of_the_timed_arm() {
    let root = tempfile::tempdir().unwrap();
    let features = json!([[], ["bench-seed", "parallel"]]);
    let record = json!({
        "sha256": Sha256Digest::of(b"gfpn-gf2-arm"),
        "gf2_core_features": features,
        "gf2_kernels_simd_features": [[]],
    });
    let (diagnostic, records) = indicate(root.path(), Some(record));
    assert!(diagnostic.contains("deadline exceeded"), "{diagnostic}");
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["gf2_core_features"], features);
}

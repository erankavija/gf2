//! The driver measures only a gf2 arm whose checked build matches it, and a
//! window only with every reference client it needs.

use std::fs;
use std::path::Path;
use std::process::Command;

use experiments_common::Sha256Digest;
use serde_json::{json, Value};

struct Refused {
    report: String,
    diagnostic: String,
    records: Vec<Value>,
}

/// Runs `mode` with a zero deadline from a copy of the driver beside stand-in
/// executables, with no reference client under `root`.
fn refused(root: &Path, record: Option<Value>, mode: [&str; 2]) -> Refused {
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
        .args(mode)
        .args(["--deadline-s", "0"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let snapshot = if mode[0] == "window" {
        mode[1]
    } else {
        "indication"
    };
    let log =
        fs::read_to_string(results.join(snapshot).join("execution.jsonl")).unwrap_or_default();
    let records = log
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    Refused {
        report: String::from_utf8(output.stdout).unwrap(),
        diagnostic: String::from_utf8(output.stderr).unwrap(),
        records,
    }
}

fn indicate(root: &Path, record: Option<Value>) -> (String, Vec<Value>) {
    let run = refused(root, record, ["indicate", "7^2/gemm/n64"]);
    (run.diagnostic, run.records)
}

fn checked_build() -> Value {
    json!({
        "sha256": Sha256Digest::of(b"gfpn-gf2-arm"),
        "gf2_core_features": [["parallel"]],
        "gf2_kernels_simd_features": [[]],
    })
}

/// The configured arms whose `pairs` name a pair that satisfies `selected`.
fn arms_on(selected: impl Fn(&str) -> bool) -> Vec<String> {
    let arms: Vec<Value> = serde_json::from_str(include_str!("../arms.json")).unwrap();
    arms.iter()
        .filter(|arm| {
            arm["pairs"]
                .as_array()
                .is_none_or(|pairs| pairs.iter().any(|pair| selected(pair.as_str().unwrap())))
        })
        .map(|arm| arm["name"].as_str().unwrap().to_owned())
        .collect()
}

fn listed_arms(text: &str, prefix: &str) -> Vec<String> {
    let line = text.lines().find_map(|line| line.split_once(prefix));
    let (_, names) = line.unwrap_or_else(|| panic!("no arms listed: {text}"));
    names.trim().split(", ").map(str::to_owned).collect()
}

#[test]
fn a_window_without_its_reference_clients_is_refused_before_a_run_record() {
    let root = tempfile::tempdir().unwrap();
    let run = refused(root.path(), Some(checked_build()), ["window", "missing"]);
    let expected = arms_on(|_| true);
    assert!(!expected.is_empty());
    let prefix = "window refused: client or library missing for the arms ";
    assert_eq!(listed_arms(&run.diagnostic, prefix), expected);
    assert!(run.records.is_empty(), "{:?}", run.records);
}

#[test]
fn an_indication_names_its_missing_reference_arms_and_goes_on() {
    let root = tempfile::tempdir().unwrap();
    let cell = ["indicate", "7^2/gemm/n64"];
    let run = refused(root.path(), Some(checked_build()), cell);
    let expected = arms_on(|pair| pair == "gemm/7^2");
    assert!(!expected.is_empty());
    let prefix = "indication without the missing arms ";
    assert_eq!(listed_arms(&run.report, prefix), expected);
    assert!(
        run.diagnostic.contains("deadline exceeded"),
        "{}",
        run.diagnostic
    );
    assert_eq!(run.records.len(), 1);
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

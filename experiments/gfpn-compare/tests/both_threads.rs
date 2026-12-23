//! An indication of a listed cell produces and reports a reading from each calling thread.

use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;

use experiments_common::Sha256Digest;
use serde_json::{json, Value};

/// A reference client that computes with the gf2 arm. Like the real clients it does not
/// name its calling thread.
const REFERENCE: &str = r#"#!/usr/bin/env python3
import json, pathlib, subprocess, sys
arm = pathlib.Path(__file__).resolve().parents[3] / "bin/gfpn-gf2-arm"
args = sys.argv[1:]
for option in ("--repr", "--mul"):
    at = args.index(option)
    del args[at:at + 2]
reply = json.loads(subprocess.run([arm, *args], check=True, capture_output=True).stdout)
del reply["calling_thread"]
print(json.dumps(reply))
"#;

#[test]
fn an_indication_of_a_listed_cell_reads_it_from_both_threads() {
    let root = tempfile::tempdir().unwrap();
    let bin = root.path().join("bin");
    let client = root.path().join("47c1538f/native/bin/flint_arm");
    fs::create_dir_all(&bin).unwrap();
    fs::create_dir_all(client.parent().unwrap()).unwrap();
    fs::write(&client, REFERENCE).unwrap();
    fs::set_permissions(&client, fs::Permissions::from_mode(0o755)).unwrap();
    for (name, built) in [
        ("gfpn-compare", env!("CARGO_BIN_EXE_gfpn-compare")),
        ("gfpn-gf2-arm", env!("CARGO_BIN_EXE_gfpn-gf2-arm")),
        ("gfpn-fixture", env!("CARGO_BIN_EXE_gfpn-fixture")),
    ] {
        fs::copy(built, bin.join(name)).unwrap();
    }
    let build = json!({
        "sha256": Sha256Digest::of_file(&bin.join("gfpn-gf2-arm")).unwrap(),
        "gf2_core_features": [["parallel"]],
        "gf2_kernels_simd_features": [[]],
    });
    fs::write(bin.join("gfpn-gf2-arm.build.json"), build.to_string()).unwrap();

    let output = Command::new(bin.join("gfpn-compare"))
        .env("GF2_EXT_ROOT", root.path())
        .env("GF2_GFPN_COMPARE_OUT", root.path().join("results"))
        .args(["indicate", "7^2/gemm/n64", "--budget", "core-set"])
        .args(["--deadline-s", "3600"])
        .output()
        .unwrap();
    let report = String::from_utf8(output.stdout).unwrap();
    let diagnostic = String::from_utf8(output.stderr).unwrap();
    assert!(output.status.success(), "{report}{diagnostic}");

    let log = fs::read_to_string(root.path().join("results/indication/execution.jsonl")).unwrap();
    let records: Vec<Value> = log
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let threads = |event: &str| -> BTreeSet<(String, String)> {
        records
            .iter()
            .filter(|record| record["event"] == event)
            .map(|record| &record[event])
            .filter(|call| call["arm"].as_str().unwrap().starts_with("gf2"))
            .filter_map(|call| {
                let text = |key: &str| call[key].as_str().map(str::to_owned);
                Some((text("arm")?, text("calling_thread")?))
            })
            .collect()
    };
    for event in ["check", "sample"] {
        let threads = threads(event);
        for (arm, thread) in [("gf2", "main"), ("gf2-pool-worker", "pool-worker")] {
            assert!(
                threads.contains(&(arm.into(), thread.into())),
                "{event}: {threads:?}"
            );
        }
    }

    let line = |text: &str| report.lines().find(|line| line.contains(text));
    let first = line("both_readings=").expect(&report);
    assert!(first.contains("calling_thread=main"), "{report}");
    assert!(
        ["both_readings=pass", "both_readings=fail"]
            .iter()
            .any(|state| first.contains(state)),
        "{report}"
    );
    let second = line("calling_thread=pool-worker").expect(&report);
    assert!(second.contains("ratio="), "{report}");
    assert!(!second.contains("ratio=none"), "{report}");
}

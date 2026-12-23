//! A window goes on after a unit with a wrong reference product and names it at its end;
//! a start check names the same units without timing.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output};

use experiments_common::{ExecutionLog, Sha256Digest};
use serde_json::{json, Value};

/// A reference client that computes with the gf2 arm and spoils its product over two fields.
const REFERENCE: &str = r#"#!/usr/bin/env python3
import json, pathlib, subprocess, sys
args = dict(zip(sys.argv[1::2], sys.argv[2::2]))
arm = pathlib.Path(__file__).resolve().parent / "gfpn-gf2-arm"
reply = json.loads(subprocess.run([arm, *sys.argv[1:]], check=True, capture_output=True).stdout)
del reply["calling_thread"]
if args["--cell"].startswith(("7^2/", "31^2/")):
    product = pathlib.Path(args["--out"]) / "C.bin"
    words = bytearray(product.read_bytes())
    words[0] = (words[0] + 1) % 7
    product.write_bytes(words)
print(json.dumps(reply))
"#;

const UNITS: &str = "7^2/gemm/n64 one-core\n7^3/gemm/n64 one-core\n31^2/gemm/n64 one-core\n";
const FAILED: &str = "2 units failed: 7^2/gemm/n64 one-core, 31^2/gemm/n64 one-core";

fn git(root: &Path, args: &[&str]) {
    let status = Command::new("git")
        .current_dir(root)
        .args(["-c", "user.name=test", "-c", "user.email=test@localhost"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .status()
        .unwrap();
    assert!(status.success());
}

/// A repository with one configured reference, the built binaries and a units file.
fn setup() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    let bin = root.path().join("bin");
    let config = root.path().join("experiments/gfpn-compare");
    fs::create_dir_all(&bin).unwrap();
    fs::create_dir_all(&config).unwrap();
    let client = bin.join("reference");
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
    let arms = json!([{ "name": "reference", "command": [client], "denominator": "native" }]);
    fs::write(config.join("arms.json"), arms.to_string()).unwrap();
    fs::write(root.path().join("units"), UNITS).unwrap();
    git(root.path(), &["init", "-q"]);
    git(
        root.path(),
        &["commit", "-q", "--allow-empty", "-m", "root"],
    );
    root
}

fn run(root: &Path, args: &[&str]) -> Output {
    Command::new(root.join("bin/gfpn-compare"))
        .current_dir(root)
        .env("GF2_GFPN_COMPARE_OUT", root.join("results"))
        .args(args)
        .args(["--units", "units", "--deadline-s", "3600"])
        .output()
        .unwrap()
}

#[test]
fn a_window_times_the_units_after_a_failed_one_and_names_the_failed_ones() {
    let root = setup();
    let output = run(root.path(), &["window", "snapshot"]);
    let diagnostic = String::from_utf8(output.stderr).unwrap();
    assert!(!output.status.success());
    assert!(diagnostic.contains(FAILED), "{diagnostic}");

    let log = root.path().join("results/snapshot/execution.jsonl");
    let units: Vec<Value> = ExecutionLog::read::<Value>(&log)
        .unwrap()
        .into_iter()
        .filter(|record| record["event"] == "unit")
        .map(|record| record["unit"].clone())
        .collect();
    let state: Vec<_> = units
        .iter()
        .map(|unit| {
            let timed = !unit["samples"].as_array().unwrap().is_empty();
            (
                unit["cell"]["field"].as_str().unwrap(),
                timed,
                unit["complete"] == true,
            )
        })
        .collect();
    assert_eq!(
        state,
        [
            ("7^2", false, false),
            ("7^3", true, true),
            ("31^2", false, false)
        ]
    );
}

#[test]
fn a_start_check_names_every_unit_that_would_fail_without_timing() {
    let root = setup();
    let output = run(root.path(), &["start-check"]);
    let report = String::from_utf8(output.stdout).unwrap();
    let diagnostic = String::from_utf8(output.stderr).unwrap();
    assert!(!output.status.success());
    assert!(diagnostic.contains(FAILED), "{diagnostic}");
    let lines: Vec<_> = report.lines().collect();
    assert_eq!(lines.len(), 3, "{report}");
    let failure = "failed: reference arms mismatch gf2: reference";
    assert!(lines[0].starts_with(&format!("start-check 7^2/gemm/n64 one-core {failure}")));
    assert_eq!(lines[1], "start-check 7^3/gemm/n64 one-core ok");
    assert!(lines[2].starts_with(&format!("start-check 31^2/gemm/n64 one-core {failure}")));
    assert!(
        !root.path().join("results").exists(),
        "a start check wrote a log"
    );

    fs::write(root.path().join("units"), "7^3/gemm/n64 one-core\n").unwrap();
    assert!(run(root.path(), &["start-check"]).status.success());
}

#[test]
fn a_unit_without_a_fixture_is_reported_with_its_reason() {
    let root = setup();
    let fixture = root.path().join("bin/gfpn-fixture");
    fs::rename(&fixture, root.path().join("bin/generator")).unwrap();
    let source = r#"#!/bin/sh
case "$2" in 7^3/*) echo "no fixture here" >&2; exit 1 ;; esac
exec "$(dirname "$0")/generator" "$@"
"#;
    fs::write(&fixture, source).unwrap();
    fs::set_permissions(&fixture, fs::Permissions::from_mode(0o755)).unwrap();
    let units = "7^3/gemm/n64 one-core\n3^5/gemm/n64 one-core\n";
    fs::write(root.path().join("units"), units).unwrap();
    for (args, label) in [
        (&["start-check"][..], "start-check"),
        (&["window", "snapshot"][..], "window"),
    ] {
        let output = run(root.path(), args);
        let report = String::from_utf8(output.stdout).unwrap();
        let diagnostic = String::from_utf8(output.stderr).unwrap();
        assert!(!output.status.success());
        assert!(
            diagnostic.contains("1 units failed: 7^3/gemm/n64 one-core"),
            "{diagnostic}"
        );
        let lines: Vec<_> = report.lines().collect();
        assert_eq!(lines.len(), 2, "{report}");
        let failure = "7^3/gemm/n64 one-core failed: fixture: no fixture here";
        assert_eq!(lines[0], format!("{label} {failure}"));
        assert!(
            lines[1].starts_with(&format!("{label} 3^5/gemm/n64 ")),
            "{report}"
        );
    }
}

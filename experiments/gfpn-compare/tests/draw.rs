use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

use serde_json::Value;

fn flint_arm() -> (String, String) {
    let arms: Vec<Value> = serde_json::from_str(include_str!("../arms.json")).unwrap();
    arms.iter()
        .find_map(|arm| {
            let args = arm["command"].as_array()?;
            let program = args.first()?.as_str()?.strip_prefix("${GF2_EXT_ROOT}/")?;
            (program.ends_with("/flint_arm")
                && args.windows(2).any(|pair| pair == ["--repr", "nmod"]))
            .then(|| (arm["name"].as_str().unwrap().to_owned(), program.to_owned()))
        })
        .expect("configured FLINT limb arm")
}

fn rows(root: &Path, args: &[&str]) -> Vec<Value> {
    let output = Command::new(env!("CARGO_BIN_EXE_gfpn-compare"))
        .env("GF2_EXT_ROOT", root)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn draw_lists_capability_separately_from_sample_eligibility() {
    let root = tempfile::tempdir().unwrap();
    let (arm, program) = flint_arm();
    let program = root.path().join(program);
    fs::create_dir_all(program.parent().unwrap()).unwrap();
    fs::write(
        &program,
        r#"#!/bin/sh
while [ "$1" != "--cell" ]; do shift 2; done
printf '{"cell":"%s","ineligible":"sample rejected"}\n' "$2"
"#,
    )
    .unwrap();
    fs::set_permissions(program, fs::Permissions::from_mode(0o755)).unwrap();

    let listing = rows(root.path(), &["draw", "--seed", "gfpn-d34-test", "--list"]);
    let mut arm_rows = listing.iter().filter(|row| row["arm"] == arm).peekable();
    assert!(arm_rows.peek().is_some());
    for row in arm_rows {
        assert_eq!(row["capability"], "guaranteed");
        assert_eq!(row["outcome"]["status"], "ineligible");
        assert!(row["outcome"]["reason"]
            .as_str()
            .unwrap()
            .contains("sample rejected"));
    }
}

#[test]
fn draw_and_verify_mark_absent_flint_ineligible() {
    let root = tempfile::tempdir().unwrap();
    let (arm, _) = flint_arm();
    let verification = rows(root.path(), &["verify", "--order", "8", "--arm", &arm]);
    let verified = verification
        .iter()
        .find(|row| row["check"]["arm"] == arm)
        .unwrap();
    let listing = rows(root.path(), &["draw", "--seed", "gfpn-d34-test", "--list"]);
    let listed = listing.iter().find(|row| row["arm"] == arm).unwrap();
    assert_eq!(verified["check"]["outcome"]["status"], "ineligible");
    assert_eq!(verified["check"]["outcome"]["reason"], "absent");
    assert_eq!(listed["outcome"], verified["check"]["outcome"]);
}

#[test]
fn working_binary_listing_includes_every_reference_arm() {
    if option_env!("GFPN_OFFGRID_CONFIG").is_some() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let arms: Vec<Value> = serde_json::from_str(include_str!("../arms.json")).unwrap();
    let listing = rows(root.path(), &["draw", "--grid", "offgrid", "--list"]);
    let (flint, _) = flint_arm();
    for degree in [16, 128] {
        let rows: Vec<_> = listing
            .iter()
            .filter(|row| row["field"]["p"] == 2 && row["stratum"]["min_degree"] == degree)
            .collect();
        assert_eq!(rows.len(), arms.len());
        for arm in &arms {
            assert_eq!(
                rows.iter().filter(|row| row["arm"] == arm["name"]).count(),
                1
            );
        }
        let row = rows.iter().find(|row| row["arm"] == flint).unwrap();
        assert_eq!(row["capability"], "guaranteed");
        assert_eq!(row["outcome"]["reason"], "absent");
    }
}

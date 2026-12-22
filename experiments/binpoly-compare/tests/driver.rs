//! The driver against stand-in arms: outcome classification, admission,
//! the run mode, resume and identity refusal.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output};

use serde_json::Value;

const DRIVER: &str = env!("CARGO_BIN_EXE_binpoly-compare");

fn script(dir: &Path, name: &str, body: &str) {
    let path = dir.join(name);
    fs::write(&path, format!("#!/usr/bin/env bash\n{body}\n")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(args)
        .current_dir(dir)
        .status()
        .unwrap();
    assert!(status.success());
}

fn run(experiment: &Path, out: &Path, extra: &[&str]) -> Output {
    Command::new(DRIVER)
        .args([
            "run",
            "--operation",
            "charpoly",
            "--order",
            "4",
            "--qualify",
            "3",
        ])
        .args([
            "--rounds",
            "2",
            "--bound-s",
            "2",
            "--qualify-bound-s",
            "2",
            "--stage",
        ])
        .arg(experiment)
        .arg("--experiment")
        .arg(experiment)
        .arg("--out")
        .arg(out)
        .args(extra)
        .output()
        .unwrap()
}

fn calls(out: &Path) -> Vec<Value> {
    events(out, "call")
}

fn events(out: &Path, kind: &str) -> Vec<Value> {
    fs::read_to_string(out.join("execution.jsonl"))
        .unwrap()
        .lines()
        .filter(|l| !l.is_empty())
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .filter(|e| e["event"] == kind)
        .collect()
}

#[test]
fn outcomes_admission_and_resume() {
    let dir = tempfile::tempdir().unwrap();
    let experiment = dir.path();
    git(experiment, &["init", "-q"]);
    git(
        experiment,
        &["commit", "-q", "--allow-empty", "-m", "fixture"],
    );
    let right = format!("exec {DRIVER} arm \"$@\"");
    script(experiment, "right", &right);
    script(experiment, "excluded", &right);
    // The correct reply with the constant coefficient flipped.
    let wrong = format!(
        "read -r ns len bits < <({DRIVER} arm \"$@\")\n\
         [[ ${{bits:0:1}} == 1 ]] && c=0 || c=1\n\
         echo \"$ns $len $c${{bits:1}}\""
    );
    script(experiment, "wrong", &wrong);
    script(experiment, "crash", "echo boom >&2; exit 3");
    script(experiment, "slow", "exec sleep 30");
    let arms = [
        "right\tcharpoly\teligible\t${STAGE}/right\t",
        "wrong\tcharpoly\teligible\t${STAGE}/wrong\t",
        "crash\tcharpoly\teligible\t${STAGE}/crash\t",
        "slow\tcharpoly\teligible\t${STAGE}/slow\t",
        "absent\tcharpoly\teligible\t${STAGE}/absent\t",
        "excluded\tcharpoly\texcluded\t${STAGE}/excluded\tcrashed before",
        "other\tminpoly\teligible\t${STAGE}/right\t",
    ];
    fs::write(experiment.join("arms.tsv"), arms.join("\n") + "\n").unwrap();
    let out = experiment.join("out");
    let timed_mode = ["--mode", "window"];

    for (extra, message) in [
        (&[][..], "a timed run needs --mode window|indication"),
        (&["--mode", "auto"][..], "unknown mode auto"),
    ] {
        let refused = run(experiment, &out, extra);
        assert!(!refused.status.success());
        assert!(String::from_utf8_lossy(&refused.stderr).contains(message));
        assert!(!out.exists());
    }

    let first = run(experiment, &out, &timed_mode);
    let stdout = String::from_utf8_lossy(&first.stdout);
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let line = |arm: &str| {
        stdout
            .lines()
            .find(|l| l.starts_with(&format!("{arm}\t")))
            .unwrap_or_else(|| panic!("{arm} missing from {stdout}"))
            .to_owned()
    };
    assert!(line("right").contains("3:match\tmatch, match"));
    assert!(line("wrong").contains("3:mismatch at 0"));
    assert!(line("crash").contains("3:crash (exit 3: boom)"));
    assert!(line("slow").contains("3:timeout 2s"));
    assert!(line("absent").contains("3:absent"));
    assert!(line("excluded").contains("3:match\texcluded: crashed before"));
    assert!(!stdout.contains("other\t"));
    assert!(stdout.contains("fastest reference right"));

    let logged = calls(&out);
    let timed: Vec<&str> = logged
        .iter()
        .filter(|c| c["phase"] == "timed")
        .map(|c| c["arm"].as_str().unwrap())
        .collect();
    assert_eq!(timed.len(), 4, "{timed:?}");
    assert!(timed.iter().all(|arm| ["gf2", "right"].contains(arm)));
    assert!(logged
        .iter()
        .filter(|c| c["phase"] == "timed")
        .all(|c| c["ns"].is_u64()));

    assert_eq!(events(&out, "run")[0]["mode"], "window");

    let again = run(experiment, &out, &timed_mode);
    assert!(again.status.success());
    assert_eq!(calls(&out).len(), logged.len());

    let other = run(
        experiment,
        &out,
        &["--mode", "window", "--repeat-within", "3"],
    );
    assert!(!other.status.success());
    assert!(String::from_utf8_lossy(&other.stderr).contains("another identity"));

    let check_out = experiment.join("check");
    let check = run(experiment, &check_out, &["--check"]);
    assert!(check.status.success());
    assert!(calls(&check_out).iter().all(|c| c["ns"].is_null()));
    assert_eq!(events(&check_out, "run")[0]["mode"], "indication");
}

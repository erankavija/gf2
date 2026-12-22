//! The driver against stand-in arms: outcome classification, admission,
//! the run mode, gf2 failures, resume and its refusals.
//!
//! No successful call runs under a deadline: the driver finds a stand-in
//! `timeout` that bounds only the arm named `slow`, which never finishes.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output};

use serde_json::Value;
use tempfile::TempDir;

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

/// A repository holding the arm table, with the stand-in `timeout`.
fn experiment(arms: &[&str]) -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-q"]);
    git(
        dir.path(),
        &["commit", "-q", "--allow-empty", "-m", "fixture"],
    );
    fs::write(dir.path().join("arms.tsv"), arms.join("\n") + "\n").unwrap();
    let timeout = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|d| d.join("timeout"))
        .find(|p| p.is_file())
        .unwrap();
    fs::create_dir(dir.path().join("bin")).unwrap();
    script(
        &dir.path().join("bin"),
        "timeout",
        &format!(
            "[[ $3 == */slow ]] && exec {} \"$1\" 1s \"${{@:3}}\"\nexec \"${{@:3}}\"",
            timeout.display()
        ),
    );
    dir
}

/// The configured bound, which only a hung test reaches.
const BOUND_S: &str = "86400";

fn run(experiment: &Path, out: &Path, extra: &[&str]) -> Output {
    let mut path = experiment.join("bin").into_os_string();
    path.push(":");
    path.push(std::env::var_os("PATH").unwrap());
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
            BOUND_S,
            "--qualify-bound-s",
            BOUND_S,
            "--stage",
        ])
        .arg(experiment)
        .arg("--experiment")
        .arg(experiment)
        .arg("--out")
        .arg(out)
        .args(extra)
        .env("PATH", path)
        .output()
        .unwrap()
}

fn assert_success(output: &Output) {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn assert_failure(output: &Output, message: &str) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(stderr.contains(message), "{stderr}");
}

fn right() -> String {
    format!("exec {DRIVER} arm \"$@\"")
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
    let dir = experiment(&[
        "right\tcharpoly\teligible\t${STAGE}/right\t",
        "wrong\tcharpoly\teligible\t${STAGE}/wrong\t",
        "crash\tcharpoly\teligible\t${STAGE}/crash\t",
        "slow\tcharpoly\teligible\t${STAGE}/slow\t",
        "absent\tcharpoly\teligible\t${STAGE}/absent\t",
        "excluded\tcharpoly\texcluded\t${STAGE}/excluded\tcrashed before",
        "other\tminpoly\teligible\t${STAGE}/right\t",
    ]);
    let experiment = dir.path();
    script(experiment, "right", &right());
    script(experiment, "excluded", &right());
    // The correct reply with the constant coefficient flipped.
    let wrong = format!(
        "read -r ns len bits < <({DRIVER} arm \"$@\")\n\
         [[ ${{bits:0:1}} == 1 ]] && c=0 || c=1\n\
         echo \"$ns $len $c${{bits:1}}\""
    );
    script(experiment, "wrong", &wrong);
    script(experiment, "crash", "echo boom >&2; exit 3");
    script(experiment, "slow", "exec sleep infinity");
    let out = experiment.join("out");
    let timed_mode = ["--mode", "window"];

    for (extra, message) in [
        (&[][..], "a timed run needs --mode window|indication"),
        (&["--mode", "auto"][..], "unknown mode auto"),
    ] {
        let refused = run(experiment, &out, extra);
        assert_failure(&refused, message);
        assert!(!out.exists());
    }

    let first = run(experiment, &out, &timed_mode);
    let stdout = String::from_utf8_lossy(&first.stdout);
    assert_success(&first);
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
    assert!(line("slow").contains(&format!("3:timeout {BOUND_S}s")));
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
    assert_success(&again);
    assert_eq!(calls(&out).len(), logged.len());

    let other = run(
        experiment,
        &out,
        &["--mode", "window", "--repeat-within", "3"],
    );
    assert_failure(&other, "another identity");

    let check_out = experiment.join("check");
    let check = run(experiment, &check_out, &["--check"]);
    assert_success(&check);
    assert!(calls(&check_out).iter().all(|c| c["ns"].is_null()));
    assert_eq!(events(&check_out, "run")[0]["mode"], "indication");
}

#[test]
fn resume_refuses_another_mode() {
    let dir = experiment(&["right\tcharpoly\teligible\t${STAGE}/right\t"]);
    let experiment = dir.path();
    script(experiment, "right", &right());

    for (first, second) in [("window", "indication"), ("indication", "window")] {
        let out = experiment.join(first);
        assert_success(&run(experiment, &out, &["--mode", first]));
        let logged = events(&out, "run").len() + calls(&out).len();
        let refused = run(experiment, &out, &["--mode", second]);
        assert_failure(&refused, &format!("holds a run of mode {first}"));
        assert_eq!(events(&out, "run").len() + calls(&out).len(), logged);
    }
}

#[test]
fn check_and_timed_logs_do_not_resume_each_other() {
    let dir = experiment(&["right\tcharpoly\teligible\t${STAGE}/right\t"]);
    let experiment = dir.path();
    script(experiment, "right", &right());
    let timed = &["--mode", "indication"][..];
    let check = &["--check"][..];

    for (name, first, second) in [("check", check, timed), ("timed", timed, check)] {
        let out = experiment.join(name);
        assert_success(&run(experiment, &out, first));
        assert_failure(&run(experiment, &out, second), "another identity");
    }
}

#[test]
fn a_failed_timed_gf2_call_fails_the_unit_and_its_resume() {
    // Round r rotates [gf2, right, saboteur] left by r, so the saboteur runs
    // just before gf2 in rounds 1 and 2.
    for round in [1, 2] {
        let dir = experiment(&[
            "right\tcharpoly\teligible\t${STAGE}/right\t",
            "saboteur\tcharpoly\teligible\t${STAGE}/saboteur\t",
        ]);
        let experiment = dir.path();
        script(experiment, "right", &right());
        // Spoils the fixture after its own reply to its `round`-th timed call.
        let count = experiment.join("count");
        script(
            experiment,
            "saboteur",
            &format!(
                "{DRIVER} arm \"$@\"\n\
                 if [[ $2 == */input.4 ]]; then\n\
                 echo >>{count}\n\
                 (($(wc -l <{count}) == {round})) && echo ragged >\"$2\"\n\
                 fi\n\
                 true",
                count = count.display()
            ),
        );
        let out = experiment.join("out");
        let extra = ["--mode", "window", "--repeat-within", "1e18"];
        let message = format!("gf2 failed at order 4 in timed round {round}: crash");

        assert_failure(&run(experiment, &out, &extra), &message);
        let logged = calls(&out);
        let failed = logged.last().unwrap();
        assert_eq!(failed["arm"], "gf2");
        assert_eq!(failed["round"], round);
        assert_eq!(failed["outcome"]["status"], "crash");
        assert!(events(&out, "unit").is_empty());

        assert_failure(&run(experiment, &out, &extra), &message);
        assert_eq!(calls(&out).len(), logged.len());
    }
}

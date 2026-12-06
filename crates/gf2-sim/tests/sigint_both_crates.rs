//! One binary-installed SIGINT handler reaches a gf2-sim campaign and a
//! gf2-coding sweep running in the same process through their shared
//! interrupt token.
#![cfg(unix)]

use std::io::{BufRead as _, BufReader};
use std::process::{Command, Stdio};

#[test]
fn sigint_reaches_campaigns_of_both_crates() {
    let dir = gf2_core::test_scratch::scratch("gf2sim-sigint-both");
    let mut child = Command::new(env!("CARGO_BIN_EXE_sigint_probe"))
        .arg(dir.path())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn the probe");
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    assert_eq!(lines.next().unwrap().unwrap(), "ready");
    assert!(Command::new("kill")
        .arg("-INT")
        .arg(child.id().to_string())
        .status()
        .unwrap()
        .success());
    let rest: Vec<String> = lines.map(Result::unwrap).collect();
    let status = child.wait().unwrap();
    assert_eq!(rest, ["gf2-sim interrupted: true"]);
    assert_eq!(
        status.code(),
        Some(1),
        "gf2-coding stops at its point boundary"
    );
}

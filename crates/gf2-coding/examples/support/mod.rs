//! Shared by the smoke ground-truth emitters.
//!
//! The repository root comes from `git rev-parse --show-toplevel` run in this crate's
//! directory, the mechanism of `experiments_common::RepositoryRoot::containing`. A crate
//! under `crates/` cannot depend on `experiments/` (`@/inv/crate-dependency-direction`),
//! so this copy is the cited exception, with its convergence condition tracked in
//! `@/issue/95077f84`.

use std::io;
use std::path::PathBuf;
use std::process::Command;

/// Default location of an emitted vector: `target/reference-benchmarks/<name>` at the
/// repository root, beside the other reference-benchmark output.
///
/// # Errors
///
/// Fails when `git` cannot run or this crate lies outside a checkout.
pub fn reference_benchmark_output(name: &str) -> io::Result<PathBuf> {
    let output = Command::new("git")
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .args(["rev-parse", "--show-toplevel"])
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "git rev-parse --show-toplevel failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    let root = String::from_utf8(output.stdout)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    Ok(PathBuf::from(root.trim_end())
        .join("target/reference-benchmarks")
        .join(name))
}

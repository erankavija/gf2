//! `qc-route-sweep OUT_DIR` runs or resumes the route sweep of
//! [`aff3ct_ldpc_gaps::route_sweep`] over its issue grid, with its execution
//! log in `OUT_DIR`. A stated result needs a quiet host, which the caller
//! arranges.

use aff3ct_ldpc_gaps::route_sweep::{run, SweepConfig};
use experiments_common::RepositoryRoot;
use std::path::Path;
use std::process::ExitCode;

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let [out_dir] = arguments.as_slice() else {
        eprintln!("usage: qc-route-sweep OUT_DIR");
        return ExitCode::from(2);
    };
    let outcome = RepositoryRoot::containing(Path::new("."))
        .map_err(|e| e.to_string())
        .and_then(|root| run(&SweepConfig::issue_grid(), Path::new(out_dir), &root));
    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("qc-route-sweep: {error}");
            ExitCode::FAILURE
        }
    }
}

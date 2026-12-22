//! `refill-cost (--indication | --window) OUT_DIR` runs or resumes the
//! complete-call comparison of [`aff3ct_ldpc_gaps::refill_cost`] over the
//! bundle directories in `GF2_LDPC_BUNDLES`, with its execution log in
//! `OUT_DIR`. `--window` selects the configuration of a stated result, which
//! needs a quiet host that the caller arranges; `--indication` selects the
//! indication configuration and labels its output an indication.

use aff3ct_ldpc_gaps::refill_cost::{run, RefillCostConfig};
use experiments_common::RepositoryRoot;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const INPUT_VAR: &str = "GF2_LDPC_BUNDLES";

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let (config, out_dir) = match arguments.as_slice() {
        [flag, out_dir] if flag == "--indication" => (RefillCostConfig::indication(), out_dir),
        [flag, out_dir] if flag == "--window" => (RefillCostConfig::window(), out_dir),
        _ => {
            eprintln!("usage: refill-cost (--indication | --window) OUT_DIR");
            return ExitCode::from(2);
        }
    };
    let outcome = std::env::var_os(INPUT_VAR)
        .ok_or(format!("{INPUT_VAR} is unset"))
        .and_then(|bundles| {
            let root = RepositoryRoot::containing(Path::new(".")).map_err(|e| e.to_string())?;
            run(
                &config,
                &PathBuf::from(bundles),
                Path::new(out_dir),
                &root,
                &mut std::io::stderr().lock(),
            )
        });
    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("refill-cost: {error}");
            ExitCode::FAILURE
        }
    }
}

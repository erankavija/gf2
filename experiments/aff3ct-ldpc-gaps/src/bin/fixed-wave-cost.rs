//! `fixed-wave-cost [--indication] OUT_DIR` runs or resumes the measurement
//! of [`aff3ct_ldpc_gaps::wave_cost`] over the bundles under
//! `GF2_LDPC_INPUT_ROOT`, with its execution log in `OUT_DIR`. The window
//! configuration measures only under an inherited benchmark lock, as
//! `dev/scripts/ccx1-bench-flock.sh` grants in a benchmark window;
//! `--indication` runs the indication configuration without it.

use aff3ct_ldpc_gaps::wave_cost::{run, WaveCostConfig};
use experiments_common::RepositoryRoot;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const LOCK_PATH: &str = "/tmp/gf2-ccx1.lock";
const INPUT_VAR: &str = "GF2_LDPC_INPUT_ROOT";

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let (config, out_dir) = match arguments.as_slice() {
        [flag, out_dir] if flag == "--indication" => (WaveCostConfig::indication(), out_dir),
        [out_dir] => (WaveCostConfig::window(), out_dir),
        _ => {
            eprintln!("usage: fixed-wave-cost [--indication] OUT_DIR");
            return ExitCode::from(2);
        }
    };
    let locked = if config.indication {
        Ok(())
    } else {
        let path = std::env::var_os("GF2_CCX1_LOCK")
            .filter(|value| !value.is_empty())
            .map_or_else(|| PathBuf::from(LOCK_PATH), PathBuf::from);
        tuning_campaign_support::host::inherited_lock(&path)
            .map(|_| ())
            .map_err(|error| format!("{}: {error}", path.display()))
    };
    let outcome = locked
        .and_then(|()| std::env::var_os(INPUT_VAR).ok_or(format!("{INPUT_VAR} is unset")))
        .and_then(|input_root| {
            let root = RepositoryRoot::containing(Path::new(".")).map_err(|e| e.to_string())?;
            run(
                &config,
                &PathBuf::from(input_root),
                Path::new(out_dir),
                &root,
                &mut std::io::stderr().lock(),
            )
        });
    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("fixed-wave-cost: {error}");
            ExitCode::FAILURE
        }
    }
}

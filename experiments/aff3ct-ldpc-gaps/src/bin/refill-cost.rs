//! `refill-cost [--indication] OUT_DIR` runs or resumes the complete-call
//! comparison of [`aff3ct_ldpc_gaps::refill_cost`] over the bundle
//! directories in `GF2_LDPC_BUNDLES`, with its execution log in `OUT_DIR`.
//! The window configuration measures only with `GF2_BENCH_WINDOW=1` and an
//! inherited benchmark lock, as `dev/scripts/ccx1-bench-flock.sh` grants in
//! a benchmark window; `--indication` runs the indication configuration
//! without either and labels its output an indication.

use aff3ct_ldpc_gaps::refill_cost::{run, RefillCostConfig};
use experiments_common::RepositoryRoot;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const LOCK_PATH: &str = "/tmp/gf2-ccx1.lock";
const INPUT_VAR: &str = "GF2_LDPC_BUNDLES";

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let (config, out_dir) = match arguments.as_slice() {
        [flag, out_dir] if flag == "--indication" => (RefillCostConfig::indication(), out_dir),
        [out_dir] => (RefillCostConfig::window(), out_dir),
        _ => {
            eprintln!("usage: refill-cost [--indication] OUT_DIR");
            return ExitCode::from(2);
        }
    };
    let permitted = if config.indication {
        Ok(())
    } else if std::env::var_os("GF2_BENCH_WINDOW").is_none_or(|value| value != "1") {
        Err("timed window mode requires GF2_BENCH_WINDOW=1; pass --indication otherwise".into())
    } else {
        let path = std::env::var_os("GF2_CCX1_LOCK")
            .filter(|value| !value.is_empty())
            .map_or_else(|| PathBuf::from(LOCK_PATH), PathBuf::from);
        tuning_campaign_support::host::inherited_lock(&path)
            .map(|_| ())
            .map_err(|error| format!("{}: {error}", path.display()))
    };
    let outcome = permitted
        .and_then(|()| std::env::var_os(INPUT_VAR).ok_or(format!("{INPUT_VAR} is unset")))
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

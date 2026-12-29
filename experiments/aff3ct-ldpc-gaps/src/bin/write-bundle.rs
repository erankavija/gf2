//! `write-bundle CODE FRAMES EBN0_DB SEED DIR` writes a bundle of random
//! codewords over BPSK AWGN for the timing workers, through
//! [`aff3ct_ldpc_gaps::bundle::write_bundle`], and prints its manifest. `DIR`
//! must not exist.

use aff3ct_ldpc_gaps::bundle::write_bundle;
use aff3ct_ldpc_gaps::comparison_code::ComparisonCode;
use std::io::Write;
use std::path::Path;
use std::process::ExitCode;

fn run(args: &[String]) -> Result<(), String> {
    let [code, frames, ebn0_db, seed, dir] = args else {
        return Err("usage: CODE FRAMES EBN0_DB SEED DIR".to_owned());
    };
    let ebn0_db: f64 = ebn0_db.parse().map_err(|e| format!("EBN0_DB: {e}"))?;
    if !ebn0_db.is_finite() {
        return Err("EBN0_DB is not finite".to_owned());
    }
    let manifest = write_bundle(
        ComparisonCode::parse(code)?,
        frames.parse().map_err(|e| format!("FRAMES: {e}"))?,
        ebn0_db,
        seed.parse().map_err(|e| format!("SEED: {e}"))?,
        Path::new(dir),
    )
    .map_err(|error| error.to_string())?;
    let line = serde_json::to_string(&manifest).map_err(|error| error.to_string())?;
    writeln!(std::io::stdout(), "{line}").map_err(|error| error.to_string())
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("write-bundle: {error}");
            ExitCode::FAILURE
        }
    }
}

fn main() -> std::process::ExitCode {
    match aff3ct_ldpc_gaps::tuned::run_candidate(
        &mut std::io::stdout().lock(),
        &mut std::io::stderr(),
    ) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("gf2-batch-qc-candidate-arm: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

fn main() -> std::process::ExitCode {
    match aff3ct_ldpc_gaps::tuned::run(&mut std::io::stdout().lock(), &mut std::io::stderr()) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("gf2-batch-tuned-arm: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

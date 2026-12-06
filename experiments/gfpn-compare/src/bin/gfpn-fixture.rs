fn main() {
    if let Err(error) = gfpn_compare::fixture_main(&mut std::io::stdout().lock()) {
        eprintln!("gfpn-fixture: {error}");
        std::process::exit(1);
    }
}

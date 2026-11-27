fn main() {
    if let Err(error) = gfpn_compare::fixture_main() {
        eprintln!("gfpn-fixture: {error}");
        std::process::exit(1);
    }
}

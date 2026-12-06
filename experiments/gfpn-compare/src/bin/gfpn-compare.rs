fn main() {
    if let Err(error) = gfpn_compare::compare_main(&mut std::io::stdout().lock()) {
        eprintln!("gfpn-compare: {error}");
        std::process::exit(1);
    }
}

fn main() {
    if let Err(error) = gfpn_compare::compare_main() {
        eprintln!("gfpn-compare: {error}");
        std::process::exit(1);
    }
}

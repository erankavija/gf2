fn main() {
    if let Err(error) = gfpn_compare::gf2_arm_main(&mut std::io::stdout().lock()) {
        eprintln!("gfpn-gf2-arm: {error}");
        std::process::exit(1);
    }
}

//! Runs the BCH examples, so their assertions stay part of the
//! fast tier rather than only compiling under `--all-targets`.

#[path = "../../readme_example.rs"]
mod readme_example;

#[path = "../examples/bch_binary_quickstart.rs"]
mod bch_binary_quickstart;
#[path = "../examples/bch_nonbinary_explicit.rs"]
mod bch_nonbinary_explicit;
#[path = "../examples/bch_weight_distribution.rs"]
mod bch_weight_distribution;
#[path = "../examples/macwilliams_bch.rs"]
mod macwilliams_bch;

#[test]
fn binary_quickstart_runs() {
    bch_binary_quickstart::main().expect("the binary quickstart example succeeds");
}

#[test]
fn nonbinary_explicit_runs() {
    bch_nonbinary_explicit::main().expect("the nonbinary explicit example succeeds");
}

#[test]
fn readme_bch_weight_distribution_runs() -> Result<(), Box<dyn std::error::Error>> {
    readme_example::assert_matches(
        "BCH weight distribution",
        include_str!("../examples/bch_weight_distribution.rs"),
    );
    bch_weight_distribution::main()
}

#[test]
fn macwilliams_bch_runs() {
    macwilliams_bch::main().expect("the MacWilliams identity holds on both BCH codes");
}

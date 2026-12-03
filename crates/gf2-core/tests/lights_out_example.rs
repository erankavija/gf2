//! Runs the Lights Out example at its default sides, so its checks against
//! Sutner's formula and the published theorems stay part of the fast tier.

#[allow(dead_code)] // `main` reads the process arguments; the test drives `run`.
#[path = "../examples/lights_out_nullity.rs"]
mod lights_out_nullity;

#[test]
fn lights_out_example_runs() {
    lights_out_nullity::run(64, 64).expect("every check holds");
}

#[test]
fn conjecture_instances_beyond_elimination_sweep() {
    lights_out_nullity::run(2, 161).expect("formula checks through 2 × 3^4 − 1");
}

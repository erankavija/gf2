//! Current gf2 adapter binary, built by `cutover.sh` as the `bch_cutover`
//! example. `harness.rs` supplies the shared cells and timing; `api.rs` is
//! `src/cutover/current.rs`.

// The current adapter also exports helpers the external arms use.
#[allow(dead_code)]
mod api;
mod harness;

fn main() {
    let revision = std::env::var("CUTOVER_REVISION").expect("CUTOVER_REVISION names the revision");
    harness::main(&api::Gf2 { revision });
}

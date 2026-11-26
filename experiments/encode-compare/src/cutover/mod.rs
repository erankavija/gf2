//! The BCH cutover comparison: pre-cutover and current BCH batch encoding and
//! generator materialization versus external libraries. [`current`] supplies
//! the current gf2 adapter and [`harness`] the cells and timing. The
//! pre-cutover adapter and the example `main` live in `cutover/` beside this
//! crate, the external adapters in `external/`.

pub mod current;
pub mod harness;

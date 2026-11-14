//! Current BCH batch encoding and generator materialization versus external
//! libraries. [`current`] supplies the gf2 adapter and [`harness`] the cells
//! and timing. The external adapters live in `external/`.

pub mod current;
pub mod harness;

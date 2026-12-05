//! Generic statistical methods for interval estimation, exact binomial tests,
//! and weighted-run reduction.

#![deny(unsafe_code)]
#![cfg_attr(
    not(test),
    deny(clippy::print_stdout, clippy::print_stderr, clippy::dbg_macro)
)]

pub mod binomial;
pub mod intervals;
pub mod weighted;

mod numerics;

//! Frozen GF(p^n) comparison workloads, canonical fixtures and a public-call arm.
//!
//! The experiment protocol is described in the crate's README. Fixture sampling
//! delegates exclusively to `gf2_core::bench_seed`.

#![deny(unsafe_code)]
#![warn(missing_docs)]

mod cli;
mod fixture;
pub mod grid;
mod protocol;
mod runner;

pub use cli::{fixture_main, gf2_arm_main};
pub use fixture::write_fixture;
pub use grid::{cells, find_cell, Budget, Cell, Field, FieldSpec, Operation, Regime};
pub use protocol::{FileRecord, Manifest, OperandRecord, Storage};
pub use runner::{run_cell, Timing};

/// Fallible experiment operation; errors retain their underlying diagnostic.
pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

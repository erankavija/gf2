#![cfg(unix)]

use gf2_core::test_scratch::{scratch, scratch_with, KEEP_VAR};

#[path = "../../../../crates/gf2-core/tests/scratch/kill_contract.rs"]
mod contract;

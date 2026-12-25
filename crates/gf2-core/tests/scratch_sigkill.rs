//! Test scratch directories survive a killed process.
#![cfg(unix)]

use gf2_core::test_scratch::{scratch, scratch_with, KEEP_VAR};

#[path = "scratch/kill_contract.rs"]
mod contract;

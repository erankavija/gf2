#![cfg(unix)]

use tuning_campaign_support::scratch::{scratch, scratch_with, KEEP_VAR};

#[path = "../../../../crates/gf2-core/tests/scratch/kill_contract.rs"]
mod contract;

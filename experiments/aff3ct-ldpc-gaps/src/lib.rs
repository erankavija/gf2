//! LDPC comparison arms and shared campaign driver.

#![deny(unsafe_code)]

pub mod arm;
pub mod batch;
pub mod bler_sweep;
pub mod bundle;
pub mod comparison_code;
pub mod driver;
pub mod error_count;
pub mod fast;
pub mod frames;
pub mod gf2_route;
pub mod pool;
pub mod refill;
pub mod refill_cost;
pub mod route_sweep;
pub mod tuned;
pub mod wave_cost;
pub mod workload;

#[cfg(test)]
mod reference;

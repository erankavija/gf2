//! Helpers shared by the F_3/F_5/F_7 GPU bit-identity tests, included through
//! `#[path = "common/mod.rs"] mod common;`.
#![cfg(feature = "hip")]
/// xorshift64 PRNG for reproducible random-matrix generation in tests.
pub fn xorshift64(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x
}

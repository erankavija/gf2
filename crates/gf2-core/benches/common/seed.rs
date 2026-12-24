//! Re-exports [`gf2_core::bench_seed`] for benches that include this file
//! through `#[path = "common/seed.rs"] mod seed;`.

#![allow(dead_code)]

pub use gf2_core::bench_seed::*;

/// `rows × cols` matrix whose bits are the low bits of successive SplitMix64
/// outputs of `seed` in row-major order, the fill of `m4ri_bench.c`.
pub fn splitmix_bits(rows: usize, cols: usize, mut seed: u64) -> gf2_core::matrix::BitMatrix {
    let mut matrix = gf2_core::matrix::BitMatrix::zeros(rows, cols);
    for row in 0..rows {
        for col in 0..cols {
            matrix.set(row, col, splitmix64(&mut seed) & 1 != 0);
        }
    }
    matrix
}

//! Perf-stat harness for M4RM multiplication. Environment variables:
//! - `B3_PERFSTAT_ITERS` (default 2000): measured iterations.
//! - `B3_PERFSTAT_SIZE` (default 1024): rows and inner dimension.
//! - `B3_PERFSTAT_COLS` (default `B3_PERFSTAT_SIZE`): output columns.
//! - `B3_PERFSTAT_WARMUP` (default 64): warmup iterations.

use gf2_core::alg::m4rm::multiply;
use gf2_core::matrix::BitMatrix;
use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};

fn random_matrix(rows: usize, cols: usize, seed: u64) -> BitMatrix {
    let mut rng = StdRng::seed_from_u64(seed);
    let mut m = BitMatrix::zeros(rows, cols);
    for r in 0..rows {
        for c in 0..cols {
            if rng.gen_bool(0.5) {
                m.set(r, c, true);
            }
        }
    }
    m
}

fn main() {
    let iters: usize = std::env::var("B3_PERFSTAT_ITERS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(2_000);
    let size: usize = std::env::var("B3_PERFSTAT_SIZE")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(1024);
    let cols: usize = std::env::var("B3_PERFSTAT_COLS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(size);
    let warmup: usize = std::env::var("B3_PERFSTAT_WARMUP")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(64);

    let a = random_matrix(size, size, 0x19bc_3199_0000_0001);
    let b = random_matrix(size, cols, 0x19bc_3199_0000_0002);

    for _ in 0..warmup {
        let c = multiply(std::hint::black_box(&a), std::hint::black_box(&b));
        std::hint::black_box(c);
    }

    let mut checksum = 0u64;
    for _ in 0..iters {
        let c = multiply(std::hint::black_box(&a), std::hint::black_box(&b));
        checksum ^= c.row_words(0).iter().fold(0u64, |acc, &w| acc ^ w);
    }

    println!("cols={cols} iters={iters} checksum={checksum}");
}

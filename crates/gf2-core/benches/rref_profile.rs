//! Profiling harness for RREF.

use gf2_core::matrix::BitMatrix;
use std::hint::black_box;

fn main() {
    let m = BitMatrix::random_seeded(1024, 1024, 42);

    println!("Profiling RREF on 1024×1024 matrix...");
    println!("Running 100 iterations for profiling...");

    for _ in 0..100 {
        let _result = black_box(black_box(&m).rref_with_metadata());
    }

    println!("Complete!");
}

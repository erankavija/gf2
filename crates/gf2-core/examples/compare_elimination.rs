//! Fixed-input workload for the cross-revision elimination comparison.

use gf2_core::alg::rref::{ordered_column_elimination, rref};
use gf2_core::BitMatrix;
use rand::{rngs::StdRng, seq::SliceRandom, SeedableRng};
use sha2::{Digest, Sha256};
use std::{fmt::Debug, hint::black_box, time::Instant};

fn cell<T: Debug>(n: usize, route: &str, check: bool, inputs: impl Debug, run: impl Fn() -> T) {
    let result = run();
    if check {
        // The derived Debug includes the reduced matrix, pivot order, rank,
        // and the row permutation or transform, including matrix dimensions.
        let digest = Sha256::digest(format!("{inputs:?}\n{result:?}").as_bytes());
        println!("{n}\t{route}\t{digest:x}");
    } else {
        drop(black_box(result));
        let repetitions = (1024 / n).pow(2);
        let start = Instant::now();
        for _ in 0..repetitions {
            black_box(run());
        }
        let ns = start.elapsed().as_nanos() as f64 / repetitions as f64;
        println!("{n}\t{route}\t{ns}");
    }
}

fn main() {
    let check = match std::env::args().nth(1).as_deref() {
        Some("check") => true,
        Some("round") => false,
        _ => panic!("expected check or round"),
    };
    for n in [64, 256, 1024] {
        let seed = 0xc0bb_2ab1 + n as u64;
        let matrix = BitMatrix::random_seeded(n, n, seed);
        for (name, right) in [("rref-left", false), ("rref-right", true)] {
            cell(n, name, check, &matrix, || rref(black_box(&matrix), right));
        }
        let natural: Vec<_> = (0..n).collect();
        let reversed = natural.iter().rev().copied().collect();
        let mut random = natural.clone();
        random.shuffle(&mut StdRng::seed_from_u64(seed));
        for (name, order) in [
            ("ordered-natural", natural),
            ("ordered-reversed", reversed),
            ("ordered-random", random),
        ] {
            cell(n, name, check, (&matrix, &order), || {
                ordered_column_elimination(black_box(&matrix), black_box(&order)).unwrap()
            });
        }
    }
}

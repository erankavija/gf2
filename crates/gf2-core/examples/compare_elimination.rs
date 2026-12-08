//! Fixed-input workload for the cross-revision elimination comparison.

use gf2_core::alg::rref::{ordered_column_elimination, OrderedEliminationResult};
use gf2_core::{BitMatrix, PivotOrder, Rref};
use rand::{rngs::StdRng, seq::SliceRandom, SeedableRng};
use sha2::{Digest, Sha256};
use std::{hint::black_box, time::Instant};

fn cell<T>(
    n: usize,
    route: &str,
    check: bool,
    inputs: impl Fn() -> String,
    render_result: impl Fn(&T) -> String,
    run: impl Fn() -> T,
) {
    let result = run();
    if check {
        let digest = Sha256::digest(format!("{}\n{}", inputs(), render_result(&result)).as_bytes());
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

fn render_rref_result(result: &Rref<BitMatrix>) -> String {
    format!(
        "reduced:\n{}\npivot_cols: {:?}\nrow_perm: {:?}\nrank: {}",
        result.matrix,
        result.pivot_cols,
        result.row_perm.indices(),
        result.rank
    )
}

fn render_ordered_result(result: &OrderedEliminationResult) -> String {
    format!(
        "reduced:\n{}\nselected_cols: {:?}\nrank: {}\ntransform:\n{}",
        result.reduced, result.selected_cols, result.rank, result.transform
    )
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
        for (name, order) in [
            ("rref-left", PivotOrder::LeftToRight),
            ("rref-right", PivotOrder::RightToLeft),
        ] {
            cell(
                n,
                name,
                check,
                || format!("{matrix}"),
                render_rref_result,
                || black_box(&matrix).rref_with_order(order),
            );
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
            cell(
                n,
                name,
                check,
                || format!("{}\ncolumn_order: {order:?}", matrix),
                render_ordered_result,
                || ordered_column_elimination(black_box(&matrix), black_box(&order)).unwrap(),
            );
        }
    }
}

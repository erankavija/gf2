//! Perf-stat harness for bit-packed GF(2) elimination.
//!
//! `elimination_perfstat rref|rref-right|rank|invert|solve ORDER CALLS [TABLE_BITS TABLE_BYTES]`
//! times `CALLS` reductions with pivot metadata (left-to-right or right-to-left),
//! rank computations, inversions, or solves on one seeded uniform
//! square matrix, or of the `_with_schedule` forms of RREF and inversion when a
//! `TableSchedule` is given, after one untimed warm-up call, and prints the
//! mean and the fastest call time. The inversion and solve input is the first
//! seed whose matrix is invertible; solve takes a right-hand side seeded from
//! it. Subtracting a one-call run's counters from a long run's and dividing by
//! the call difference gives per-call counts.

use gf2_core::alg::rref::TableSchedule;
use gf2_core::{BitMatrix, BitVec, PivotOrder};
use std::hint::black_box;
use std::time::Instant;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (op, order, calls, schedule) = match args.as_slice() {
        [op, order, calls] => (op, order, calls, None),
        [op, order, calls, bits, bytes] => {
            let parse = |s: &String| s.parse::<usize>().expect("schedule fields are integers");
            (
                op,
                order,
                calls,
                Some(TableSchedule::new(parse(bits), parse(bytes))),
            )
        }
        _ => {
            eprintln!(
                "usage: elimination_perfstat rref|rref-right|rank|invert|solve ORDER CALLS [TABLE_BITS TABLE_BYTES]"
            );
            std::process::exit(2);
        }
    };
    let n: usize = order.parse().expect("ORDER is a non-negative integer");
    let calls: usize = calls.parse().expect("CALLS is a non-negative integer");
    let mut seed = 0xC0FFEE;
    let mut a = BitMatrix::random_seeded(n, n, seed);
    while (op == "invert" || op == "solve") && a.rank() < n {
        seed += 1;
        a = BitMatrix::random_seeded(n, n, seed);
    }
    let b = BitVec::random_seeded(n, seed);
    let call = |a: &BitMatrix| match (op.as_str(), schedule) {
        ("rref", None) => drop(black_box(black_box(a).rref_with_metadata())),
        ("rref", Some(s)) => drop(black_box(
            black_box(a).rref_with_schedule(PivotOrder::LeftToRight, s),
        )),
        ("rref-right", None) => drop(black_box(
            black_box(a).rref_with_order(PivotOrder::RightToLeft),
        )),
        ("rref-right", Some(s)) => drop(black_box(
            black_box(a).rref_with_schedule(PivotOrder::RightToLeft, s),
        )),
        ("rank", None) => {
            black_box(black_box(a).rank());
        }
        ("invert", None) => drop(black_box(black_box(a).inv())),
        ("invert", Some(s)) => drop(black_box(black_box(a).inv_with_schedule(s))),
        ("solve", None) => drop(black_box(black_box(a).solve(black_box(&b)))),
        _ => {
            eprintln!(
                "operation must be rref, rref-right, rank, invert or solve; rank and solve take no schedule"
            );
            std::process::exit(2);
        }
    };
    call(&a);
    let mut total = 0.0;
    let mut fastest = f64::INFINITY;
    for _ in 0..calls {
        let start = Instant::now();
        call(&a);
        let ms = start.elapsed().as_secs_f64() * 1e3;
        total += ms;
        fastest = fastest.min(ms);
    }
    let mean = total / calls.max(1) as f64;
    println!("{op},{n},{seed},{calls},{mean:.4} ms/call mean,{fastest:.4} ms/call min");
}

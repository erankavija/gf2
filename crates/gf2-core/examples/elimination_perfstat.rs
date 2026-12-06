//! Perf-stat harness for bit-packed GF(2) elimination.
//!
//! `elimination_perfstat rref|invert ORDER CALLS [TABLE_BITS TABLE_BYTES]`
//! times `CALLS` calls of `alg::rref::rref` (left-to-right pivots) or
//! `alg::gauss::invert` on one seeded uniform square matrix, or of their
//! `_with_schedule` forms when a `TableSchedule` is given, after one untimed
//! warm-up call, and prints the mean and the fastest call time. The inversion
//! input is the first seed whose matrix is invertible. Subtracting a one-call
//! run's counters from a long run's and dividing by the call difference gives
//! per-call counts.

use gf2_core::alg::gauss::{invert, invert_with_schedule};
use gf2_core::alg::rref::{rref, rref_with_schedule, TableSchedule};
use gf2_core::matrix::BitMatrix;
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
                "usage: elimination_perfstat rref|invert ORDER CALLS [TABLE_BITS TABLE_BYTES]"
            );
            std::process::exit(2);
        }
    };
    let n: usize = order.parse().expect("ORDER is a non-negative integer");
    let calls: usize = calls.parse().expect("CALLS is a non-negative integer");
    let call = |a: &BitMatrix| match (op.as_str(), schedule) {
        ("rref", None) => drop(black_box(rref(black_box(a), false))),
        ("rref", Some(s)) => drop(black_box(rref_with_schedule(black_box(a), false, s))),
        ("invert", None) => drop(black_box(invert(black_box(a)))),
        ("invert", Some(s)) => drop(black_box(invert_with_schedule(black_box(a), s))),
        _ => {
            eprintln!("operation must be rref or invert");
            std::process::exit(2);
        }
    };
    let mut seed = 0xC0FFEE;
    let mut a = BitMatrix::random_seeded(n, n, seed);
    while op == "invert" && rref(&a, false).rank < n {
        seed += 1;
        a = BitMatrix::random_seeded(n, n, seed);
    }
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

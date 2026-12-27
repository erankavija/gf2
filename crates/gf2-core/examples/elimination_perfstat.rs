//! Perf-stat harness for bit-packed GF(2) elimination.
//!
//! `elimination_perfstat rref|rref-right|rank|invert|solve|ple|ordered ORDER CALLS [TABLE_BITS TABLE_BYTES]`
//! times `CALLS` reductions with pivot metadata (left-to-right or right-to-left),
//! rank computations, inversions, or solves on one seeded uniform
//! square matrix, or of the `_with_schedule` forms of RREF and inversion when a
//! `TableSchedule` is given, after one untimed warm-up call, and prints the
//! mean and the fastest call time. The inversion and solve input is the first
//! seed whose matrix is invertible; solve takes a right-hand side seeded from
//! it. Subtracting a one-call run's counters from a long run's and dividing by
//! the call difference gives per-call counts.

use gf2_core::alg::rref::{
    ordered_column_elimination, OrderedEliminationResult, Rref, TableSchedule,
};
use gf2_core::{BitMatrix, BitVec, PivotOrder};
use std::hint::black_box;
use std::time::Instant;

enum Output {
    Rref(Rref<BitMatrix>),
    Rank(usize),
    Ordered(OrderedEliminationResult),
    Ple(BitMatrix, BitMatrix, Vec<usize>),
    Matrix(Option<BitMatrix>),
    Vector(Option<BitVec>),
}

fn execute(op: &str, schedule: Option<TableSchedule>, a: &BitMatrix, b: &BitVec) -> Output {
    match (op, schedule) {
        ("rref", None) => Output::Rref(black_box(a).rref_with_metadata()),
        ("rref", Some(s)) => {
            Output::Rref(black_box(a).rref_with_schedule(PivotOrder::LeftToRight, s))
        }
        ("rref-right", None) => Output::Rref(black_box(a).rref_with_order(PivotOrder::RightToLeft)),
        ("rref-right", Some(s)) => {
            Output::Rref(black_box(a).rref_with_schedule(PivotOrder::RightToLeft, s))
        }
        ("ple", None) => {
            let (perm, l, e) = black_box(a).clone().ple().into_factors();
            Output::Ple(l, e, perm.indices().to_vec())
        }
        ("ordered", None) => {
            let preference: Vec<usize> = (0..a.cols()).collect();
            Output::Ordered(
                ordered_column_elimination(black_box(a), &preference).expect("full preference"),
            )
        }
        ("rank", None) => Output::Rank(black_box(a).rank()),
        ("invert", None) => Output::Matrix(black_box(a).inv()),
        ("invert", Some(s)) => Output::Matrix(black_box(a).inv_with_schedule(s)),
        ("solve", None) => Output::Vector(black_box(a).solve(black_box(b))),
        _ => {
            eprintln!(
                "operation must be rref, rref-right, rank, invert, solve, ple or ordered; rank, solve, ple and ordered take no schedule"
            );
            std::process::exit(2);
        }
    }
}

fn hash_word(hash: &mut u64, word: u64) {
    *hash ^= word;
    *hash = hash.wrapping_mul(0x100_0000_01b3);
}

fn hash_matrix(hash: &mut u64, matrix: &BitMatrix) {
    hash_word(hash, matrix.rows() as u64);
    hash_word(hash, matrix.cols() as u64);
    for row in 0..matrix.rows() {
        for &word in matrix.row_words(row) {
            hash_word(hash, word);
        }
    }
}

fn hash_vector(hash: &mut u64, vector: &BitVec) {
    hash_word(hash, vector.len() as u64);
    for &word in vector.words() {
        hash_word(hash, word);
    }
}

fn checksum(output: Output) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325;
    match output {
        Output::Rref(result) => {
            hash_word(&mut hash, 0);
            hash_matrix(&mut hash, &result.matrix);
            hash_word(&mut hash, result.rank as u64);
            for pivot in result.pivot_cols {
                hash_word(&mut hash, pivot as u64);
            }
            for &row in result.row_perm.indices() {
                hash_word(&mut hash, row as u64);
            }
        }
        Output::Ple(l, e, rows) => {
            hash_word(&mut hash, 6);
            hash_matrix(&mut hash, &l);
            hash_matrix(&mut hash, &e);
            for row in rows {
                hash_word(&mut hash, row as u64);
            }
        }
        Output::Ordered(result) => {
            hash_word(&mut hash, 7);
            hash_matrix(&mut hash, &result.reduced);
            hash_matrix(&mut hash, &result.transform);
            hash_word(&mut hash, result.rank as u64);
            for col in result.selected_cols {
                hash_word(&mut hash, col as u64);
            }
        }
        Output::Rank(rank) => {
            hash_word(&mut hash, 1);
            hash_word(&mut hash, rank as u64);
        }
        Output::Matrix(Some(matrix)) => {
            hash_word(&mut hash, 2);
            hash_matrix(&mut hash, &matrix);
        }
        Output::Matrix(None) => hash_word(&mut hash, 3),
        Output::Vector(Some(vector)) => {
            hash_word(&mut hash, 4);
            hash_vector(&mut hash, &vector);
        }
        Output::Vector(None) => hash_word(&mut hash, 5),
    }
    hash
}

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
                "usage: elimination_perfstat rref|rref-right|rank|invert|solve|ple|ordered ORDER CALLS [TABLE_BITS TABLE_BYTES]"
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
    let call = |a: &BitMatrix| drop(black_box(execute(op, schedule, a, &b)));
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
    let result_checksum = checksum(execute(op, schedule, &a, &b));
    let times = CallTimes { mean, fastest };
    println!("{op},{n},{seed},{calls},{times},checksum={result_checksum:016x}");
}

struct CallTimes {
    mean: f64,
    fastest: f64,
}

impl std::fmt::Display for CallTimes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self { mean, fastest } = self;
        write!(f, "{mean:.6} ms/call mean,{fastest:.6} ms/call min")
    }
}

#[test]
fn distinguishes_nanoseconds_in_milliseconds() {
    for (ns, expected) in [(5000, "0.005000"), (5001, "0.005001"), (5050, "0.005050")] {
        let ms = std::time::Duration::from_nanos(ns).as_secs_f64() * 1e3;
        let times = CallTimes {
            mean: ms,
            fastest: ms,
        };
        assert_eq!(
            times.to_string(),
            format!("{expected} ms/call mean,{expected} ms/call min")
        );
    }
}

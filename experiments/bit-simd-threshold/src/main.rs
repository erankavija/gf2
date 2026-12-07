//! One arm of the bit-backend SIMD threshold comparison (@/issue/06ed1a14).
//!
//! `bit-simd-threshold threshold` prints the word count at which this build's
//! `select_backend_for_size` first selects SIMD. `bit-simd-threshold measure
//! <expected threshold> <round> <iterations>` refuses unless the build's
//! threshold is the expected one, then prints one CSV row per cell:
//! `arm,round,operation,words,route,calls,ns_per_call`.

use gf2_core::kernels::simd::maybe_simd;
use gf2_core::kernels::{ops, select_backend_for_size, Backend};
use std::hint::black_box;
use std::process::ExitCode;
use std::time::Instant;

/// Word counts on both sides of the thresholds under comparison.
const WORD_COUNTS: [usize; 6] = [3, 4, 5, 6, 7, 8];
/// Distinct buffers cycled per operand, so a cell does not time one hot line.
const BANKS: usize = 128;
/// Largest word count the threshold scan covers.
const SCAN_LIMIT: usize = 4096;

#[derive(Clone, Copy)]
enum Op {
    Xor,
    And,
    Or,
    Not,
    Popcount,
    AndPopcount,
    XorSources,
}

const OPS: [Op; 7] = [
    Op::Xor,
    Op::And,
    Op::Or,
    Op::Not,
    Op::Popcount,
    Op::AndPopcount,
    Op::XorSources,
];

impl Op {
    fn name(self) -> &'static str {
        match self {
            Self::Xor => "xor_inplace",
            Self::And => "and_inplace",
            Self::Or => "or_inplace",
            Self::Not => "not_inplace",
            Self::Popcount => "popcount",
            Self::AndPopcount => "and_popcount",
            Self::XorSources => "xor_sources",
        }
    }
}

/// First word count the selector routes to SIMD, if any below the scan limit.
fn simd_threshold() -> Option<usize> {
    (1..=SCAN_LIMIT).find(|&n| select_backend_for_size(n).name() == "simd")
}

fn next_word(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

fn buffers(words: usize, salt: u64) -> Vec<Vec<u64>> {
    let mut state = salt | 1;
    (0..BANKS)
        .map(|_| (0..words).map(|_| next_word(&mut state)).collect())
        .collect()
}

/// Calls per lap, one per bank: the destination banks are refreshed from the pristine copy
/// before each lap, outside the timed region, so in-place AND and OR operate on
/// fresh data rather than converging to a fixed point.
const LAP: u64 = BANKS as u64;
/// Seeds of the destination, source and second-source banks, xor-ed with the word count.
const SEEDS: [u64; 3] = [
    0x9e37_79b9_7f4a_7c15,
    0xbf58_476d_1ce4_e5b9,
    0x94d0_49bb_1331_11eb,
];

/// Timing and result of one cell.
struct Cell {
    /// Nanoseconds per call over the whole laps run.
    ns_per_call: f64,
    /// Calls actually timed: `iterations` rounded up to whole laps.
    calls: u64,
    /// Fold of the returned counts and the final destination words.
    digest: u64,
}

/// Runs `op` on `words`-word operands for `iterations` calls, rounded up to whole laps.
fn run_cell(words: usize, op: Op, iterations: u64) -> Cell {
    let pristine = buffers(words, SEEDS[0] ^ words as u64);
    let mut dst = pristine.clone();
    let src = buffers(words, SEEDS[1] ^ words as u64);
    let src2 = buffers(words, SEEDS[2] ^ words as u64);
    let xor_sources = ops::resolve_xor_sources(words);
    let bank = |i: u64, offset: usize| (i as usize).wrapping_add(offset) & (BANKS - 1);
    let laps = iterations.div_ceil(LAP).max(1);
    let mut check = 0u64;
    let mut elapsed = 0u128;
    for _ in 0..laps {
        for (d, p) in dst.iter_mut().zip(&pristine) {
            d.copy_from_slice(p);
        }
        let start = Instant::now();
        for i in 0..LAP {
            let d = bank(i, 0);
            match op {
                Op::Xor => {
                    ops::xor_inplace(black_box(&mut dst[d][..]), black_box(&src[bank(i, 3)][..]))
                }
                Op::And => {
                    ops::and_inplace(black_box(&mut dst[d][..]), black_box(&src[bank(i, 3)][..]))
                }
                Op::Or => {
                    ops::or_inplace(black_box(&mut dst[d][..]), black_box(&src[bank(i, 3)][..]))
                }
                Op::Not => ops::not_inplace(black_box(&mut dst[d][..])),
                Op::Popcount => check ^= black_box(ops::popcount(black_box(&dst[d][..]))),
                Op::AndPopcount => {
                    check ^= black_box(ops::and_popcount(
                        black_box(&dst[d][..]),
                        black_box(&src[bank(i, 3)][..]),
                    ));
                }
                Op::XorSources => {
                    let sources = [
                        black_box(&src[bank(i, 3)][..]),
                        black_box(&src2[bank(i, 7)][..]),
                    ];
                    xor_sources(black_box(&mut dst[d][..]), &sources);
                }
            }
            black_box(&dst[d]);
        }
        elapsed += start.elapsed().as_nanos();
    }
    let digest = dst
        .iter()
        .flatten()
        .fold(check, |acc, w| acc.rotate_left(1) ^ w);
    Cell {
        ns_per_call: elapsed as f64 / (laps * LAP) as f64,
        calls: laps * LAP,
        digest,
    }
}

fn measure(expected: usize, round: usize, iterations: u64) -> ExitCode {
    let threshold = simd_threshold();
    if threshold != Some(expected) {
        eprintln!("bit-simd-threshold: build threshold is {threshold:?}, expected {expected}");
        return ExitCode::from(2);
    }
    if maybe_simd().is_none() {
        eprintln!("bit-simd-threshold: the host has no SIMD kernel bundle, every cell runs scalar");
        return ExitCode::from(2);
    }
    if expected == 4 && !WORD_COUNTS.iter().any(|&w| route(w) != "scalar") {
        eprintln!("bit-simd-threshold: arm 4 routes no cell to a SIMD kernel");
        return ExitCode::from(2);
    }
    println!("arm,round,operation,words,route,calls,ns_per_call");
    for words in WORD_COUNTS {
        for op in OPS {
            let cell = run_cell(words, op, iterations);
            black_box(cell.digest);
            println!(
                "{expected},{round},{},{words},{},{},{:.4}",
                op.name(),
                route(words),
                cell.calls,
                cell.ns_per_call
            );
        }
    }
    ExitCode::SUCCESS
}

/// Kernel that runs a `words`-word call: the SIMD backend's name when the
/// selector picks SIMD and runtime detection found a kernel bundle, otherwise
/// `scalar`.
fn route(words: usize) -> &'static str {
    match (select_backend_for_size(words).name(), maybe_simd()) {
        ("simd", Some(backend)) => backend.name(),
        _ => "scalar",
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["threshold"] => match simd_threshold() {
            Some(n) => {
                println!("{n}");
                ExitCode::SUCCESS
            }
            None => ExitCode::FAILURE,
        },
        ["seeds"] => {
            println!(
                "dst={:#x} src={:#x} src2={:#x} (each xor the word count)",
                SEEDS[0], SEEDS[1], SEEDS[2]
            );
            ExitCode::SUCCESS
        }
        ["measure", expected, round, iterations] => {
            match (expected.parse(), round.parse(), iterations.parse()) {
                (Ok(e), Ok(r), Ok(i)) => measure(e, r, i),
                _ => {
                    eprintln!("bit-simd-threshold: non-numeric argument");
                    ExitCode::from(64)
                }
            }
        }
        _ => {
            eprintln!(
                "usage: bit-simd-threshold threshold | seeds | measure <threshold> <round> <iterations>"
            );
            ExitCode::from(64)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_is_forty_two_cells() {
        assert_eq!(WORD_COUNTS.len() * OPS.len(), 42);
    }

    #[test]
    fn cells_are_deterministic() {
        for words in WORD_COUNTS {
            for op in OPS {
                let a = run_cell(words, op, 2 * LAP).digest;
                assert_eq!(
                    a,
                    run_cell(words, op, 2 * LAP).digest,
                    "{} {words}",
                    op.name()
                );
            }
        }
    }

    #[test]
    fn xor_lap_matches_reference() {
        for words in WORD_COUNTS {
            let mut dst = buffers(words, SEEDS[0] ^ words as u64);
            let src = buffers(words, SEEDS[1] ^ words as u64);
            for i in 0..LAP as usize {
                let (d, s) = (i & (BANKS - 1), (i + 3) & (BANKS - 1));
                for (x, y) in dst[d].iter_mut().zip(&src[s]) {
                    *x ^= y;
                }
            }
            let expected = dst
                .iter()
                .flatten()
                .fold(0u64, |acc, w| acc.rotate_left(1) ^ w);
            assert_eq!(run_cell(words, Op::Xor, LAP).digest, expected);
        }
    }

    #[test]
    fn route_follows_the_selector() {
        for words in WORD_COUNTS {
            let selected = select_backend_for_size(words).name() == "simd";
            assert_eq!(route(words) != "scalar", selected && maybe_simd().is_some());
        }
    }
}

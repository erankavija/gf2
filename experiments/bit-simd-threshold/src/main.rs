//! One arm of the bit-backend SIMD threshold comparison (@/issue/06ed1a14).
//!
//! Arm `scalar` runs every cell on the scalar backend and arm `simd` on the
//! detected SIMD backend, at every word count, whatever the library's routing
//! would select. The word ops call the backend directly through
//! [`Backend`]; `and_popcount` and `resolve_xor_sources` call the function
//! their `resolve_*` binds under the arm's installed
//! `bit_backend.simd_min_words`: `usize::MAX` for `scalar`, 0 for `simd`.
//! `bit-simd-threshold check <arm>` installs the arm, refuses unless every
//! cell of it runs the arm's kernel, and prints that kernel's name.
//! `bit-simd-threshold measure <arm> <round> <iterations>` runs the same check,
//! then prints one CSV row per cell:
//! `arm,round,operation,words,route,calls,ns_per_call`.

use gf2_core::kernels::ops::{self, AndPopcountFn, PopcountRoute, XorSourcesFn};
use gf2_core::kernels::scalar::SCALAR_BACKEND;
use gf2_core::kernels::simd::maybe_simd;
use gf2_core::kernels::Backend;
use gf2_core::tuning::{
    self, BitBackendSelectors, CompiledProfileProvenance, CoreSelectors, CoreTuning,
    PreparedEnvelope, ProfileId,
};
use std::hint::black_box;
use std::process::ExitCode;
use std::time::Instant;

/// Word counts on both sides of the thresholds under comparison.
const WORD_COUNTS: [usize; 6] = [3, 4, 5, 6, 7, 8];
/// Distinct buffers cycled per operand, so a cell does not time one hot line.
const BANKS: usize = 128;

/// One side of the comparison: the kernel family every cell of a run takes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Arm {
    Scalar,
    Simd,
}

impl Arm {
    fn parse(text: &str) -> Option<Self> {
        match text {
            "scalar" => Some(Self::Scalar),
            "simd" => Some(Self::Simd),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Scalar => "scalar",
            Self::Simd => "simd",
        }
    }

    /// The `bit_backend.simd_min_words` that makes every `resolve_*` call
    /// bind this arm's kernel.
    fn resolve_threshold(self) -> usize {
        match self {
            Self::Scalar => usize::MAX,
            Self::Simd => 0,
        }
    }
}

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

/// Installs the arm's resolve threshold as the process tuning.
fn install_arm(arm: Arm) -> Result<(), String> {
    let mut selectors = CoreSelectors::CONSERVATIVE;
    selectors.bit_backend = BitBackendSelectors::try_new(Some(arm.resolve_threshold()))
        .map_err(|error| error.to_string())?;
    let id = ProfileId::parse("bit-simd-threshold").map_err(|error| error.to_string())?;
    let prepared =
        PreparedEnvelope::compiled(id.clone(), CompiledProfileProvenance { artifact_id: id })
            .insert(CoreTuning::from_selectors(selectors))
            .map_err(|error| error.to_string())?
            .build()
            .map_err(|error| error.to_string())?;
    tuning::install(prepared).map_err(|error| error.to_string())
}

/// The arm's kernels after [`install_arm`], with the name of the backend, or
/// an error when a cell would run another kernel.
fn arm_kernels(arm: Arm) -> Result<(&'static str, Kernels), String> {
    let expected = match arm {
        Arm::Scalar => PopcountRoute::Scalar,
        Arm::Simd => PopcountRoute::SimdNibbleLut,
    };
    if let Some(&words) = WORD_COUNTS
        .iter()
        .find(|&&words| ops::and_popcount_route(words) != expected)
    {
        return Err(format!(
            "arm {} resolves {words} words to {}",
            arm.name(),
            ops::and_popcount_route(words).as_str()
        ));
    }
    let backend = match arm {
        Arm::Scalar => None,
        Arm::Simd => Some(maybe_simd().ok_or("the host has no SIMD kernel bundle")?),
    };
    let name = backend.map_or(SCALAR_BACKEND.name(), |simd| simd.name());
    Ok((name, Kernels { backend }))
}

/// The kernels of one arm: the SIMD backend, or the scalar backend when absent.
#[derive(Clone, Copy)]
struct Kernels {
    backend: Option<&'static gf2_core::kernels::simd::SimdBackend>,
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

/// Runs `op` of `kernels` on `words`-word operands for `iterations` calls,
/// rounded up to whole laps.
fn run_cell(kernels: Kernels, words: usize, op: Op, iterations: u64) -> Cell {
    match kernels.backend {
        Some(simd) => run_cell_on(simd, words, op, iterations),
        None => run_cell_on(&SCALAR_BACKEND, words, op, iterations),
    }
}

fn run_cell_on<B: Backend>(backend: &B, words: usize, op: Op, iterations: u64) -> Cell {
    let pristine = buffers(words, SEEDS[0] ^ words as u64);
    let mut dst = pristine.clone();
    let src = buffers(words, SEEDS[1] ^ words as u64);
    let src2 = buffers(words, SEEDS[2] ^ words as u64);
    let xor_sources: XorSourcesFn = ops::resolve_xor_sources(words);
    let and_popcount: AndPopcountFn = ops::resolve_and_popcount(words);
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
                Op::Xor => backend.xor(black_box(&mut dst[d][..]), black_box(&src[bank(i, 3)][..])),
                Op::And => backend.and(black_box(&mut dst[d][..]), black_box(&src[bank(i, 3)][..])),
                Op::Or => backend.or(black_box(&mut dst[d][..]), black_box(&src[bank(i, 3)][..])),
                Op::Not => backend.not(black_box(&mut dst[d][..])),
                Op::Popcount => check ^= black_box(backend.popcount(black_box(&dst[d][..]))),
                Op::AndPopcount => {
                    check ^= black_box(and_popcount(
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

fn measure(arm: Arm, round: usize, iterations: u64) -> ExitCode {
    let (kernel, kernels) = match install_arm(arm).and_then(|()| arm_kernels(arm)) {
        Ok(found) => found,
        Err(error) => {
            eprintln!("bit-simd-threshold: arm {}: {error}", arm.name());
            return ExitCode::from(2);
        }
    };
    println!("arm,round,operation,words,route,calls,ns_per_call");
    for words in WORD_COUNTS {
        for op in OPS {
            let cell = run_cell(kernels, words, op, iterations);
            black_box(cell.digest);
            println!(
                "{},{round},{},{words},{kernel},{},{:.4}",
                arm.name(),
                op.name(),
                cell.calls,
                cell.ns_per_call
            );
        }
    }
    ExitCode::SUCCESS
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["check", arm] => {
            let Some(arm) = Arm::parse(arm) else {
                eprintln!("bit-simd-threshold: the arm is scalar or simd");
                return ExitCode::from(64);
            };
            match install_arm(arm).and_then(|()| arm_kernels(arm)) {
                Ok((kernel, _)) => {
                    println!("{kernel}");
                    ExitCode::SUCCESS
                }
                Err(error) => {
                    eprintln!("bit-simd-threshold: arm {}: {error}", arm.name());
                    ExitCode::from(2)
                }
            }
        }
        ["seeds"] => {
            println!(
                "dst={:#x} src={:#x} src2={:#x} (each xor the word count)",
                SEEDS[0], SEEDS[1], SEEDS[2]
            );
            ExitCode::SUCCESS
        }
        ["measure", arm, round, iterations] => {
            match (Arm::parse(arm), round.parse(), iterations.parse()) {
                (Some(a), Ok(r), Ok(i)) => measure(a, r, i),
                _ => {
                    eprintln!("bit-simd-threshold: non-numeric argument");
                    ExitCode::from(64)
                }
            }
        }
        _ => {
            eprintln!(
                "usage: bit-simd-threshold check <scalar|simd> | seeds | measure <scalar|simd> <round> <iterations>"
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

    /// Kernels of both arms on this host; without process tuning installed,
    /// the resolved functions follow the default threshold.
    fn both_kernels() -> Vec<Kernels> {
        let mut kernels = vec![Kernels { backend: None }];
        kernels.extend(maybe_simd().map(|simd| Kernels {
            backend: Some(simd),
        }));
        kernels
    }

    #[test]
    fn cells_are_deterministic_and_agree_across_arms() {
        for words in WORD_COUNTS {
            for op in OPS {
                let digests: Vec<u64> = both_kernels()
                    .into_iter()
                    .map(|k| run_cell(k, words, op, 2 * LAP).digest)
                    .collect();
                for k in both_kernels() {
                    assert_eq!(
                        run_cell(k, words, op, 2 * LAP).digest,
                        digests[0],
                        "{} {words}",
                        op.name()
                    );
                }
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
            for k in both_kernels() {
                assert_eq!(run_cell(k, words, Op::Xor, LAP).digest, expected);
            }
        }
    }

    #[test]
    fn arms_parse_by_name() {
        for arm in [Arm::Scalar, Arm::Simd] {
            assert_eq!(Arm::parse(arm.name()), Some(arm));
        }
        assert_eq!(Arm::parse("8"), None);
    }
}

//! REQ-01 indication harness for @/issue/90fb002b.
//! Build in release mode and run pinned with `--field 7^2` or `--field p62^2`.

use std::hint::black_box;
use std::time::Instant;

use gf2_core::field::matrix::{gemm_axpy_into_view_with_panel_threshold, FieldMatrix};
use gf2_core::field::panel_gemm::PanelThreshold;
use gf2_core::field::ConstField;
use gf2_core::gfp::Fp;
use gf2_core::gfpn::{ConstQuotient, ConstQuotientConfig};

const P62: u64 = 4_611_686_018_427_387_847;
const M: usize = 1024;
const K: usize = 32;
const N: usize = 1024;
const ROUNDS: usize = 11;
const SEED: u64 = 0x90fb_002b_47c1_538f;

struct Small;
impl ConstQuotientConfig<2> for Small {
    type BaseField = Fp<7>;
    const MODULUS: [Fp<7>; 2] = [Fp::new(3), Fp::new(6)];
}

struct Large;
impl ConstQuotientConfig<2> for Large {
    type BaseField = Fp<P62>;
    const MODULUS: [Fp<P62>; 2] = [Fp::new(2), Fp::new(1)];
}

fn next(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

fn matrix<const P: u64, C: ConstQuotientConfig<2, BaseField = Fp<P>>>(
    rows: usize,
    cols: usize,
    state: &mut u64,
) -> FieldMatrix<ConstQuotient<2, C>> {
    let mut out = FieldMatrix::new(rows, cols, ConstQuotient::zero());
    for r in 0..rows {
        for c in 0..cols {
            out.set(
                r,
                c,
                ConstQuotient::new([Fp::new(next(state) % P), Fp::new(next(state) % P)]),
            );
        }
    }
    out
}

fn indication<const P: u64, C: ConstQuotientConfig<2, BaseField = Fp<P>>>(field: &str) -> bool {
    let mut state = SEED;
    let a_parent = matrix::<P, C>(M + 2, K + 3, &mut state);
    let a = a_parent.submat(1..M + 1, 2..K + 2);
    let b = matrix::<P, C>(K, N, &mut state);
    let b = b.submat(.., ..);
    let initial = matrix::<P, C>(M, N, &mut state);
    let one = ConstQuotient::<2, C>::one();
    let alpha = -one;
    let run = |threshold| {
        // Reset C before the clock so both routes perform the same update.
        let mut out = initial.clone();
        let start = Instant::now();
        gemm_axpy_into_view_with_panel_threshold(
            black_box(alpha),
            black_box(&a),
            black_box(&b),
            black_box(one),
            out.submat_mut(.., ..),
            threshold,
        );
        let elapsed = start.elapsed().as_nanos();
        (black_box(out), elapsed)
    };
    let (warm_panel, _) = run(PanelThreshold::Structural);
    let (warm_current, _) = run(PanelThreshold::Generic);
    let mut agree = warm_panel == warm_current;
    drop((warm_panel, warm_current));
    let mut panels = [0; ROUNDS];
    let mut current = [0; ROUNDS];
    for round in 0..ROUNDS {
        let ((panel_out, panel_ns), (current_out, current_ns)) = if round % 2 == 0 {
            (
                run(PanelThreshold::Structural),
                run(PanelThreshold::Generic),
            )
        } else {
            let current = run(PanelThreshold::Generic);
            (run(PanelThreshold::Structural), current)
        };
        agree &= panel_out == current_out;
        panels[round] = panel_ns;
        current[round] = current_ns;
    }
    panels.sort_unstable();
    current.sort_unstable();
    println!("indication field={field} m={M} k={K} n={N} seed={SEED:#x} alpha=-1 beta=1 rounds={ROUNDS} panel_median_ns={} current_median_ns={} agree={agree}",
        panels[ROUNDS / 2], current[ROUNDS / 2]);
    agree
}

fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let agree = match args.as_slice() {
        [flag, field] if flag == "--field" && field == "7^2" => indication::<7, Small>(field),
        [flag, field] if flag == "--field" && field == "p62^2" => indication::<P62, Large>(field),
        _ => {
            eprintln!("usage: fused_panel_indication --field 7^2|p62^2");
            std::process::exit(2);
        }
    };
    if !agree {
        std::process::exit(1);
    }
}

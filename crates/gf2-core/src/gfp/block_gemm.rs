//! Register-blocked whole-product kernel for 62-bit Montgomery primes.
//!
//! [`try_gemm`] computes `out = a · b_tᵀ` for `Fp<P>` with $2^{61} < P < 2^{62}$
//! stored in Montgomery form. Each output row is produced
//! [`BLOCK_COLS`] cells at a time: one storage word of `a` is multiplied
//! into [`BLOCK_COLS`] independent `u128` accumulators, which keeps the
//! 64×64→128 multiplier busy instead of serialising one dot product. The
//! columns of `b_t` are packed once per call into panels of [`BLOCK_COLS`]
//! interleaved rows, so the inner loop reads one contiguous stream per
//! operand.
//!
//! Accumulation follows the delayed reduction of
//! [`FiniteField::mul_product_sum_wide`]: a chunk of at most
//! [`FiniteField::max_unreduced_additions`] raw products fits in `u128`
//! (16 for a 62-bit prime). At a chunk boundary the high and low words of
//! each accumulator are added into two `u128` sums, `H` and `L`, so the
//! chunk loop carries no modular reduction. A cell's raw sum is
//! $V = H \cdot 2^{64} + L \equiv R^2 \sum a_i b_i \pmod P$, and its
//! Montgomery storage word is $V R^{-1} = (H \bmod P) + L R^{-1}$, three
//! REDCs per cell.
//!
//! The kernel is portable integer code and runs on every host at every
//! non-empty shape: packing `b_t` costs `n · k` copies against `m · n · k`
//! multiply-adds, and a ragged last panel runs a narrower block instead of
//! padding. `Fp`'s [`FiniteField::gemm_capability`] reports [`BLOCK_COLS`]
//! as the lane width for the primes it serves, which sets the structural
//! threshold of the extension-field panel route
//! ([`crate::field::panel_gemm::structural_min_volume`]); callers override
//! that threshold through
//! [`crate::field::matrix::gemm_with_panel_threshold`].

use super::montgomery::{redc, MontConsts};
use super::{use_specialized_storage, Fp};
use crate::field::FiniteField;

/// Output cells of one register block: the accumulators of one row of `a`
/// against this many packed columns of `b_t` live in registers together.
pub(crate) const BLOCK_COLS: usize = 4;

/// Whether [`try_gemm`] serves `P`: a Montgomery-stored prime with
/// $2^{61} < P < 2^{62}$.
#[inline]
pub(crate) const fn serves<const P: u64>() -> bool {
    P > (1u64 << 61) && P < (1u64 << 62) && !use_specialized_storage(P)
}

thread_local! {
    static PANEL_SCRATCH: std::cell::RefCell<Vec<u64>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
thread_local! {
    static FORCE_SCALAR: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Forces [`try_gemm`] to decline on the calling thread, so `gemm` takes the
/// per-cell scalar route.
#[cfg(test)]
pub(crate) fn set_force_scalar(force: bool) {
    FORCE_SCALAR.with(|flag| flag.set(force));
}

#[inline]
fn forced_scalar() -> bool {
    #[cfg(test)]
    {
        FORCE_SCALAR.with(std::cell::Cell::get)
    }
    #[cfg(not(test))]
    {
        false
    }
}

/// Writes `a · b_tᵀ` into `out` and returns `true` when [`serves`] holds
/// for `P` and the shape is non-empty; otherwise returns `false` and leaves
/// `out` untouched.
///
/// `a` is `m × k` and `b_t` is `n × k`, both row-major, and `out` is
/// `m × n` row-major.
///
/// # Panics
///
/// Panics if a slice length disagrees with its shape.
///
/// # Complexity
///
/// `m · k · n` multiply-adds in `u128`, one copy of `b_t`, and
/// `m · n` final reductions.
pub(crate) fn try_gemm<const P: u64>(
    a: &[Fp<P>],
    b_t: &[Fp<P>],
    m: usize,
    k: usize,
    n: usize,
    out: &mut [Fp<P>],
) -> bool {
    if !serves::<P>() || m == 0 || k == 0 || n == 0 || forced_scalar() {
        return false;
    }
    assert_eq!(a.len(), m * k, "block_gemm: a shape");
    assert_eq!(b_t.len(), n * k, "block_gemm: b_t shape");
    assert_eq!(out.len(), m * n, "block_gemm: out shape");
    let chunk = Fp::<P>::max_unreduced_additions();

    PANEL_SCRATCH.with_borrow_mut(|panel| {
        for j0 in (0..n).step_by(BLOCK_COLS) {
            let width = BLOCK_COLS.min(n - j0);
            pack_panel(&b_t[j0 * k..(j0 + width) * k], k, width, panel);
            match width {
                BLOCK_COLS => rows::<P, BLOCK_COLS>(a, panel, m, k, n, j0, chunk, out),
                3 => rows::<P, 3>(a, panel, m, k, n, j0, chunk, out),
                2 => rows::<P, 2>(a, panel, m, k, n, j0, chunk, out),
                _ => rows::<P, 1>(a, panel, m, k, n, j0, chunk, out),
            }
        }
    });
    true
}

/// Interleaves `width` rows of length `k` so that step `l` of row `c` lands
/// at `panel[l * width + c]`.
fn pack_panel<const P: u64>(rows: &[Fp<P>], k: usize, width: usize, panel: &mut Vec<u64>) {
    panel.clear();
    panel.resize(k * width, 0);
    for (c, row) in rows.chunks_exact(k).enumerate() {
        for (l, x) in row.iter().enumerate() {
            panel[l * width + c] = x.raw_storage();
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn rows<const P: u64, const W: usize>(
    a: &[Fp<P>],
    panel: &[u64],
    m: usize,
    k: usize,
    n: usize,
    j0: usize,
    chunk: usize,
    out: &mut [Fp<P>],
) {
    for i in 0..m {
        let cells = block::<P, W>(&a[i * k..(i + 1) * k], panel, chunk);
        for (slot, raw) in out[i * n + j0..i * n + j0 + W].iter_mut().zip(cells) {
            *slot = Fp::from_raw_storage(raw);
        }
    }
}

/// The storage words of `W` cells: one row of `a` against a packed panel.
///
/// Kept out of line so that its register allocation does not depend on the
/// caller it would otherwise be inlined into.
#[inline(never)]
fn block<const P: u64, const W: usize>(a_row: &[Fp<P>], panel: &[u64], chunk: usize) -> [u64; W] {
    let mut high = [0u128; W];
    let mut low = [0u128; W];
    for (a_chunk, b_chunk) in a_row.chunks(chunk).zip(panel.chunks(chunk * W)) {
        let mut acc = [0u128; W];
        for (x, b) in a_chunk.iter().zip(b_chunk.chunks_exact(W)) {
            let x = x.raw_storage() as u128;
            for c in 0..W {
                acc[c] += x * b[c] as u128;
            }
        }
        for c in 0..W {
            high[c] += acc[c] >> 64;
            low[c] += acc[c] as u64 as u128;
        }
    }
    std::array::from_fn(|c| {
        // `H · 2^64 · R⁻¹ = H`, so the word is `(H mod P) + L R⁻¹`.
        // `H mod P` is REDC(H) times `R² mod P`, which avoids a 128-bit
        // remainder.
        let low_part = redc::<P>(below_p_r::<P>(low[c]));
        let high_part = redc::<P>(
            redc::<P>(below_p_r::<P>(high[c])) as u128 * MontConsts::<P>::R2_MOD_P as u128,
        );
        let sum = low_part + high_part;
        if sum >= P {
            sum - P
        } else {
            sum
        }
    })
}

/// `t` with its high word reduced modulo `P`: the same residue, below
/// `P · 2^64` as REDC requires.
#[inline]
fn below_p_r<const P: u64>(t: u128) -> u128 {
    ((((t >> 64) as u64 % P) as u128) << 64) | (t as u64 as u128)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::field::matrix::{gemm, FieldMatrix};
    use crate::field::ConstField;

    const P62: u64 = 4_611_686_018_427_387_847;
    const SHAPES: [usize; 5] = [0, 1, 63, 64, 65];

    fn matrix<const P: u64>(rows: usize, cols: usize, seed: u64) -> FieldMatrix<Fp<P>> {
        let mut state = seed;
        let mut out = FieldMatrix::new(rows, cols, Fp::<P>::zero());
        for i in 0..rows {
            for j in 0..cols {
                state = state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                out.set(i, j, Fp::new(state));
            }
        }
        out
    }

    /// `gemm` with the kernel and through the forced per-cell fallback, and
    /// the canonical dot product of each cell.
    fn assert_matches_scalar_route<const P: u64>(a: &FieldMatrix<Fp<P>>, b: &FieldMatrix<Fp<P>>) {
        let kernel = gemm(a, b);
        set_force_scalar(true);
        let scalar = gemm(a, b);
        set_force_scalar(false);
        assert_eq!(kernel, scalar, "{}x{}x{}", a.rows(), a.cols(), b.cols());
        for i in 0..a.rows() {
            for j in 0..b.cols() {
                let expected = (0..a.cols()).fold(0u128, |acc, l| {
                    (acc + a.get(i, l).value() as u128 * b.get(l, j).value() as u128) % P as u128
                });
                assert_eq!(
                    kernel.get(i, j).value() as u128,
                    expected,
                    "cell ({i}, {j})"
                );
            }
        }
    }

    #[test]
    fn kernel_matches_scalar_route_at_word_boundaries() {
        for m in SHAPES {
            for k in SHAPES {
                for n in SHAPES {
                    let a = matrix::<P62>(m, k, (m * 31 + k) as u64);
                    let b = matrix::<P62>(k, n, (k * 37 + n) as u64 + 1);
                    assert_matches_scalar_route(&a, &b);
                }
            }
        }
    }

    #[test]
    fn kernel_matches_scalar_route_at_the_accumulator_bound() {
        let chunk = Fp::<P62>::max_unreduced_additions();
        let top = Fp::<P62>::new(P62 - 1);
        for k in SHAPES
            .into_iter()
            .chain([chunk - 1, chunk, chunk + 1, 4 * chunk + 3])
        {
            for (m, n) in [(1, 1), (3, 5), (65, 65)] {
                let a = FieldMatrix::new(m, k, top);
                let b = FieldMatrix::new(k, n, top);
                assert_matches_scalar_route(&a, &b);
            }
        }
    }

    #[test]
    fn kernel_runs_only_for_served_primes_and_nonempty_shapes() {
        fn runs<const P: u64>(m: usize, k: usize, n: usize) -> bool {
            let a = vec![Fp::<P>::one(); m * k];
            let b_t = vec![Fp::<P>::one(); n * k];
            let mut out = vec![Fp::<P>::zero(); m * n];
            try_gemm::<P>(&a, &b_t, m, k, n, &mut out)
        }
        assert!(runs::<P62>(2, 3, 5));
        assert!(!runs::<P62>(0, 3, 5) && !runs::<P62>(2, 0, 5) && !runs::<P62>(2, 3, 0));
        set_force_scalar(true);
        assert!(!runs::<P62>(2, 3, 5));
        set_force_scalar(false);
        // 2^63 - 25, 2^31 - 19, 2^61 - 1 (canonical Mersenne storage) and 65521.
        assert!(!runs::<9_223_372_036_854_775_783>(2, 3, 5));
        assert!(!runs::<2_147_483_629>(2, 3, 5));
        assert!(!runs::<2_305_843_009_213_693_951>(2, 3, 5));
        assert!(!runs::<65_521>(2, 3, 5));
    }

    #[test]
    fn capability_reports_the_register_block_for_served_primes() {
        let lanes = |m, k, n| <Fp<P62> as FiniteField>::gemm_capability(m, k, n).lane_width;
        assert_eq!(lanes(64, 64, 64), BLOCK_COLS);
        assert_eq!(lanes(0, 64, 64), 1);
        let capability = <Fp<P62> as FiniteField>::gemm_capability(64, 64, 64);
        assert!(!capability.classical && !capability.panels);
        assert_eq!(
            <Fp<9_223_372_036_854_775_783> as FiniteField>::gemm_capability(64, 64, 64).lane_width,
            1
        );
    }
}

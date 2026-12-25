//! Whole-product kernels for Montgomery primes.
//! Large products on AVX2/FMA use exact signed binary64 digit
//! products. The portable integer kernel is described below.
//!
//! [`try_gemm`] computes `out = a · b_tᵀ` for Montgomery-stored `Fp<P>`
//! primes that no existing whole-product kernel serves on this build and
//! host, as reported by the availability predicates in [`super::simd_ops`].
//! Without vector byte GEMM, byte primes use packed byte dots, and
//! [`crate::reference::BytePrimeKernel::PortableRegisterBlock`] forces the
//! integer block in their place.
//! The portable kernel leaves `a` row-major and packs only rows of `b_t`
//! (columns of `b`) once per call into panels of [`BLOCK_COLS`] interleaved
//! rows. Canonical specialized storage and `P = 2` are excluded. Each output
//! row is produced [`BLOCK_COLS`] cells at a time: one storage word of `a` is
//! multiplied into [`BLOCK_COLS`] independent `u128` accumulators, which keeps the
//! 64×64→128 multiplier busy instead of serialising one dot product. The
//! panels let the inner loop read one contiguous stream per operand.
//!
//! Accumulation follows the delayed reduction of
//! [`FiniteField::mul_product_sum_wide`](crate::field::FiniteField::mul_product_sum_wide): a chunk of at most
//! [`FiniteField::max_unreduced_additions`](crate::field::FiniteField::max_unreduced_additions) raw products fits in `u128`
//! (at least four for every supported prime $P < 2^{63}$). At a chunk
//! boundary the high and low words of each accumulator are added into two
//! `u128` sums, `H` and `L`, so the chunk loop carries no modular reduction.
//! A cell's raw sum is
//! $V = H \cdot 2^{64} + L \equiv R^2 \sum a_i b_i \pmod P$, and its
//! Montgomery storage word is $V R^{-1} = (H \bmod P) + L R^{-1}$, three
//! REDCs per cell.
//!
//! Each chunk contributes less than $2^{64}$ to each of `H` and `L`;
//! at most `k ≤ usize::MAX ≤ u64::MAX` chunks therefore fit in `u128`.
//! Reducing the high word of either sum modulo `P` brings it below
//! $P R$, preserving its residue. Each REDC then has `t + mP < 2PR < 2^128`;
//! the third REDC's input is a product below $P^2 < PR$. Its two output
//! parts sum to less than $2P < 2^{64}$, so one subtraction suffices.
//!
//! The integer kernel supports every non-empty shape on every host.
//! Packing `b_t` costs `n · k` copies against `m · n · k`
//! multiply-adds, and a ragged last panel runs a narrower block instead of
//! padding. `Fp`'s [`FiniteField::gemm_capability`](crate::field::FiniteField::gemm_capability) reports [`BLOCK_COLS`]
//! as the lane width for the primes it serves, which sets the structural
//! threshold of the extension-field panel route
//! ([`crate::field::panel_gemm::structural_min_volume`]); callers override
//! that threshold through
//! [`crate::field::matrix::gemm_with_panel_threshold`].

#[cfg(feature = "simd")]
use gf2_kernels_simd::fp_medium_f64::ExactGemm;

use super::montgomery::{redc, MontConsts};
use super::{simd_ops, use_specialized_storage, Fp};
use crate::field::resources::ResourceMarker;

/// Output cells of one register block: the accumulators of one row of `a`
/// against this many packed rows of `b_t` (columns of `b`) live in
/// registers together.
pub(crate) const BLOCK_COLS: usize = 4;

/// Raw products per accumulator chunk: the bound of
/// [`Fp::max_unreduced_additions`], capped so that a chunk of
/// [`BLOCK_COLS`] interleaved columns still has a `usize` stride. A
/// compile-time constant, so the chunk loops carry no division.
pub(crate) const fn chunk_len<const P: u64>() -> usize {
    let max_product = (P as u128 - 1) * (P as u128 - 1);
    let bound = u128::MAX / max_product;
    let cap = (usize::MAX / BLOCK_COLS) as u128;
    if bound > cap {
        cap as usize
    } else {
        bound as usize
    }
}

/// Whether [`try_gemm`] serves `P`: Montgomery storage, excluding `P = 2`
/// and primes served by an existing whole-product kernel on this build and host.
///
/// The chunk length is [`chunk_len`]. The bound's minimum over supported primes is four, so a full
/// chunk supplies at least one product per output cell in a register block
/// before flushing its high and low words; no chunk-length decline is needed.
#[inline]
pub(crate) fn serves<const P: u64, M: ResourceMarker>(choice: crate::reference::Routes) -> bool {
    P != 2
        && !use_specialized_storage(P)
        && !simd_ops::fp_m31_gemm_classical_available::<P>()
        && !simd_ops::fp_small_gemm_classical_available::<P, M>(choice)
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
/// The integer kernel uses one packed B panel and O(mkn) integer work.
/// The digit kernel packs both operands for each of D(D+1)/2 exact
/// products, using O(D²mkn) work and O(mk + kn + mn + D) scratch.
/// Centered words use O(mkn) work and O((m+n)h + mn) scratch at depth h.
/// Splitting only B uses O(mkn) work and O(k(m+n)) packing space.
pub(crate) fn try_gemm<const P: u64, M: ResourceMarker>(
    choice: crate::reference::Routes,
    a: &[Fp<P, M>],
    b_t: &[Fp<P, M>],
    (m, k, n): (usize, usize, usize),
    out: &mut [Fp<P, M>],
    scratch: Option<&mut crate::field::panel_gemm::WorkspacePart>,
) -> bool {
    if !serves::<P, M>(choice) || m == 0 || k == 0 || n == 0 || forced_scalar() {
        return false;
    }
    assert_eq!(Some(a.len()), m.checked_mul(k), "block_gemm: a shape");
    assert_eq!(Some(b_t.len()), n.checked_mul(k), "block_gemm: b_t shape");
    assert_eq!(Some(out.len()), m.checked_mul(n), "block_gemm: out shape");

    #[cfg(feature = "simd")]
    if let Some(plan) = digit_plan::<P, M>(choice, m, k, n) {
        digit_product(plan, k, a, b_t, out);
        #[cfg(any(test, feature = "test-support"))]
        simd_ops::record_executed_prime_gemm_route(plan.route());
        return true;
    }
    simd_ops::with_gemm_buffers::<P, M, _>(scratch, |buffers| {
        integer_product(a, b_t, m, k, n, out, &mut buffers.block);
        #[cfg(test)]
        if P <= 251 {
            crate::field::matrix::record_gemm_observation(|o| o.byte_register_block = Some(true));
        }
    });
    true
}

fn integer_product<const P: u64, M: ResourceMarker>(
    a: &[Fp<P, M>],
    b_t: &[Fp<P, M>],
    m: usize,
    k: usize,
    n: usize,
    out: &mut [Fp<P, M>],
    panel: &mut Vec<u64>,
) {
    panel.resize(k * BLOCK_COLS.min(n), 0);
    for j0 in (0..n).step_by(BLOCK_COLS) {
        let width = BLOCK_COLS.min(n - j0);
        let panel = &mut panel[..k * width];
        pack_panel(&b_t[j0 * k..(j0 + width) * k], k, width, panel);
        match width {
            BLOCK_COLS => rows::<P, BLOCK_COLS, M>(a, panel, m, k, n, j0, out),
            3 => rows::<P, 3, M>(a, panel, m, k, n, j0, out),
            2 => rows::<P, 2, M>(a, panel, m, k, n, j0, out),
            _ => rows::<P, 1, M>(a, panel, m, k, n, j0, out),
        }
    }
}

#[cfg(feature = "simd")]
#[derive(Clone, Copy)]
pub(super) enum DigitPlan {
    Balanced {
        kernel: ExactGemm,
        depth: usize,
        count: usize,
    },
    Split(ExactGemm),
}

#[cfg(feature = "simd")]
impl DigitPlan {
    pub(super) fn route(self) -> simd_ops::PrimeGemmRoute {
        simd_ops::PrimeGemmRoute::Digits(match self {
            Self::Balanced { count, .. } => count,
            Self::Split(_) => 2,
        })
    }
}

/// Selects the exact signed kernel for a Montgomery product. The largest
/// positive width `s` satisfying `k · 2^(2s) ≤ 2^53` bounds every partial
/// dot of digit pairs. A narrower tuning override uses the same bound.
/// With `b = bit_length(P−1)`, `D = ceil(b/s)` balanced digits require
/// D(D+1)/2 full-length products. Auto can also admit centered words or
/// split only B under the chunk rules in [`crate::tuning::MontgomeryGemm`].
#[cfg(feature = "simd")]
pub(super) fn digit_plan<const P: u64, M: ResourceMarker>(
    choice: crate::reference::Routes,
    m: usize,
    k: usize,
    n: usize,
) -> Option<DigitPlan> {
    if P < (1 << 16) || !serves::<P, M>(choice) || forced_scalar() || m == 0 || k == 0 || n == 0 {
        return None;
    }
    let options = crate::tuning::active().gemm().montgomery();
    select_digits::<P>(
        [m, k, n],
        options,
        crate::tuning::host_caches().l2,
        crate::field::panel_gemm::in_multi_wave_base_batch(),
    )
}

#[cfg(feature = "simd")]
fn select_digits<const P: u64>(
    shape: [usize; 3],
    options: crate::tuning::MontgomeryGemm,
    l2: usize,
    multi_wave: bool,
) -> Option<DigitPlan> {
    use crate::tuning::MontgomeryGemmRoute;
    let [m, k, n] = shape;
    if options.route == MontgomeryGemmRoute::Integer {
        return None;
    }
    let (mr, nr) = options.tile.shape();
    let word = size_of::<f64>();
    // The structural admission runs first, so a shape Auto never admits
    // leaves before the digit-width arithmetic.
    if options.route == MontgomeryGemmRoute::Auto {
        let bytes = m.min(n).saturating_mul(k).saturating_mul(word);
        let admissible = match options.min_operand_bytes {
            Some(minimum) => bytes >= minimum.get(),
            None => bytes > l2 || (bytes == l2 && !multi_wave),
        };
        if m < mr || n < nr || !admissible {
            return None;
        }
    }
    let max_width = gf2_kernels_simd::fp_medium_f64::max_exact_digit_width(k)?;
    let s = options
        .digit_width
        .map_or(max_width, std::num::NonZeroU32::get);
    if s > max_width {
        return None;
    }
    let bits = (P - 1).ilog2() + 1;
    let count = bits.div_ceil(s) as usize;
    let width = (P / 2).next_power_of_two().ilog2();
    let cap = (1u64 << f64::MANTISSA_DIGITS)
        .checked_shr(2 * width)
        .unwrap_or(0);
    let auto_width = options.route == MontgomeryGemmRoute::Auto && options.digit_width.is_none();
    // Amortize partial-dot and integer-sum reads and writes over at least
    // as many packed input words per register tile.
    let centered = auto_width
        && count > 1
        && cap >= (4 * mr * nr).div_ceil(mr + nr) as u64
        && k as u128 <= u128::from(dot_bias::<P>()) / u128::from(P / 2).pow(2);
    let (depth, width, count) = if centered {
        (k.min(usize::try_from(cap).unwrap_or(usize::MAX)), width, 1)
    } else {
        (k, s, count)
    };
    let group = options.panel_group.map_or_else(
        || {
            ((l2 / word).saturating_sub(depth.saturating_mul(mr))
                / depth.saturating_add(mr).saturating_mul(nr))
            .max(1)
        },
        std::num::NonZeroUsize::get,
    );
    let kernel = crate::simd::maybe_fp_medium_f64()?.exact_gemm(
        [m, depth, n],
        width,
        options.tile,
        group,
    )?;
    if auto_width && bits == i32::BITS && kernel.supports_split_i32() {
        Some(DigitPlan::Split(kernel))
    } else {
        Some(DigitPlan::Balanced {
            kernel,
            depth,
            count,
        })
    }
}

/// Adding B/2 at each lower digit position lets packing extract any balanced
/// digit directly. Subtract B/2 from each lower chunk of the biased word and
/// keep the signed top quotient. Their weighted sum recovers the centered
/// input. In the full-length decomposition its magnitude is below B^D/2,
/// so the top digit also fits ±B/2. A single centered word needs no split
/// and can use the kernel's full ±B bound.
#[cfg(feature = "simd")]
struct BalancedRadix {
    width: u32,
    count: usize,
    bias: i64,
}

#[cfg(feature = "simd")]
impl BalancedRadix {
    fn new(width: u32, count: usize) -> Self {
        let half = 1 << (width - 1);
        // (D−1)s < bit_length(P−1) ≤ 63, so bias and centered word fit i64 together.
        let bias = (1..count).fold(0, |acc, _| (acc << width) + half);
        Self { width, count, bias }
    }

    fn biased<const P: u64, M: ResourceMarker>(&self, x: Fp<P, M>) -> i64 {
        centered_word(x) + self.bias
    }

    fn digit(&self, index: usize) -> impl Fn(i64) -> i32 {
        let shift = index * self.width as usize;
        let (mask, offset) = if index + 1 == self.count {
            (-1i64, 0)
        } else {
            ((1 << self.width) - 1, 1 << (self.width - 1))
        };
        move |word| (((word >> shift) & mask) as i32) - offset
    }
}

#[cfg(feature = "simd")]
fn centered_word<const P: u64, M: ResourceMarker>(x: Fp<P, M>) -> i64 {
    let raw = x.raw_storage() as i64;
    if raw > (P / 2) as i64 {
        raw - P as i64
    } else {
        raw
    }
}

/// A multiple of P near the middle of the storage word. For supported
/// P < 2^63 it exceeds 2^62 - 1, so either sign of an exact dot fits.
#[cfg(feature = "simd")]
const fn dot_bias<const P: u64>() -> u64 {
    (1u64 << 63) / P * P
}

#[cfg(feature = "simd")]
fn lift_signed_dot<const P: u64>(dot: i64) -> u64 {
    const { dot_bias::<P>() }.wrapping_add_signed(dot)
}

#[cfg(feature = "simd")]
fn digit_product<const P: u64, M: ResourceMarker>(
    plan: DigitPlan,
    k: usize,
    a: &[Fp<P, M>],
    bt: &[Fp<P, M>],
    out: &mut [Fp<P, M>],
) {
    use super::montgomery::{mont_add, mont_sub};
    let (kernel, depth, count) = match plan {
        DigitPlan::Split(kernel) => {
            kernel.split_i32_product(
                a,
                bt,
                |&x| centered_word(x) as i32,
                |dot| {
                    // k < 2^17 and |word| ≤ 2^31, hence |dot| < 2^79.
                    // P is 32 bits: adding P·R/2 places either sign inside [0, P·R).
                    let lifted = (u128::from(P) << 63).wrapping_add_signed(dot);
                    Fp::from_raw_storage(redc::<P>(lifted))
                },
                out,
            );
            return;
        }
        DigitPlan::Balanced {
            kernel,
            depth,
            count,
        } => (kernel, depth, count),
    };
    if depth < k {
        centered_product(kernel, depth, k, a, bt, out);
        return;
    }
    let radix = BalancedRadix::new(kernel.digit_width(), count);
    let mut power = vec![1; 2 * count - 1];
    for i in 1..power.len() {
        power[i] = (((power[i - 1] as u128) << radix.width) % P as u128) as u64;
    }
    let mut dots = vec![0.; out.len()];
    out.fill(Fp::from_raw_storage(0));
    let mut accumulate = |i, j: Option<usize>, weight| {
        let first = radix.digit(i);
        if let Some(j) = j {
            let second = radix.digit(j);
            kernel.product(
                a,
                bt,
                |&x| {
                    let word = radix.biased(x);
                    first(word) + second(word)
                },
                &mut dots,
            );
        } else {
            kernel.product(a, bt, |&x| first(radix.biased(x)), &mut dots);
        }
        for (dst, &dot) in out.iter_mut().zip(&dots) {
            // The unsigned representative times weight is below R·P.
            let term = redc::<P>(u128::from(lift_signed_dot::<P>(dot as i64)) * u128::from(weight));
            *dst = Fp::from_raw_storage(mont_add::<P>(dst.raw_storage(), term));
        }
    };
    for i in 0..count {
        // Each pair sum includes both diagonals. Remove their weights
        // from the direct diagonal products so only cross terms remain.
        let mut diagonal = power[2 * i];
        for j in 0..count {
            if i != j {
                diagonal = mont_sub::<P>(diagonal, power[i + j]);
            }
        }
        accumulate(i, None, diagonal);
        for j in i + 1..count {
            accumulate(i, Some(j), power[i + j]);
        }
    }
}

/// The kernel consumes contiguous rows. Stage one inner slice of each
/// operand at a time, padding only the last slice with zeroes.
#[cfg(feature = "simd")]
fn centered_product<const P: u64, M: ResourceMarker>(
    kernel: ExactGemm,
    h: usize,
    k: usize,
    a: &[Fp<P, M>],
    bt: &[Fp<P, M>],
    out: &mut [Fp<P, M>],
) {
    let mut left = vec![0i32; a.len() / k * h];
    let mut right = vec![0i32; bt.len() / k * h];
    let mut dots = vec![0.; out.len()];
    let mut sums = vec![0i64; out.len()];
    for start in (0..k).step_by(h) {
        let live = h.min(k - start);
        let stage = |source: &[Fp<P, M>], dst: &mut [i32]| {
            for (row, chunk) in source.chunks_exact(k).zip(dst.chunks_exact_mut(h)) {
                for (slot, &x) in chunk.iter_mut().zip(&row[start..start + live]) {
                    *slot = centered_word(x) as i32;
                }
                chunk[live..].fill(0);
            }
        };
        stage(a, &mut left);
        stage(bt, &mut right);
        kernel.product(&left, &right, |&x| x, &mut dots);
        // Each partial is exact in binary64. The planner bounds the whole
        // signed dot by dot_bias, so integer addition stays exact across chunks.
        if start + live == k {
            for ((cell, &sum), &dot) in out.iter_mut().zip(&sums).zip(&dots) {
                *cell = Fp::from_raw_storage(redc::<P>(u128::from(lift_signed_dot::<P>(
                    sum + dot as i64,
                ))));
            }
        } else {
            for (sum, &dot) in sums.iter_mut().zip(&dots) {
                *sum += dot as i64;
            }
        }
    }
}

/// Interleaves `width` rows of length `k` so that step `l` of row `c` lands
/// at `panel[l * width + c]`.
fn pack_panel<const P: u64, M: ResourceMarker>(
    rows: &[Fp<P, M>],
    k: usize,
    width: usize,
    panel: &mut [u64],
) {
    for (c, row) in rows.chunks_exact(k).enumerate() {
        for (slot, x) in panel[c..].iter_mut().step_by(width).zip(row) {
            *slot = x.raw_storage();
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn rows<const P: u64, const W: usize, M: ResourceMarker>(
    a: &[Fp<P, M>],
    panel: &[u64],
    m: usize,
    k: usize,
    n: usize,
    j0: usize,
    out: &mut [Fp<P, M>],
) {
    for i in 0..m {
        let cells = block::<P, W, M>(&a[i * k..(i + 1) * k], panel);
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
fn block<const P: u64, const W: usize, M: ResourceMarker>(
    a_row: &[Fp<P, M>],
    panel: &[u64],
) -> [u64; W] {
    block_chunked::<P, W, M>(a_row, panel, const { chunk_len::<P>() })
}

/// [`block`] with an explicit chunk length; inlined so that `block`'s
/// constant chunk length folds into the loops.
#[inline(always)]
fn block_chunked<const P: u64, const W: usize, M: ResourceMarker>(
    a_row: &[Fp<P, M>],
    panel: &[u64],
    chunk: usize,
) -> [u64; W] {
    let mut high = [0u128; W];
    let mut low = [0u128; W];
    for (a_chunk, b_chunk) in a_row.chunks(chunk).zip(panel.chunks(chunk * W)) {
        let mut acc = [0u128; W];
        for (x, b) in a_chunk.iter().zip(b_chunk.as_chunks::<W>().0) {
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
    std::array::from_fn(|c| reduce_sum::<P>(high[c], low[c]))
}

/// Reduces `H · 2^64 + L` to a Montgomery storage word.
#[inline]
fn reduce_sum<const P: u64>(high: u128, low: u128) -> u64 {
    // `H · 2^64 · R⁻¹ = H`, so the word is `(H mod P) + L R⁻¹`.
    // `H mod P` is REDC(H) times `R² mod P`, avoiding a 128-bit remainder.
    let low_part = redc::<P>(below_p_r::<P>(low));
    let high_part =
        redc::<P>(redc::<P>(below_p_r::<P>(high)) as u128 * MontConsts::<P>::R2_MOD_P as u128);
    let sum = low_part + high_part;
    if sum >= P {
        sum - P
    } else {
        sum
    }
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
    use crate::field::resources::Ordinary;
    use crate::field::ConstField;
    use crate::field::FiniteField;

    // 2^32 - 5: deterministic u64 Miller–Rabin prime; generic shape, hence Montgomery.
    const P32: u64 = 4_294_967_291;
    // 2^48 - 59: deterministic u64 Miller–Rabin prime; generic shape, hence Montgomery.
    const P48: u64 = 281_474_976_710_597;
    // 2^63 - 25: deterministic u64 Miller–Rabin prime; generic shape, hence Montgomery (kmax = 4).
    const P63: u64 = 9_223_372_036_854_775_783;
    const P62: u64 = 4_611_686_018_427_387_847;
    const SHAPES: [usize; 5] = [0, 1, 63, 64, 65];

    fn matrix<const P: u64>(rows: usize, cols: usize, seed: u64) -> FieldMatrix<Fp<P>> {
        let mut rng = crate::rng::Lcg::new(seed);
        let mut out = FieldMatrix::new(rows, cols, Fp::<P>::zero());
        for i in 0..rows {
            for j in 0..cols {
                out.set(i, j, Fp::new(rng.next_u64()));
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
        #[cfg(feature = "simd")]
        {
            use crate::tuning::{MontgomeryGemm, MontgomeryGemmRoute};
            let options = MontgomeryGemm {
                route: MontgomeryGemmRoute::Digits,
                ..Default::default()
            };
            let (m, k, n) = (a.rows(), a.cols(), b.cols());
            gf2_kernels_simd::contract::require_detected(
                "avx2+fma",
                gf2_kernels_simd::fp_medium_f64::detect(),
            );
            let plan = select_digits::<P>([m, k, n], options, 0, false);
            assert_eq!(plan.is_some(), m != 0 && k != 0 && n != 0);
            if let Some(plan) = plan {
                let bt = b.transpose();
                let mut out = vec![Fp::one(); m * n];
                digit_product(plan, k, a.as_data_slice(), bt.as_data_slice(), &mut out);
                assert_eq!(out, scalar.as_data_slice());
                if let Some(auto) = select_digits::<P>([m, k, n], Default::default(), 0, false) {
                    digit_product(auto, k, a.as_data_slice(), bt.as_data_slice(), &mut out);
                    assert_eq!(out, scalar.as_data_slice());
                }
                integer_product(
                    a.as_data_slice(),
                    bt.as_data_slice(),
                    m,
                    k,
                    n,
                    &mut out,
                    &mut Vec::new(),
                );
                assert_eq!(out, scalar.as_data_slice());
            }
        }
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

    fn check_word_boundaries<const P: u64>() {
        assert!(serves::<P, Ordinary>(crate::reference::Routes::AUTOMATIC));
        for m in SHAPES {
            for k in SHAPES {
                for n in SHAPES {
                    let a = matrix::<P>(m, k, (m * 31 + k) as u64);
                    let b = matrix::<P>(k, n, (k * 37 + n) as u64 + 1);
                    assert_matches_scalar_route(&a, &b);
                    let top = Fp::<P>::new(P - 1);
                    assert_matches_scalar_route(
                        &FieldMatrix::new(m, k, top),
                        &FieldMatrix::new(k, n, top),
                    );
                }
            }
        }
    }

    #[cfg(feature = "simd")]
    #[test]
    fn signed_dot_lift_preserves_extreme_residues() {
        fn check<const P: u64>() {
            let bound = 1i64 << f64::MANTISSA_DIGITS;
            for d in [-bound, -bound + 1, -1, 0, 1, bound - 1, bound] {
                let lifted = lift_signed_dot::<P>(d);
                assert_eq!(lifted % P, i128::from(d).rem_euclid(i128::from(P)) as u64);
            }
        }
        check::<16_777_213>();
        check::<4_294_967_279>();
        check::<P63>();
    }

    #[test]
    fn exact_digit_products_match_scalar_at_width_boundaries() {
        fn check<const P: u64>() {
            // Cover the word edges and each exact-width transition through
            // the first four-digit dot, with ragged rows and columns.
            let boundaries = [2usize, 8, 32, 128, 512, 2048];
            for k in SHAPES
                .into_iter()
                .chain(boundaries.into_iter().flat_map(|k| [k - 1, k, k + 1]))
            {
                let a = matrix::<P>(5, k, k as u64);
                let b = matrix::<P>(k, 13, k as u64 + 1);
                assert_matches_scalar_route(&a, &b);
            }
        }
        check::<65_537>();
        check::<16_777_213>();
        check::<2_147_483_629>();
        check::<P32>();
        check::<P62>();
        check::<P63>();
    }

    #[test]
    fn extreme_centered_products_match_scalar_across_chunks() {
        fn check<const P: u64>() {
            let words = [0, 1, P / 2, P / 2 + 1, P - 1];
            for k in SHAPES
                .into_iter()
                .chain([127, 128, 129, 255, 256, 257, 1024])
            {
                let mut a = FieldMatrix::new(5, k, Fp::<P>::zero());
                let mut b = FieldMatrix::new(k, 13, Fp::<P>::zero());
                for l in 0..k {
                    for (i, &word) in words.iter().enumerate() {
                        a.set(i, l, Fp::from_raw_storage(word));
                    }
                    for j in 0..13 {
                        let shift = if j >= words.len() { l } else { 0 };
                        b.set(l, j, Fp::from_raw_storage(words[(j + shift) % words.len()]));
                    }
                }
                assert_matches_scalar_route(&a, &b);
            }
        }
        check::<16_777_213>();
        check::<4_294_967_279>();
    }

    #[test]
    fn kernel_matches_scalar_route_at_word_boundaries() {
        check_word_boundaries::<P62>();
    }

    #[test]
    fn kernel_matches_scalar_route_at_word_boundaries_p32() {
        check_word_boundaries::<P32>();
    }

    #[test]
    fn kernel_matches_scalar_route_at_word_boundaries_p48() {
        check_word_boundaries::<P48>();
    }

    #[cfg(feature = "simd")]
    #[test]
    fn centered_chunks_respect_the_integer_sum_bound_and_digit_override() {
        use crate::tuning::MontgomeryGemm;

        gf2_kernels_simd::contract::require_detected(
            "avx2+fma",
            gf2_kernels_simd::fp_medium_f64::detect(),
        );
        const P: u64 = 16_777_213;
        let limit = (dot_bias::<P>() / (P / 2).pow(2)) as usize;
        let route = |k, options| match select_digits::<P>([4, k, 12], options, 0, false) {
            Some(DigitPlan::Balanced { depth, count, .. }) => (depth, count),
            _ => panic!("expected balanced product"),
        };
        assert_eq!(route(limit, Default::default()).1, 1);
        assert!(route(limit + 1, Default::default()).1 > 1);
        let explicit = MontgomeryGemm {
            digit_width: std::num::NonZeroU32::new(16),
            ..Default::default()
        };
        assert_eq!(route(256, explicit), (256, 2));
    }

    #[cfg(feature = "simd")]
    #[test]
    fn split_words_follow_modulus_width_channel_capacity_and_overrides() {
        use crate::tuning::{MontgomeryGemm, MontgomeryGemmRoute};
        fn split<const P: u64>(k: usize, options: MontgomeryGemm) -> bool {
            matches!(
                select_digits::<P>([4, k, 12], options, 0, false),
                Some(DigitPlan::Split(_))
            )
        }
        let auto = MontgomeryGemm::default();
        let isa = gf2_kernels_simd::fp_medium_f64::detect().is_some();
        let limit = (i64::MAX >> 46) as usize;
        assert_eq!(split::<P32>(limit, auto), isa);
        assert!(!split::<P32>(limit + 1, auto));
        assert_eq!(split::<4_294_967_279>(129, auto), isa);
        assert!(!split::<2_147_483_629>(129, auto));
        assert!(!split::<P48>(129, auto));
        for options in [
            MontgomeryGemm {
                digit_width: 16.try_into().ok(),
                ..auto
            },
            MontgomeryGemm {
                route: MontgomeryGemmRoute::Digits,
                ..auto
            },
            MontgomeryGemm {
                route: MontgomeryGemmRoute::Integer,
                ..auto
            },
        ] {
            assert!(!split::<P32>(129, options));
        }
    }

    #[cfg(feature = "simd")]
    #[test]
    fn digit_l2_equality_respects_batch_and_overrides() {
        use crate::tuning::{MontgomeryGemm, MontgomeryGemmRoute};

        let l2 = 16 * 64 * size_of::<f64>();
        let isa = gf2_kernels_simd::fp_medium_f64::detect().is_some();
        let structural = MontgomeryGemm::default();
        let inclusive = MontgomeryGemm {
            min_operand_bytes: l2.try_into().ok(),
            ..structural
        };
        let integer = MontgomeryGemm {
            route: MontgomeryGemmRoute::Integer,
            ..inclusive
        };
        let forced = MontgomeryGemm {
            route: MontgomeryGemmRoute::Digits,
            ..inclusive
        };
        for multi_wave in [false, true] {
            for (options, admitted) in [
                (structural, [false, !multi_wave, true]),
                (inclusive, [false, true, true]),
                (integer, [false; 3]),
                (forced, [true; 3]),
            ] {
                for (n, expected) in (15..=17).zip(admitted) {
                    assert_eq!(
                        select_digits::<P62>([17, 64, n], options, l2, multi_wave).is_some(),
                        isa && expected,
                        "{options:?}, {n} columns, multi-wave: {multi_wave}"
                    );
                }
            }
        }
    }

    #[cfg(feature = "simd")]
    #[test]
    fn balanced_radices_reconstruct_signed_words_and_products() {
        use crate::tuning::{ExactTile, MontgomeryGemm, MontgomeryGemmRoute};
        fn check<const P: u64>() {
            for s in 1..=27 {
                let radix = 1u64 << s;
                let half = radix / 2;
                let tie = (half - 1) * radix + half;
                for tile in [ExactTile::OneByFour, ExactTile::FourByTwelve] {
                    let (mr, nr) = tile.shape();
                    let options = MontgomeryGemm {
                        route: MontgomeryGemmRoute::Digits,
                        tile,
                        panel_group: 2.try_into().ok(),
                        digit_width: s.try_into().ok(),
                        ..Default::default()
                    };
                    for (m, n) in [
                        (mr.saturating_sub(1).max(1), nr - 1),
                        (mr, nr),
                        (mr + 1, 2 * nr + 1),
                    ] {
                        let plan = select_digits::<P>([m, 1, n], options, 0, false);
                        assert_eq!(
                            plan.is_some(),
                            gf2_kernels_simd::fp_medium_f64::detect().is_some() && s <= 26
                        );
                        if let Some(selected) = plan {
                            let DigitPlan::Balanced { kernel, count, .. } = selected else {
                                panic!("explicit digits must select the full-length decomposition");
                            };
                            let split = BalancedRadix::new(kernel.digit_width(), count);
                            let words = [
                                0,
                                1,
                                P - 1,
                                P / 2,
                                P / 2 + 1,
                                half % P,
                                P - half % P,
                                tie % P,
                                P - tie % P,
                            ];
                            for word in words {
                                let x = Fp::<P>::from_raw_storage(word);
                                let biased = split.biased(x);
                                let reconstructed = (0..count).rev().fold(0i128, |acc, i| {
                                    let digit = split.digit(i)(biased);
                                    assert!(u64::from(digit.unsigned_abs()) <= half);
                                    (acc << s) + i128::from(digit)
                                });
                                let centered = if word > P / 2 {
                                    i128::from(word) - i128::from(P)
                                } else {
                                    i128::from(word)
                                };
                                assert_eq!(reconstructed, centered);
                                // Sweep tile edges for the production-size digit counts.
                                if count > 4 && (m != mr || n != nr || word != P / 2) {
                                    continue;
                                }
                                let bt: Vec<_> = words
                                    .iter()
                                    .copied()
                                    .cycle()
                                    .take(n)
                                    .map(Fp::from_raw_storage)
                                    .collect();
                                let mut out = vec![Fp::one(); m * n];
                                digit_product(selected, 1, &vec![x; m], &bt, &mut out);
                                for row in out.chunks_exact(n) {
                                    assert!(row
                                        .iter()
                                        .zip(&bt)
                                        .all(|(v, y)| *v == x * *y && v.raw_storage() < P));
                                }
                            }
                        }
                    }
                }
            }
        }
        check::<P32>();
        check::<P48>();
        check::<P62>();
        check::<P63>();
    }

    #[test]
    fn chunk_length_is_the_delayed_reduction_bound() {
        assert_eq!(chunk_len::<P62>(), Fp::<P62>::max_unreduced_additions());
        assert_eq!(chunk_len::<P63>(), Fp::<P63>::max_unreduced_additions());
        assert_eq!(
            chunk_len::<P32>(),
            Fp::<P32>::max_unreduced_additions().min(usize::MAX / BLOCK_COLS)
        );
        assert!(chunk_len::<P32>().checked_mul(BLOCK_COLS).is_some());
    }

    #[test]
    fn kernel_matches_scalar_route_at_word_boundaries_p63() {
        check_word_boundaries::<P63>();
    }

    fn check_accumulator_bound<const P: u64>() {
        let kmax = Fp::<P>::max_unreduced_additions();
        // The 32/48-bit bounds need unallocatable matrices. Exercise real
        // matrices here and their exact bounds with repeated-term sums below.
        let chunk = kmax.min(65);
        for k in SHAPES
            .into_iter()
            .chain([chunk - 1, chunk, chunk + 1, 4 * chunk + 3])
        {
            for (m, n) in [(1, 1), (3, 5), (65, 65)] {
                // p-1 as a canonical value and as the maximal raw word.
                for top in [Fp::<P>::new(P - 1), Fp::<P>::from_raw_storage(P - 1)] {
                    let a = FieldMatrix::new(m, k, top);
                    let b = FieldMatrix::new(k, n, top);
                    assert_matches_scalar_route(&a, &b);
                }
            }
        }

        // u128 counts also represent kmax+1 when kmax is usize::MAX.
        let kmax = kmax as u128;
        for k in [kmax - 1, kmax, kmax + 1] {
            for top in [Fp::<P>::new(P - 1), Fp::<P>::from_raw_storage(P - 1)] {
                let product = u128::from(top.raw_storage()).pow(2);
                let whole = product * kmax;
                let tail = product * (k % kmax);
                let high = (whole >> 64) * (k / kmax) + (tail >> 64);
                let low = (whole as u64 as u128) * (k / kmax) + tail as u64 as u128;
                let got = Fp::<P>::from_raw_storage(reduce_sum::<P>(high, low));
                let value = u128::from(top.value());
                let expected = (value * value % P as u128) * (k % P as u128) % P as u128;
                assert_eq!(u128::from(got.value()), expected, "P={P}, k={k}");
            }
        }

        // Exercise the chunk loop without enormous allocations, including
        // full-width high and low words on the 63-bit modulus.
        for k in [
            BLOCK_COLS - 1,
            BLOCK_COLS,
            BLOCK_COLS + 1,
            4 * BLOCK_COLS + 3,
        ] {
            let a = vec![Fp::<P>::from_raw_storage(P - 1); k];
            let b = matrix::<P>(BLOCK_COLS, k, 19);
            let mut panel = vec![0; k * BLOCK_COLS];
            pack_panel(b.as_data_slice(), k, BLOCK_COLS, &mut panel);
            let got = block_chunked::<P, BLOCK_COLS, _>(&a, &panel, BLOCK_COLS);
            for (j, raw) in got.into_iter().enumerate() {
                let expected = (0..k).fold(Fp::<P>::zero(), |sum, l| sum + a[l] * b.get(j, l));
                assert_eq!(Fp::<P>::from_raw_storage(raw), expected);
            }
        }
    }

    #[test]
    fn kernel_matches_scalar_route_at_the_accumulator_bound() {
        check_accumulator_bound::<P62>();
    }

    #[test]
    fn kernel_matches_scalar_route_at_the_accumulator_bound_p32() {
        check_accumulator_bound::<P32>();
    }

    #[test]
    fn kernel_matches_scalar_route_at_the_accumulator_bound_p48() {
        check_accumulator_bound::<P48>();
    }

    #[test]
    fn kernel_matches_scalar_route_at_the_accumulator_bound_p63() {
        assert_eq!(Fp::<P63>::max_unreduced_additions(), BLOCK_COLS);
        check_accumulator_bound::<P63>();
    }

    #[test]
    fn reduction_matches_modular_arithmetic_for_full_width_sums() {
        fn check<const P: u64>() {
            let r = (1u128 << 64) % P as u128;
            for high in [0, 1, P as u128, 1u128 << 64, u128::MAX] {
                for low in [0, 1, P as u128, 1u128 << 64, u128::MAX] {
                    let raw = reduce_sum::<P>(high, low);
                    assert!(raw < P);
                    // Multiplying the returned storage word by R recovers
                    // the raw product sum's residue.
                    let expected = ((high % P as u128) * r + low % P as u128) % P as u128;
                    assert_eq!(u128::from(raw) * r % P as u128, expected);
                    let below = below_p_r::<P>(low);
                    assert!(below < (P as u128) << 64);
                    assert_eq!(below % P as u128, low % P as u128);
                }
            }
        }
        check::<P32>();
        check::<P48>();
        check::<P62>();
        check::<P63>();
    }

    #[test]
    fn existing_whole_product_kernels_keep_precedence() {
        fn check<const P: u64>() {
            let available = simd_ops::fp_m31_gemm_classical_available::<P>()
                || simd_ops::fp_small_gemm_classical_available::<P, Ordinary>(
                    crate::reference::Routes::AUTOMATIC,
                );
            let a = vec![Fp::<P>::one(); 3 * 65];
            let b_t = vec![Fp::<P>::one(); 5 * 65];
            let mut out = vec![Fp::<P>::zero(); 3 * 5];
            if available {
                assert!(!serves::<P, Ordinary>(crate::reference::Routes::AUTOMATIC));
                assert!(!try_gemm(
                    crate::reference::Routes::AUTOMATIC,
                    &a,
                    &b_t,
                    (3, 65, 5),
                    &mut out,
                    None
                ));
                assert!(out.iter().all(|x| *x == Fp::<P>::zero()));
                let capability =
                    Fp::<P>::gemm_capability(crate::reference::Routes::AUTOMATIC, 3, 65, 5);
                assert!(capability.classical);
                assert_eq!(
                    capability.lane_width,
                    simd_ops::fp_gemm_lane_width::<P, Ordinary>(
                        crate::reference::Routes::AUTOMATIC,
                        3,
                        65,
                        5
                    )
                );
            } else {
                assert_eq!(
                    serves::<P, Ordinary>(crate::reference::Routes::AUTOMATIC),
                    !use_specialized_storage(P)
                );
            }
            let mut part = Default::default();
            for lend in [false, true] {
                out.fill(Fp::<P>::zero());
                set_force_scalar(true);
                let ran = Fp::<P>::try_simd_gemm_classical(
                    crate::reference::Routes::AUTOMATIC,
                    &a,
                    &b_t,
                    3,
                    65,
                    5,
                    &mut out,
                    lend.then_some(&mut part),
                );
                set_force_scalar(false);
                assert_eq!(ran, available);
                if ran {
                    assert!(out.iter().all(|x| *x == Fp::<P>::new(65)));
                } else {
                    assert!(out.iter().all(|x| *x == Fp::<P>::zero()));
                }
            }
        }
        check::<65_521>();
        check::<251>();
        check::<{ (1 << 31) - 1 }>();
    }

    #[test]
    fn kernel_runs_only_for_served_primes_and_nonempty_shapes() {
        fn runs<const P: u64>(m: usize, k: usize, n: usize) -> bool {
            let a = vec![Fp::<P>::one(); m * k];
            let b_t = vec![Fp::<P>::one(); n * k];
            let mut out = vec![Fp::<P>::zero(); m * n];
            try_gemm::<P, _>(
                crate::reference::Routes::AUTOMATIC,
                &a,
                &b_t,
                (m, k, n),
                &mut out,
                None,
            )
        }
        assert!(runs::<P62>(2, 3, 5));
        assert!(!runs::<P62>(0, 3, 5) && !runs::<P62>(2, 0, 5) && !runs::<P62>(2, 3, 0));
        set_force_scalar(true);
        assert!(!runs::<P62>(2, 3, 5));
        set_force_scalar(false);
        assert!(runs::<P32>(2, 3, 5));
        assert!(runs::<P48>(2, 3, 5));
        assert!(runs::<P63>(2, 3, 5));
        assert!(runs::<2_147_483_629>(2, 3, 5));
        // Its vector kernel is not a whole-product kernel.
        assert!(runs::<65_537>(2, 3, 5));
        // Canonical Mersenne and Proth storage, and the even prime.
        assert!(!runs::<2>(2, 3, 5));
        assert!(!runs::<2_013_265_921>(2, 3, 5));
        assert!(!runs::<2_305_843_009_213_693_951>(2, 3, 5));
        assert_eq!(
            runs::<65_521>(2, 3, 5),
            !simd_ops::fp_small_gemm_classical_available::<65_521, Ordinary>(
                crate::reference::Routes::AUTOMATIC,
            )
        );
    }

    #[test]
    fn capability_reports_the_register_block_for_served_primes() {
        fn check<const P: u64>() {
            // A single output cannot fill the automatic binary64 tile.
            let capability =
                Fp::<P>::gemm_capability(crate::reference::Routes::AUTOMATIC, 1, 64, 1);
            assert_eq!(capability.lane_width, BLOCK_COLS);
            assert!(!capability.classical && !capability.panels);
            for shape in [(0, 64, 64), (64, 0, 64), (64, 64, 0)] {
                assert_eq!(
                    Fp::<P>::gemm_capability(
                        crate::reference::Routes::AUTOMATIC,
                        shape.0,
                        shape.1,
                        shape.2
                    )
                    .lane_width,
                    1
                );
            }
        }
        check::<P32>();
        check::<P48>();
        check::<P62>();
        check::<P63>();
    }
}

//! AVX2 + FMA3 (`_mm256_fmadd_pd`) exact binary64 kernels: the f64-cascade
//! GEMM for medium `Fp<P>` with `P ∈ (251, 65536)` and the matrix-vector
//! product for odd moduli below `2^32`. [`detect`] returns the safe
//! function-pointer wrappers in [`FpMediumF64Fns`], or `None` without AVX2 and
//! FMA3; callers then fall back to the u16-lane [`crate::fp_medium`] panel
//! kernel or scalar code. [`ExactGemm`] uses the same accumulator for bounded
//! signed integer products.

/// Whole-gemm fast path for canonical-residue `Fp<P>` operands with
/// `P ∈ (251, 65535]`, dispatched on AVX2 + FMA3 hosts.
///
/// Computes `c[i*n + j] = (∑_t a[i*k + t] * bt[j*k + t]) mod p` for
/// every `(i, j) ∈ [0, m) × [0, n)`, where `bt` is the row-major
/// transpose of the right operand (length `n * k`). Inputs are `f64`
/// lanes carrying canonical residues in `[0, p)`; outputs are
/// canonical u16 cells in `[0, p)`. The argument after `p` is the k-axis
/// chunk cap: the kernel reduces its accumulators after every
/// `min(k, cap)` steps.
///
/// # Panics
///
/// Panics unless `a.len() == m * k`, `bt.len() == n * k`,
/// `c.len() == m * n` and the cap lies in `1..=`[`K_CHUNK_CAP_MAX`].
pub type FpMediumF64GemmFn = fn(&[f64], &[f64], usize, usize, usize, u16, usize, &mut [u16]);

/// Conservative default of the tuning profile's `prime_route.f64_k_chunk_cap`
/// in `gf2-core`: it keeps the B-panel slice one chunk reads at
/// `4096 · 12 · 8` bytes = 384 KiB.
pub const K_CHUNK_CAP: usize = 4096;

/// Largest admissible k-axis chunk cap: with `(p-1)² < 2^32`, `2^21` products
/// per chunk keep every lane below `2^53`, the f64 exact-integer range.
pub const K_CHUNK_CAP_MAX: usize = 1 << 21;

/// Bundle of exact f64-FMA SIMD batch operations.
///
/// Populated at runtime by [`detect`] when both AVX2 and FMA3 are
/// available. The prime `p` is a runtime argument.
#[derive(Copy, Clone)]
#[non_exhaustive]
pub struct FpMediumF64Fns {
    /// Whole-gemm `Fp<P>` AVX2 + FMA3 f64-cascade kernel for medium primes.
    pub batch_gemm_fn: FpMediumF64GemmFn,
    /// Matrix-vector product `matvec_fn(rows, x, p, out)`: writes
    /// `out[i] = (∑_t rows[i*k + t] · x_t) mod p` in `[0, p)` for an odd
    /// modulus `p ≥ 3`, with `m = out.len()` and `k = rows.len() / m`
    /// (`k = 0` when `m = 0`). Every
    /// entry of the row-major `rows` is an integer of magnitude at most
    /// `h = (p - 1) / 2`. `x` is one plane, `x.len() == k` and `x_t = x[t]`
    /// with `|x_t| ≤ h`, for `p < 2^26`; or two signed digit planes,
    /// `x.len() == 2k` and `x_t = x[t] + 2^16 · x[k + t]` with every digit of
    /// magnitude at most `2^15`. Another value gives an unspecified residue.
    /// Lanes accumulate `(2^53 - p) / (h · x_max)` products between
    /// reductions, `x_max` the bound of a plane entry. Work is `O(mk)` per
    /// plane.
    ///
    /// # Panics
    ///
    /// Panics with `exact_matvec: rows shape` unless `rows.len() == m * k`,
    /// with `exact_matvec: x shape` unless `x.len()` is `k` or `2k`, and
    /// unless `p` is odd and at least 3 and a one-plane `x` with `k > 0` has
    /// `p < 2^26`.
    pub matvec_fn: fn(&[i32], &[f64], u32, &mut [u32]),
    /// Fused product `matvec_transposed_fn(rows, x, w, p, out, out_t)`:
    /// writes [`Self::matvec_fn`]'s `out` and
    /// `out_t[t] = (∑_i w_i · rows[i*k + t]) mod p` from one read of `rows`,
    /// with `m = out.len()` and `k = out_t.len()`. `x.len()` is `k` or `2k`
    /// and `w.len()` is `m` or `2m`, one plane or two signed digit planes
    /// under `matvec_fn`'s magnitude rule. Work is `O(mk)` per plane with an
    /// `O(k)` scratch row.
    ///
    /// # Panics
    ///
    /// Panics with `exact_matvec: rows shape` unless `rows.len() == m * k`,
    /// with `exact_matvec: x shape` or `exact_matvec: w shape` for another
    /// length, and unless `p` is odd and at least 3 and, for `m, k > 0`, a
    /// one-plane vector has `p < 2^26`.
    // A type alias would add a public name.
    #[allow(clippy::type_complexity)]
    pub matvec_transposed_fn: fn(&[i32], &[f64], &[f64], u32, &mut [u32], &mut [u32]),
}

table_debug!(FpMediumF64Fns);

/// Detect and return the best available medium-prime f64-FMA SIMD
/// function bundle.
///
/// Returns `None` on non-x86_64 targets, or when the runtime CPU lacks
/// either AVX2 or FMA3.
pub fn detect() -> Option<FpMediumF64Fns> {
    #[cfg(target_arch = "x86_64")]
    if is_x86_feature_detected!("avx2") && is_x86_feature_detected!("fma") {
        return Some(FpMediumF64Fns {
            batch_gemm_fn: batch_gemm_safe,
            matvec_fn: matvec_safe,
            matvec_transposed_fn: matvec_transposed_safe,
        });
    }
    None
}

#[cfg(target_arch = "x86_64")]
#[allow(clippy::too_many_arguments)]
fn batch_gemm_safe(
    a: &[f64],
    bt: &[f64],
    m: usize,
    k: usize,
    n: usize,
    p: u16,
    k_chunk_cap: usize,
    c: &mut [u16],
) {
    crate::entry_check::assert_shape("fp_medium_f64_gemm", "a", a.len(), m, k);
    crate::entry_check::assert_shape("fp_medium_f64_gemm", "bt", bt.len(), n, k);
    crate::entry_check::assert_shape("fp_medium_f64_gemm", "c", c.len(), m, n);
    // SAFETY: `detect` only returns this pointer when AVX2 and FMA3 are available
    // at runtime. The assertions above keep the shape products from wrapping
    // in the kernel's own length assertions.
    unsafe { crate::x86::fp_medium_f64::fp_medium_f64_gemm(a, bt, m, k, n, p, k_chunk_cap, c) }
}

#[cfg(target_arch = "x86_64")]
fn matvec_safe(rows: &[i32], x: &[f64], p: u32, out: &mut [u32]) {
    use crate::entry_check::{assert_planes, assert_shape};
    let m = out.len();
    let k = rows.len().checked_div(m).unwrap_or(0);
    assert_shape("exact_matvec", "rows", rows.len(), m, k);
    let planes = assert_planes("exact_matvec", "x", x.len(), 1, k, 1..=2);
    // SAFETY: `detect` only returns this pointer when AVX2 and FMA3 are
    // available at runtime, and the checks above give `rows.len() == m * k`
    // and `x.len() == planes * k`.
    unsafe { crate::x86::fp_medium_f64::exact_matvec(rows, x, k, planes, p, out) }
}

#[cfg(target_arch = "x86_64")]
fn matvec_transposed_safe(
    rows: &[i32],
    x: &[f64],
    w: &[f64],
    p: u32,
    out: &mut [u32],
    out_t: &mut [u32],
) {
    use crate::entry_check::{assert_planes, assert_shape};
    let (m, k) = (out.len(), out_t.len());
    assert_shape("exact_matvec", "rows", rows.len(), m, k);
    let x_planes = assert_planes("exact_matvec", "x", x.len(), 1, k, 1..=2);
    let w_planes = assert_planes("exact_matvec", "w", w.len(), 1, m, 1..=2);
    // SAFETY: `detect` only returns this pointer when AVX2 and FMA3 are
    // available at runtime, and the checks above give `rows.len() == m * k`,
    // `x.len() == x_planes * k` and `w.len() == w_planes * m`.
    unsafe {
        crate::x86::fp_medium_f64::exact_matvec_transposed(
            rows, x, x_planes, w, w_planes, p, out, out_t,
        )
    }
}

/// Register tiles for exact signed products on four-lane binary64 vectors.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ExactTile {
    /// Twelve accumulators, three B vectors, and one A broadcast.
    #[default]
    FourByTwelve = 0,
    /// One row and one B vector.
    OneByFour = 1,
}

impl ExactTile {
    /// Returns the number of output rows and columns per tile.
    pub const fn shape(self) -> (usize, usize) {
        match self {
            Self::FourByTwelve => (4, 12),
            Self::OneByFour => (1, 4),
        }
    }
}

/// No kernel of this host serves the [`ExactTile`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnsupportedExactTile(pub ExactTile);

impl std::fmt::Display for UnsupportedExactTile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (rows, cols) = self.0.shape();
        write!(f, "no kernel of this host serves the {rows}x{cols} tile")
    }
}

impl std::error::Error for UnsupportedExactTile {}

/// Detects the signed update C += A·B in resident four-by-twelve storage.
/// The caller bounds each integer sum within the binary64 significand.
/// The returned kernel panics for unequal depths or more than four C rows.
impl TryFrom<ExactTile> for fn(&[[f64; 4]], &[[f64; 12]], &mut [[f64; 12]]) {
    type Error = UnsupportedExactTile;

    fn try_from(tile: ExactTile) -> Result<Self, Self::Error> {
        #[cfg(target_arch = "x86_64")]
        if tile == ExactTile::FourByTwelve && detect().is_some() {
            return Ok(|a, b, c| {
                assert_eq!(a.len(), b.len());
                assert!(c.len() <= 4);
                // SAFETY: detection proves AVX2/FMA, and the typed slices and
                // checks above cover every packed load and live output row.
                unsafe { crate::x86::fp_medium_f64::panel_add(a, b, c) };
            });
        }
        Err(UnsupportedExactTile(tile))
    }
}

/// Largest positive s for which a length-k dot of signed integers of
/// magnitude at most 2^s is exact. After t FMAs, the absolute value of
/// every lane is at most t * 2^(2s), including when signs cancel. Integer
/// products and every partial sum through 2^53 inclusive are exact in
/// binary64. Padding adds zeros and the tile never sums across lanes.
/// Returns None for an empty dot or when no positive width fits.
pub fn max_exact_digit_width(k: usize) -> Option<u32> {
    let budget = (1u64 << f64::MANTISSA_DIGITS).checked_div(u64::try_from(k).ok()?)?;
    let width = budget.checked_ilog2()? / 2;
    (width > 0).then_some(width)
}

fn pack<T>(src: &[T], k: usize, lanes: usize, word: impl Fn(&T) -> i32) -> Vec<f64> {
    let stride = lanes * k;
    let mut packed = vec![0.; src.len().div_ceil(stride) * stride];
    for (panel, dst) in src.chunks(stride).zip(packed.chunks_exact_mut(stride)) {
        for (j, row) in panel.chunks_exact(k).enumerate() {
            for (step, x) in dst.chunks_exact_mut(lanes).zip(row) {
                step[j] = f64::from(word(x));
            }
        }
    }
    packed
}

impl FpMediumF64Fns {
    /// Selects a kernel for nonempty m × k and k × n operands. Returns None
    /// for unrepresentable extents, a zero panel group, or a width outside
    /// the exact region of [`max_exact_digit_width`].
    pub fn exact_gemm(
        &self,
        shape: [usize; 3],
        width: u32,
        tile: ExactTile,
        group: usize,
    ) -> Option<ExactGemm> {
        let [m, k, n] = shape;
        if m == 0 || n == 0 || group == 0 || !(1..=max_exact_digit_width(k)?).contains(&width) {
            return None;
        }
        let (mr, nr) = tile.shape();
        for (rows, lanes) in [(m, mr), (n, nr)] {
            let packed = rows.checked_next_multiple_of(lanes)?.checked_mul(k)?;
            std::alloc::Layout::array::<f64>(packed).ok()?;
        }
        std::alloc::Layout::array::<f64>(m.checked_mul(n)?).ok()?;
        Some(ExactGemm {
            shape,
            width,
            tile,
            group: group.min(n.div_ceil(nr)),
        })
    }
}

/// A single-threaded kernel for a bounded signed matrix product, from
/// [`FpMediumF64Fns::exact_gemm`].
#[derive(Clone, Copy, Debug)]
pub struct ExactGemm {
    shape: [usize; 3],
    width: u32,
    tile: ExactTile,
    group: usize,
}

impl ExactGemm {
    fn check_lengths(self, a: usize, bt: usize, out: usize) {
        let [m, k, n] = self.shape;
        assert_eq!(a, m * k, "exact_gemm: a shape");
        assert_eq!(bt, n * k, "exact_gemm: bt shape");
        assert_eq!(out, m * n, "exact_gemm: out shape");
    }

    /// The exponent of the inclusive input magnitude bound.
    pub fn digit_width(self) -> u32 {
        self.width
    }

    /// Writes the row-major signed product, projecting one integer form
    /// from each element of row-major A and transposed B. Each operand is
    /// packed once. Work is O(mkn) with O(k(m+n)) scratch.
    ///
    /// # Panics
    ///
    /// Panics for mismatched slice lengths or a form of magnitude above 2^s.
    pub fn product<T>(self, a: &[T], bt: &[T], form: impl Fn(&T) -> i32, out: &mut [f64]) {
        self.check_lengths(a.len(), bt.len(), out.len());
        let k = self.shape[1];
        let (mr, nr) = self.tile.shape();
        let project = |x: &T| {
            let value = form(x);
            assert!(
                value.unsigned_abs() <= 1 << self.width,
                "exact_gemm: digit magnitude"
            );
            value
        };
        let a = pack(a, k, mr, project);
        let bt = pack(bt, k, nr, project);
        #[cfg(target_arch = "x86_64")]
        // SAFETY: `detect` checked the ISA and `exact_gemm` the padded extents.
        // Each allocation holds all interleaved panels including the ragged
        // edges. The shape check bounds every live output store.
        unsafe {
            use crate::x86::fp_medium_f64::signed_product;
            match self.tile {
                ExactTile::FourByTwelve => {
                    signed_product::<4, 3>(&a, &bt, self.shape, self.group, out)
                }
                ExactTile::OneByFour => {
                    signed_product::<1, 1>(&a, &bt, self.shape, self.group, out)
                }
            }
        }
        #[cfg(not(target_arch = "x86_64"))]
        unreachable!(
            "exact GEMM requires AVX2 and FMA: {:?}",
            (a.len(), bt.len(), self.group)
        );
    }

    // |word| ≤ 2^31 and |digit| ≤ 2^15.
    const SPLIT_PRODUCT_BITS: u32 = i32::BITS - 1 + i16::BITS - 1;
    #[cfg(target_arch = "x86_64")]
    pub(crate) const SPLIT_DEPTH: usize = 1 << (f64::MANTISSA_DIGITS - Self::SPLIT_PRODUCT_BITS);

    /// Whether each signed base-2^16 digit channel fits in i64 (`k · 2^46 < 2^63`).
    pub fn supports_split_i32(self) -> bool {
        self.shape[1] <= (i64::MAX >> Self::SPLIT_PRODUCT_BITS) as usize
    }

    /// Multiplies projected i32 words in row-major A and transposed B. Calls
    /// `finish` on each exact signed dot and writes its result into row-major output.
    /// Both B digit passes require the same projection of each word.
    /// Packing uses O(k(m+n)) scratch and the product takes O(mkn) work.
    ///
    /// # Panics
    ///
    /// Panics for mismatched slice lengths or if [`Self::supports_split_i32`] is false.
    pub fn split_i32_product<T, U>(
        self,
        a: &[T],
        bt: &[T],
        word: impl Fn(&T) -> i32,
        finish: impl Fn(i128) -> U,
        out: &mut [U],
    ) {
        assert!(self.supports_split_i32(), "split i32 GEMM exceeds capacity");
        self.check_lengths(a.len(), bt.len(), out.len());
        let k = self.shape[1];
        let (mr, nr) = self.tile.shape();
        let left = pack(a, k, mr, &word);
        let low = pack(bt, k, nr, |x| i32::from(word(x) as i16));
        // Round before shifting so the high digit complements the signed low digit.
        let high = pack(bt, k, nr, |x| {
            ((i64::from(word(x)) + (1 << (i16::BITS - 1))) >> i16::BITS) as i32
        });
        let right = [low.as_slice(), high.as_slice()];
        #[cfg(target_arch = "x86_64")]
        // SAFETY: `detect` checks the ISA and `exact_gemm` the padded extents.
        // The capacity check bounds both signed sums; check_lengths bounds the stores.
        unsafe {
            use crate::x86::fp_medium_f64::split_product;
            match self.tile {
                ExactTile::FourByTwelve => {
                    split_product::<4, 3, _>(&left, right, self.shape, self.group, finish, out)
                }
                ExactTile::OneByFour => {
                    split_product::<1, 1, _>(&left, right, self.shape, self.group, finish, out)
                }
            }
        }
        #[cfg(not(target_arch = "x86_64"))]
        {
            let _ = (left, right, finish);
            unreachable!("split GEMM requires AVX2 and FMA");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_returns_some_only_when_avx2_fma_present() {
        let fns = detect();
        #[cfg(target_arch = "x86_64")]
        {
            use std::arch::is_x86_feature_detected;
            let expected = is_x86_feature_detected!("avx2") && is_x86_feature_detected!("fma");
            assert_eq!(fns.is_some(), expected);
        }
        #[cfg(not(target_arch = "x86_64"))]
        {
            assert!(fns.is_none());
        }
    }

    #[test]
    fn exact_width_at_every_representable_inner_boundary() {
        for s in 1..=f64::MANTISSA_DIGITS / 2 {
            let Some(k) = 1usize.checked_shl(f64::MANTISSA_DIGITS - 2 * s) else {
                continue;
            };
            assert_eq!(max_exact_digit_width(k - 1), Some(s));
            assert_eq!(max_exact_digit_width(k), Some(s));
            assert_eq!(max_exact_digit_width(k + 1), (s > 1).then_some(s - 1));
        }
    }

    fn exact_gemm(
        shape: [usize; 3],
        width: u32,
        tile: ExactTile,
        group: usize,
    ) -> Option<ExactGemm> {
        detect()?.exact_gemm(shape, width, tile, group)
    }

    #[test]
    fn signed_tile_is_exact_at_the_inclusive_bound() {
        for tile in [ExactTile::FourByTwelve, ExactTile::OneByFour] {
            let (mr, nr) = tile.shape();
            for k in [2047, 2048, 2049] {
                let shape = [mr + 1, k, 2 * nr + 1];
                let plan = exact_gemm(shape, 21, tile, 2);
                assert_eq!(plan.is_some(), detect().is_some() && k <= 2048);
                if let Some(plan) = plan {
                    let digit = 1 << 21;
                    let a = vec![digit; shape[0] * k];
                    let b: Vec<_> = (0..shape[2] * k)
                        .map(|x| {
                            if (x / k).is_multiple_of(2) {
                                digit
                            } else {
                                -digit
                            }
                        })
                        .collect();
                    let mut out = vec![f64::NAN; shape[0] * shape[2]];
                    plan.product(&a, &b, |&x| x, &mut out);
                    for row in out.chunks_exact(shape[2]) {
                        for (j, &dot) in row.iter().enumerate() {
                            let magnitude = (k as i64) << 42;
                            assert_eq!(
                                dot,
                                if j.is_multiple_of(2) {
                                    magnitude
                                } else {
                                    -magnitude
                                } as f64
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn resident_tile_continues_exact_signed_sums() {
        let add = crate::contract::require_detected(
            "avx2+fma",
            <fn(&[[f64; 4]], &[[f64; 12]], &mut [[f64; 12]])>::try_from(ExactTile::FourByTwelve)
                .ok(),
        );
        let factor = 65520_i64;
        let product = factor * factor;
        let depth = (((1_i64 << 53) - 1) - factor) / product;
        for rows in 0..=4 {
            let initial = factor - (depth - 2) * product;
            let mut c = [[initial as f64; 12]; 4];
            for _ in 0..2 {
                add(
                    &[[-(factor as f64); 4]],
                    &[[factor as f64; 12]],
                    &mut c[..rows],
                );
            }
            for (r, row) in c.iter().enumerate() {
                let expected = if r < rows {
                    initial - 2 * product
                } else {
                    initial
                };
                assert_eq!(*row, [expected as f64; 12]);
            }
        }
    }

    #[test]
    fn resident_tile_matches_scalar_for_full_and_ragged_rows() {
        let add = crate::contract::require_detected(
            "avx2+fma",
            <fn(&[[f64; 4]], &[[f64; 12]], &mut [[f64; 12]])>::try_from(ExactTile::FourByTwelve)
                .ok(),
        );
        let value = |seed: usize| (seed * 7919 % 131_071) as f64 - 65_535.;
        for depth in [0, 1, 3, 17] {
            let a: Vec<[f64; 4]> = (0..depth)
                .map(|t| std::array::from_fn(|r| value(t * 4 + r + 1)))
                .collect();
            let b: Vec<[f64; 12]> = (0..depth)
                .map(|t| std::array::from_fn(|j| value(1000 + t * 12 + j)))
                .collect();
            for rows in 0..=4 {
                let mut c: [[f64; 12]; 4] =
                    std::array::from_fn(|r| std::array::from_fn(|j| value(5000 + r * 12 + j)));
                let mut expected = c;
                for (r, row) in expected[..rows].iter_mut().enumerate() {
                    for (j, cell) in row.iter_mut().enumerate() {
                        *cell += (0..depth).map(|t| a[t][r] * b[t][j]).sum::<f64>();
                    }
                }
                add(&a, &b, &mut c[..rows]);
                assert_eq!(c, expected, "depth {depth}, rows {rows}");
            }
        }
    }

    #[test]
    fn split_tiles_match_integer_dots_at_chunk_and_panel_edges() {
        let words = [i32::MIN, i32::MAX, -32769, -32768, 32767, 32768, 0];
        for tile in [ExactTile::FourByTwelve, ExactTile::OneByFour] {
            let (mr, nr) = tile.shape();
            for k in [1, 63, 64, 65, 127, 128, 129, 256, 257] {
                let [m, n] = [mr + 1, 2 * nr + 1];
                let plan = crate::contract::require_detected(
                    "avx2+fma",
                    exact_gemm([m, k, n], 1, tile, 2),
                );
                let a: Vec<_> = (0..m * k).map(|i| words[i / k % words.len()]).collect();
                let b: Vec<_> = (0..n * k)
                    .map(|i| words[(i / k + i % k) % words.len()])
                    .collect();
                let mut out = vec![0i128; m * n];
                assert!(plan.supports_split_i32());
                plan.split_i32_product(&a, &b, |&x| x, |x| x, &mut out);
                for (i, row) in out.chunks_exact(n).enumerate() {
                    for (j, &dot) in row.iter().enumerate() {
                        assert_eq!(
                            dot,
                            (0..k)
                                .map(|t| i128::from(a[i * k + t]) * i128::from(b[j * k + t]))
                                .sum::<i128>()
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn signed_product_validates_bound_and_extents_before_stores() {
        let tile = ExactTile::FourByTwelve;
        for shape in [
            [0, 1, 1],
            [1, 0, 1],
            [1, 1, 0],
            [usize::MAX, 2, 1],
            [1, 2, usize::MAX],
            [1, 1, isize::MAX as usize / size_of::<f64>()],
            [isize::MAX as usize / size_of::<f64>(), 1, 1],
            [1 << (usize::BITS / 2 - 1), 1, 1 << (usize::BITS / 2 - 1)],
        ] {
            assert!(exact_gemm(shape, 21, tile, 1).is_none());
        }
        assert!(exact_gemm([1; 3], 32, tile, 1).is_none());
        let plan = crate::contract::require_detected("avx2+fma", exact_gemm([1; 3], 2, tile, 1));
        assert!(!exact_gemm([1, 1 << 17, 1], 1, tile, 1)
            .unwrap()
            .supports_split_i32());
        for (a, bt) in [
            (&[1][..], &[5][..]),
            (&[][..], &[0][..]),
            (&[i32::MIN][..], &[0][..]),
        ] {
            let mut out = [31.];
            assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                plan.product(a, bt, |&x| x, &mut out);
            }))
            .is_err());
            assert_eq!(out, [31.]);
        }
    }

    fn scalar_gemm(a: &[u16], bt: &[u16], m: usize, k: usize, n: usize, p: u16) -> Vec<u16> {
        let mut out = vec![0u16; m * n];
        for i in 0..m {
            for j in 0..n {
                let mut acc: u64 = 0;
                for t in 0..k {
                    acc += a[i * k + t] as u64 * bt[j * k + t] as u64;
                }
                out[i * n + j] = (acc % p as u64) as u16;
            }
        }
        out
    }

    fn u16_to_f64(xs: &[u16]) -> Vec<f64> {
        xs.iter().map(|&x| x as f64).collect()
    }

    #[test]
    fn safe_wrapper_matches_scalar_gemm() {
        let fns = crate::contract::require_detected("fp_medium_f64::detect()", detect());
        for &p in &[257u16, 1031, 4099, 32771, 65521] {
            for &(m, k, n) in &[
                (1usize, 1usize, 1usize),
                (1, 4, 4),
                (3, 5, 7),
                (4, 64, 12),
                (8, 64, 32),
                (16, 134, 16),
                (16, 134, 24),
                (4, 65, 25),
            ] {
                let a: Vec<u16> = (0..(m * k) as u32)
                    .map(|i| ((i * 17 + 1) % p as u32) as u16)
                    .collect();
                let bt: Vec<u16> = (0..(n * k) as u32)
                    .map(|i| ((i * 23 + 5) % p as u32) as u16)
                    .collect();
                let a_f = u16_to_f64(&a);
                let bt_f = u16_to_f64(&bt);
                let mut got = vec![0u16; m * n];
                (fns.batch_gemm_fn)(&a_f, &bt_f, m, k, n, p, K_CHUNK_CAP, &mut got);
                let expected = scalar_gemm(&a, &bt, m, k, n, p);
                assert_eq!(got, expected, "p={p} m={m} k={k} n={n}");
            }
        }
    }

    /// Moduli at the ends of the one-plane range (`< 2^26`) and the two
    /// grid primes of the two-plane range. Lanes reduce every seven steps at
    /// `2^26 - 5` (one plane), 255 at `2^31 - 1` and 127 at `2^32 - 5` (two
    /// planes, four columns a step), inside the tested depths.
    const MATVEC_MODULI: [u32; 6] = [
        3,
        65_537,
        1_000_003,
        67_108_859,
        2_147_483_647,
        4_294_967_291,
    ];

    /// Splits `x` into signed 16-bit digits `x0 + 2^16 x1`, `|xj| ≤ 2^15`.
    fn digits(x: i64) -> (i64, i64) {
        let low = (x + (1 << 15)).rem_euclid(1 << 16) - (1 << 15);
        (low, (x - low) >> 16)
    }

    /// `values` as `planes` kernel planes: themselves, or their digits.
    fn planes_of(values: &[i64], planes: usize) -> Vec<f64> {
        if planes == 1 {
            return values.iter().map(|&v| v as f64).collect();
        }
        let split: Vec<_> = values.iter().map(|&v| digits(v)).collect();
        let low = split.iter().map(|d| d.0 as f64);
        low.chain(split.iter().map(|d| d.1 as f64)).collect()
    }

    /// Runs `matvec_fn` (where `k` reads back from `rows`) and
    /// `matvec_transposed_fn` against the integer products `A x` and `Aᵀ w`.
    fn check_products(
        fns: &FpMediumF64Fns,
        p: u32,
        planes: usize,
        (rows, x, w): (&[i32], &[i64], &[i64]),
        label: &str,
    ) {
        let (m, k) = (w.len(), x.len());
        let modulo = |total: i128| total.rem_euclid(i128::from(p)) as u32;
        let expected: Vec<u32> = (0..m)
            .map(|i| {
                modulo(
                    (0..k)
                        .map(|t| i128::from(rows[i * k + t]) * i128::from(x[t]))
                        .sum(),
                )
            })
            .collect();
        let expected_t: Vec<u32> = (0..k)
            .map(|t| {
                modulo(
                    (0..m)
                        .map(|i| i128::from(rows[i * k + t]) * i128::from(w[i]))
                        .sum(),
                )
            })
            .collect();
        let (x_f, w_f) = (planes_of(x, planes), planes_of(w, planes));
        if m > 0 || k == 0 {
            let mut got = vec![p; m];
            (fns.matvec_fn)(rows, &x_f, p, &mut got);
            assert_eq!(got, expected, "matvec {label}");
        }
        let (mut got, mut got_t) = (vec![p; m], vec![p; k]);
        (fns.matvec_transposed_fn)(rows, &x_f, &w_f, p, &mut got, &mut got_t);
        assert_eq!(got, expected, "fused A·x {label}");
        assert_eq!(got_t, expected_t, "fused Aᵀ·w {label}");
    }

    #[test]
    fn matvec_matches_integer_reference_across_reduction_depths() {
        let fns = crate::contract::require_detected("fp_medium_f64::detect()", detect());
        let digit = 1i64 << 15;
        for p in MATVEC_MODULI {
            let h = i64::from(p - 1) / 2;
            let random = |i: usize| {
                (((i as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 25) % u64::from(p)) as i64 - h
            };
            for planes in [1, 2].into_iter().filter(|&d| d == 2 || p < 1 << 26) {
                // (row entry, vector value) at index i for each fill.
                // Two-plane "extreme" puts both digits at -2^15.
                let fill = |name: &str, i: usize| match name {
                    "extreme" if planes == 2 => (-h, -digit - (digit << 16)),
                    "extreme" => (-h, -h),
                    "alternating" => (if i.is_multiple_of(2) { h } else { -h }, h),
                    _ => (random(i), random(i ^ 0x55)),
                };
                // Column depths cross the `x` reductions; row depths cross
                // the `Aᵀ` reductions (7 rows at 2^26 - 5, 255 and 127 with
                // two planes at 2^31 - 1 and 2^32 - 5).
                let wide = [0, 1, 3, 4, 5, 9].into_iter().flat_map(|m| {
                    [
                        0, 1, 7, 8, 9, 55, 56, 57, 63, 64, 65, 113, 121, 511, 512, 513, 1020, 1024,
                        1025,
                    ]
                    .map(|k| (m, k))
                });
                let tall = [127, 128, 129, 255, 256, 257]
                    .into_iter()
                    .flat_map(|m| [1, 4, 5, 65].map(|k| (m, k)));
                for (m, k) in wide.chain(tall) {
                    for name in ["extreme", "alternating", "random"] {
                        let rows: Vec<i32> = (0..m * k).map(|i| fill(name, i).0 as i32).collect();
                        let x: Vec<i64> = (0..k).map(|i| fill(name, i).1).collect();
                        let w: Vec<i64> = (0..m).map(|i| fill(name, i ^ 0x33).1).collect();
                        check_products(
                            &fns,
                            p,
                            planes,
                            (&rows, &x, &w),
                            &format!("{name} planes={planes} p={p} m={m} k={k}"),
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn matvec_transposed_rejects_another_w_length() {
        let fns = crate::contract::require_detected("fp_medium_f64::detect()", detect());
        let payload = std::panic::catch_unwind(|| {
            (fns.matvec_transposed_fn)(&[1, 1], &[1.0], &[1.0; 3], 7, &mut [0, 0], &mut [0])
        })
        .expect_err("rejected shape");
        assert_eq!(
            payload.downcast_ref::<String>().map(String::as_str),
            Some("exact_matvec: w shape")
        );
    }

    #[test]
    fn matvec_rejects_an_even_modulus_and_one_plane_from_2_26() {
        let fns = crate::contract::require_detected("fp_medium_f64::detect()", detect());
        for p in [1, 2, 1 << 26, (1 << 26) + 1] {
            let result = std::panic::catch_unwind(|| (fns.matvec_fn)(&[1], &[1.0], p, &mut [0]));
            assert!(result.is_err(), "p={p}");
        }
        let mut out = [0];
        (fns.matvec_fn)(&[1], &[1.0, 0.0], (1 << 26) + 1, &mut out);
        assert_eq!(out, [1]);
        let message = |rows: &[i32], x: &[f64], out: &mut [u32]| {
            let payload = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                (fns.matvec_fn)(rows, x, 7, out)
            }))
            .expect_err("rejected shape");
            payload
                .downcast_ref::<String>()
                .cloned()
                .unwrap_or_default()
        };
        // k = 2: lengths 2 and 4 are one and two planes; 1, 3 and 6 are not.
        for len in [1, 3, 6] {
            assert_eq!(
                message(&[1, 1], &vec![1.0; len], &mut [0]),
                "exact_matvec: x shape"
            );
        }
        assert_eq!(
            message(&[1, 1, 1], &[1.0], &mut [0, 0]),
            "exact_matvec: rows shape"
        );
        assert_eq!(message(&[], &[1.0], &mut []), "exact_matvec: x shape");
    }

    #[test]
    fn safe_wrapper_handles_zero_dims() {
        let fns = crate::contract::require_detected("fp_medium_f64::detect()", detect());
        let a: Vec<f64> = vec![];
        let bt: Vec<f64> = vec![];
        let mut out: Vec<u16> = vec![];
        (fns.batch_gemm_fn)(&a, &bt, 0, 0, 0, 65521, K_CHUNK_CAP, &mut out);
        assert!(out.is_empty());
    }
}

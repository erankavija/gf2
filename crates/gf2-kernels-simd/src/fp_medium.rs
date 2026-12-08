//! SIMD batch kernels for medium primes `Fp<P>` with `P < 2^16`. Canonical
//! residues occupy one 16-bit lane; the kernels accept any odd prime in
//! `(251, 65535]`. [`detect`] returns safe function-pointer wrappers in
//! [`MediumPrimeFns`], or `None` without AVX2.

/// Computes the Barrett magic constant `m = floor(2^32 / p)` that
/// [`MediumPrimeBatchMulFn`] takes, for a medium prime `p ∈ (1, 2^16)`.
#[inline]
pub const fn barrett_m32(p: u16) -> u32 {
    ((1u64 << 32) / p as u64) as u32
}

/// Lane-wise batch multiply for medium-prime `Fp<P>`.
///
/// Computes `out[i] = (a[i] * b[i]) mod p` for all `i`. Inputs must be
/// canonical (`< p`); the caller supplies `barrett_m = floor(2^32 / p)`
/// ([`barrett_m32`]).
pub type MediumPrimeBatchMulFn = fn(&[u16], &[u16], u16, u32, &mut [u16]);

/// Lane-wise batch addition for medium-prime `Fp<P>`.
pub type MediumPrimeBatchAddFn = fn(&[u16], &[u16], u16, &mut [u16]);

/// Lane-wise batch subtraction for medium-prime `Fp<P>`.
pub type MediumPrimeBatchSubFn = fn(&[u16], &[u16], u16, &mut [u16]);

/// Batch dot product for medium-prime `Fp<P>`, returning the canonical
/// reduced sum.
pub type MediumPrimeBatchDotFn = fn(&[u16], &[u16], u16) -> u32;

/// Computes the dot of `x` with each contiguous row in `rows`, reduced modulo
/// the odd prime `p` in `(251, 65535]`. All input residues must be below `p`.
///
/// # Panics
///
/// Panics unless `rows.len() == out.len() * x.len()` without overflow.
pub type MediumPrimeRowPanelFn = fn(x: &[u16], rows: &[u16], p: u16, out: &mut [u16]);

/// Number of matrix rows that share each input vector in a full panel.
pub const MEDIUM_ROW_PANEL_ROWS: usize = 4;

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn row_panel_safe(x: &[u16], rows: &[u16], p: u16, out: &mut [u16]) {
    // SAFETY: detect_x86 publishes the wrapper only on AVX2 hosts.
    unsafe { crate::x86::fp_medium::fp_medium_row_panel(x, rows, p, out) }
}

/// Sparse-times-dense row kernel without the column check, the kernel
/// [`MediumPrimeSpmmFn`] sweeps.
///
/// Invoked as `f(a_vals, a_cols, b, b_stride, n, p, out)`: writes
/// `out[j] = (∑_h a_vals[h] * b[a_cols[h] * b_stride + j]) mod p` for
/// `j ∈ [0, n)`.
///
/// # Safety
///
/// Every `a_cols[h] * b_stride + n` is at most `b.len()`, without overflow.
///
/// # Panics
///
/// Panics if `a_vals.len() != a_cols.len()` or `out.len() != n`.
pub type MediumPrimeSpmmRowUncheckedFn =
    unsafe fn(&[u16], &[usize], &[u16], usize, usize, u16, &mut [u16]);

/// Sparse-times-dense product for medium-prime `Fp<P>` with `P ∈ (251, 65535]`.
///
/// Invoked as `f(a_row_ptr, a_cols, a_vals, b, n, p, out)`. The left operand
/// is in CSR form: row `r` owns `a_row_ptr[r]..a_row_ptr[r + 1]` of `a_cols`
/// and `a_vals`, and `a_row_ptr` has one entry more than there are rows. `b`
/// is a row-major dense u16 matrix with rows of `n` cells and `out` the
/// row-major product, `n` cells per sparse row. Writes
/// `out[r * n + j] = (∑_h a_vals[h] * b[a_cols[h] * n + j]) mod p` over the
/// non-zeros `h` of row `r`. Values are canonical u16 lanes.
///
/// # Panics
///
/// Panics unless `out.len()` is the row count times `n`,
/// `a_vals.len() == a_cols.len()`, every `a_cols[h]` names a whole row of
/// `b`, and each row range lies inside `a_cols`. The column indices are
/// checked once per call, ahead of the row loop.
pub type MediumPrimeSpmmFn = fn(&[usize], &[usize], &[u16], &[u16], usize, u16, &mut [u16]);

/// Whole-GEMM panel kernel for medium-prime `Fp<P>` with `P ∈ (251,
/// 65535]`. Computes `c[i*n + j] = (∑_t a[i*k + t] * bt[j*k + t]) mod p`
/// for every `(i, j) ∈ [0, m) × [0, n)`. Inputs are canonical u16
/// residues. The transpose `bt` is `n × k` row-major. The packed operand
/// panels live in the last argument, whose contents on entry are ignored;
/// a buffer kept across calls spares their allocation.
///
/// # Panics
///
/// Panics unless `a.len() == m * k`, `bt.len() == n * k` and
/// `c.len() == m * n`.
pub type MediumPrimeGemmPanelFn =
    fn(&[u16], &[u16], usize, usize, usize, u16, &mut [u16], &mut Vec<u16>);

/// Bundle of AVX2 batch operations for medium-prime `Fp<P>`.
///
/// Populated at runtime by [`detect`] when AVX2 is available.
#[derive(Copy, Clone)]
pub struct MediumPrimeFns {
    /// Lane-wise batch multiply.
    pub batch_mul_fn: MediumPrimeBatchMulFn,
    /// Lane-wise batch addition.
    pub batch_add_fn: MediumPrimeBatchAddFn,
    /// Lane-wise batch subtraction.
    pub batch_sub_fn: MediumPrimeBatchSubFn,
    /// Batch dot product reduced to a canonical scalar.
    pub batch_dot_fn: MediumPrimeBatchDotFn,
    /// Packed matrix-vector product across contiguous rows.
    pub row_panel_fn: MediumPrimeRowPanelFn,
    /// Sparse-times-dense product, column indices checked once per call.
    pub spmm_fn: MediumPrimeSpmmFn,
    /// The row kernel of `spmm_fn`, column indices unchecked.
    pub spmm_row_unchecked_fn: MediumPrimeSpmmRowUncheckedFn,
    /// Whole-GEMM panel kernel.
    pub gemm_panel_fn: MediumPrimeGemmPanelFn,
}

/// Detect and return the best available medium-prime SIMD bundle.
///
/// Returns `None` on non-x86 targets, or when the runtime CPU lacks
/// AVX2. Callers must then fall back to scalar arithmetic.
pub fn detect() -> Option<MediumPrimeFns> {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        return detect_x86();
    }
    #[allow(unreachable_code)]
    None
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn detect_x86() -> Option<MediumPrimeFns> {
    use std::arch::is_x86_feature_detected;
    if is_x86_feature_detected!("avx2") {
        Some(MediumPrimeFns {
            batch_mul_fn: batch_mul_safe,
            batch_add_fn: batch_add_safe,
            batch_sub_fn: batch_sub_safe,
            batch_dot_fn: batch_dot_safe,
            row_panel_fn: row_panel_safe,
            spmm_fn: spmm_safe,
            spmm_row_unchecked_fn: spmm_row_unchecked,
            gemm_panel_fn: gemm_panel_safe,
        })
    } else {
        None
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn batch_mul_safe(a: &[u16], b: &[u16], p: u16, barrett_m: u32, out: &mut [u16]) {
    // SAFETY: `detect_x86` only returns these pointers when AVX2 is available.
    unsafe { crate::x86::fp_medium::fp_medium_batch_mul(a, b, p, barrett_m, out) }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn batch_add_safe(a: &[u16], b: &[u16], p: u16, out: &mut [u16]) {
    // SAFETY: `detect_x86` only returns these pointers when AVX2 is available.
    unsafe { crate::x86::fp_medium::fp_medium_batch_add(a, b, p, out) }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn batch_sub_safe(a: &[u16], b: &[u16], p: u16, out: &mut [u16]) {
    // SAFETY: `detect_x86` only returns these pointers when AVX2 is available.
    unsafe { crate::x86::fp_medium::fp_medium_batch_sub(a, b, p, out) }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn batch_dot_safe(a: &[u16], b: &[u16], p: u16) -> u32 {
    // SAFETY: `detect_x86` only returns these pointers when AVX2 is available.
    unsafe { crate::x86::fp_medium::fp_medium_batch_dot(a, b, p) }
}

/// Detects the batch-dot kernel with a chunk cap for conformance tests.
///
/// Returns `None` without AVX2.
#[cfg(feature = "test-support")]
pub fn detect_batch_dot_with_chunk() -> Option<MediumPrimeBatchDotWithChunkFn> {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if detect_x86().is_some() {
        return Some(batch_dot_chunked);
    }
    None
}

/// As [`MediumPrimeBatchDotFn`], with a cap in `1..=floor(u64::MAX / (p-1)²)`.
///
/// Panics if the lengths differ or the cap is zero.
#[cfg(feature = "test-support")]
pub type MediumPrimeBatchDotWithChunkFn = fn(&[u16], &[u16], u16, usize) -> u32;

#[cfg(all(
    feature = "test-support",
    any(target_arch = "x86", target_arch = "x86_64")
))]
fn batch_dot_chunked(a: &[u16], b: &[u16], p: u16, cap: usize) -> u32 {
    assert!(cap > 0, "fp_medium_batch_dot: chunk cap must be positive");
    // SAFETY: detection requires AVX2, and the caller supplies the cap and residues.
    unsafe { crate::x86::fp_medium::fp_medium_batch_dot_chunked(a, b, p, cap) }
}

/// # Safety
///
/// As [`MediumPrimeSpmmRowUncheckedFn`]; `detect_x86` publishes this pointer only when AVX2 is
/// available.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
unsafe fn spmm_row_unchecked(
    a_vals: &[u16],
    a_cols: &[usize],
    b: &[u16],
    b_stride: usize,
    n: usize,
    p: u16,
    out: &mut [u16],
) {
    // SAFETY: AVX2 is available, and the caller upholds the column bound.
    unsafe { crate::x86::fp_medium::fp_medium_spmm_row(a_vals, a_cols, b, b_stride, n, p, out) }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn spmm_safe(
    a_row_ptr: &[usize],
    a_cols: &[usize],
    a_vals: &[u16],
    b: &[u16],
    n: usize,
    p: u16,
    out: &mut [u16],
) {
    let rows = a_row_ptr.len().saturating_sub(1);
    crate::entry_check::assert_shape("fp_medium_spmm", "out", out.len(), rows, n);
    assert!(
        a_vals.len() == a_cols.len(),
        "fp_medium_spmm: a_vals/a_cols length mismatch"
    );
    crate::entry_check::assert_spmm_columns("fp_medium_spmm", a_cols, b.len(), n);
    if n == 0 {
        return;
    }
    for (r, out_row) in out.chunks_exact_mut(n).enumerate() {
        let row = a_row_ptr[r]..a_row_ptr[r + 1];
        // SAFETY: `detect_x86` only returns this pointer when AVX2 is
        // available. The assertion above bounds every index of `a_cols`, so
        // every index of this row; the two row slices share one range and
        // `out_row` is `n` cells.
        unsafe { spmm_row_unchecked(&a_vals[row.clone()], &a_cols[row], b, n, n, p, out_row) }
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[allow(clippy::too_many_arguments)]
fn gemm_panel_safe(
    a: &[u16],
    bt: &[u16],
    m: usize,
    k: usize,
    n: usize,
    p: u16,
    c: &mut [u16],
    pack: &mut Vec<u16>,
) {
    // SAFETY: detection requires AVX2, and the leaf checks the shapes.
    unsafe { crate::x86::fp_medium::fp_medium_gemm_panel(a, bt, m, k, n, p, c, pack) }
}

/// Detects the panel GEMM kernel with a chunk cap for conformance tests.
///
/// Returns `None` without AVX2.
#[cfg(feature = "test-support")]
pub fn detect_gemm_panel_with_chunk() -> Option<MediumPrimeGemmPanelWithChunkFn> {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if detect_x86().is_some() {
        return Some(gemm_panel_chunked);
    }
    None
}

/// As [`MediumPrimeGemmPanelFn`], with a cap before the output slice.
///
/// The cap is in `1..=floor(u64::MAX / (p-1)²)`. A zero cap panics for a
/// nonempty product.
#[cfg(feature = "test-support")]
pub type MediumPrimeGemmPanelWithChunkFn =
    fn(&[u16], &[u16], usize, usize, usize, u16, usize, &mut [u16], &mut Vec<u16>);

#[cfg(all(
    feature = "test-support",
    any(target_arch = "x86", target_arch = "x86_64")
))]
#[allow(clippy::too_many_arguments)]
fn gemm_panel_chunked(
    a: &[u16],
    bt: &[u16],
    m: usize,
    k: usize,
    n: usize,
    p: u16,
    cap: usize,
    c: &mut [u16],
    pack: &mut Vec<u16>,
) {
    // SAFETY: detection requires AVX2, the leaf checks the shapes, and the
    // caller supplies the cap and residues.
    unsafe { crate::x86::fp_medium::fp_medium_gemm_panel_chunked(a, bt, m, k, n, p, cap, c, pack) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batch_field_properties() {
        let f = crate::contract::require_detected("fp_medium::detect()", detect());
        for p in [257, 32_749, 65_521] {
            crate::prime_batch_tests::check_field(
                u64::from(p),
                1,
                16,
                &|a, b, out| (f.batch_add_fn)(a, b, p, out),
                &|a, b, out| (f.batch_sub_fn)(a, b, p, out),
                &|a, b, out| (f.batch_mul_fn)(a, b, p, barrett_m32(p), out),
            );
        }
    }

    #[test]
    fn detect_returns_some_on_avx2() {
        let fns = detect();
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        {
            use std::arch::is_x86_feature_detected;
            if is_x86_feature_detected!("avx2") {
                assert!(fns.is_some());
            }
        }
        #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
        {
            let _ = fns;
        }
    }

    #[test]
    fn row_panel_drains_before_a_u32_lane_overflows() {
        let panel = crate::contract::require_detected("fp_medium::detect()", detect()).row_panel_fn;
        let data = vec![256; 5 * 524_289];
        for len in [524_287, 524_288, 524_289] {
            let row = &data[..len];
            let expected = (len % 257) as u16;
            let mut out = [0; 5];
            panel(row, &data[..5 * len], 257, &mut out);
            assert_eq!(out, [expected; 5]);
        }
    }

    #[test]
    fn safe_wrapper_matches_scalar_batch_dot() {
        let fns = crate::contract::require_detected("fp_medium::detect()", detect());
        let p = 65521u16;
        for &len in &[0usize, 1, 7, 15, 16, 17, 100, 1024] {
            let a: Vec<u16> = (0..len)
                .map(|i| ((i as u32 * 17) % p as u32) as u16)
                .collect();
            let b: Vec<u16> = (0..len)
                .map(|i| ((i as u32 * 23 + 5) % p as u32) as u16)
                .collect();
            let got = (fns.batch_dot_fn)(&a, &b, p);
            let mut expected: u64 = 0;
            for i in 0..len {
                expected += (a[i] as u64) * (b[i] as u64);
            }
            assert_eq!(got as u64, expected % p as u64, "len={len}");
        }
    }
}

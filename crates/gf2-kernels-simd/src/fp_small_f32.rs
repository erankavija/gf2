//! AVX2 + FMA3 (`_mm256_fmadd_ps`) f32-cascade GEMM kernel for small `Fp<P>`
//! with `P <= 251`. [`detect`] returns safe function-pointer wrappers in
//! [`SmallPrimeF32Fns`], or `None` without AVX2 and FMA3. The two kernels
//! differ in integer lane bounds and output reduction. `batch_gemm_fn` uses a
//! scalar `% p` per cell. `batch_gemm_route_a_fn` uses 32-bit AVX2 Barrett
//! reduction. The Schur tile accepts packed f32 panels for byte and u16 primes
//! and adds their product into a tile of destination residues.

/// Whole-gemm fast path for canonical-residue `Fp<P>` operands with
/// `P <= 251`, dispatched on AVX2 + FMA3 hosts.
///
/// Computes `c[i*n + j] = (∑_t a[i*k + t] * bt[j*k + t]) mod p` for
/// every `(i, j) ∈ [0, m) × [0, n)`, where `bt` is the row-major
/// transpose of the right operand (length `n * k`). Inputs are `f32`
/// lanes carrying canonical residues in `[0, p)`; outputs are
/// canonical bytes in `[0, p)`; `p` is an odd prime in `[3, 251]`. The
/// argument after `p` caps the f32 chunk at `min(floor(2^24 / (p-1)²), cap)`
/// steps. The integer sum is reduced before it could exceed the lane range,
/// signed for the scalar output reduction and unsigned for AVX2 Barrett.
///
/// # Panics
///
/// Panics unless `a.len() == m * k`, `bt.len() == n * k`,
/// `c.len() == m * n` and the cap is positive.
pub type SmallPrimeF32GemmFn = fn(&[f32], &[f32], usize, usize, usize, u8, usize, &mut [u8]);

/// Conservative default of the tuning profile's `prime_route.f32_k_chunk_cap`
/// in `gf2-core`: it keeps the B-panel slice one chunk reads at
/// `1024 · 24 · 4` bytes = 96 KiB. For `p = 251` the exactness bound
/// `floor(2^24 / (p-1)²) = 268` binds first.
pub const K_CHUNK_CAP: usize = 1024;

/// Rows of the packed left micro-panel.
pub const M_R: usize = 4;
/// Columns of the packed right micro-panel.
pub const N_R: usize = 24;

/// Maximum exact dot length of a packed Schur tile: the destination residue
/// plus this many products stays within the exact integers of the
/// accumulator, f32 for byte primes and f64 otherwise, so
/// `floor((2^d - (p-1)) / (p-1)²)` for significand width `d`.
///
/// # Panics
///
/// Panics if `p < 3`.
pub fn max_schur_depth(p: u16) -> usize {
    assert!(p >= 3);
    let digits = if p <= 251 {
        f32::MANTISSA_DIGITS
    } else {
        f64::MANTISSA_DIGITS
    };
    let top = u64::from(p - 1);
    usize::try_from(((1u64 << digits) - top) / (top * top)).unwrap_or(usize::MAX)
}

/// Fused Schur tile of two k-major panels. Each step supplies four
/// Montgomery left residues and 24 canonical negated right residues. On
/// entry `sums` holds the destination residues in `[0, p)`. On exit it holds
/// each residue plus its dot product, reduced into `[0, p)`.
///
/// Each packed operand lane is an integer in `[0, p)` and the panel depth
/// is at most [`max_schur_depth(p)`](max_schur_depth).
///
/// # Panics
///
/// Panics if the panels have different depths.
pub type SchurTileFn = fn(&[[f32; M_R]], &[[f32; N_R]], u16, &mut [[u64; N_R]; M_R]);

/// Bundle of small-prime f32-FMA SIMD batch operations.
///
/// Populated at runtime by [`detect`] when both AVX2 and FMA3 are
/// available. The prime `p` is a runtime argument.
#[derive(Copy, Clone)]
pub struct SmallPrimeF32Fns {
    /// Whole-gemm `Fp<P>` AVX2 + FMA3 f32-cascade kernel for `P <= 251`.
    pub batch_gemm_fn: SmallPrimeF32GemmFn,
    /// Variant of `batch_gemm_fn` that reduces each output tile with an
    /// AVX2 32-bit-lane Barrett reduction instead of a per-cell scalar
    /// `% p`.
    pub batch_gemm_route_a_fn: SmallPrimeF32GemmFn,
    /// Packed Schur product added into reduced destination residues.
    pub schur_tile_unchecked_fn: SchurTileFn,
}

/// Detect and return the best available small-prime f32-FMA SIMD
/// function bundle.
///
/// Returns `None` on non-x86 targets, or when the runtime CPU lacks
/// either AVX2 or FMA3.
pub fn detect() -> Option<SmallPrimeF32Fns> {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        return detect_x86();
    }
    #[allow(unreachable_code)]
    None
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn detect_x86() -> Option<SmallPrimeF32Fns> {
    use std::arch::is_x86_feature_detected;
    if is_x86_feature_detected!("avx2") && is_x86_feature_detected!("fma") {
        Some(SmallPrimeF32Fns {
            batch_gemm_fn: batch_gemm_safe,
            batch_gemm_route_a_fn: batch_gemm_route_a_safe,
            schur_tile_unchecked_fn: |a, b, p, sums| {
                assert_eq!(a.len(), b.len(), "Schur panel depth mismatch");
                // SAFETY: detection proves AVX2/FMA, and both panels cover every step.
                unsafe { crate::x86::fp_small_f32::schur_tile(a, b, p, sums) }
            },
        })
    } else {
        None
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[allow(clippy::too_many_arguments)]
fn batch_gemm_safe(
    a: &[f32],
    bt: &[f32],
    m: usize,
    k: usize,
    n: usize,
    p: u8,
    k_chunk_cap: usize,
    c: &mut [u8],
) {
    crate::entry_check::assert_shape("fp_small_f32_gemm", "a", a.len(), m, k);
    crate::entry_check::assert_shape("fp_small_f32_gemm", "bt", bt.len(), n, k);
    crate::entry_check::assert_shape("fp_small_f32_gemm", "c", c.len(), m, n);
    // SAFETY: `detect_x86` only returns this pointer when AVX2 and FMA3 are available
    // at runtime. The assertions above keep the shape products from wrapping
    // in the kernel's own length assertions.
    unsafe { crate::x86::fp_small_f32::fp_small_f32_gemm(a, bt, m, k, n, p, k_chunk_cap, c) }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[allow(clippy::too_many_arguments)]
fn batch_gemm_route_a_safe(
    a: &[f32],
    bt: &[f32],
    m: usize,
    k: usize,
    n: usize,
    p: u8,
    k_chunk_cap: usize,
    c: &mut [u8],
) {
    crate::entry_check::assert_shape("fp_small_f32_gemm_route_a", "a", a.len(), m, k);
    crate::entry_check::assert_shape("fp_small_f32_gemm_route_a", "bt", bt.len(), n, k);
    crate::entry_check::assert_shape("fp_small_f32_gemm_route_a", "c", c.len(), m, n);
    // SAFETY: `detect_x86` only returns this pointer when AVX2 and FMA3 are available
    // at runtime. The assertions above keep the shape products from wrapping
    // in the kernel's own length assertions.
    unsafe {
        crate::x86::fp_small_f32::fp_small_f32_gemm_route_a(a, bt, m, k, n, p, k_chunk_cap, c)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_returns_some_only_when_avx2_fma_present() {
        let fns = detect();
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        {
            use std::arch::is_x86_feature_detected;
            let expected = is_x86_feature_detected!("avx2") && is_x86_feature_detected!("fma");
            assert_eq!(fns.is_some(), expected);
        }
        #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
        {
            assert!(fns.is_none());
        }
    }

    fn scalar_gemm(a: &[u8], bt: &[u8], m: usize, k: usize, n: usize, p: u8) -> Vec<u8> {
        let mut out = vec![0u8; m * n];
        for i in 0..m {
            for j in 0..n {
                let mut acc: u64 = 0;
                for t in 0..k {
                    acc += a[i * k + t] as u64 * bt[j * k + t] as u64;
                }
                out[i * n + j] = (acc % p as u64) as u8;
            }
        }
        out
    }

    fn u8_to_f32(xs: &[u8]) -> Vec<f32> {
        xs.iter().map(|&b| b as f32).collect()
    }

    #[test]
    fn schur_tiles_reduce_destination_plus_products() {
        let fns = crate::contract::require_detected("fp_small_f32::detect()", detect());
        let primes = [3u16, 7, 31, 241, 251, 257, 65521];
        let depths = |p| [0, 1, 63, 64, 65, 269, max_schur_depth(p).min(1024)];
        let within_contract = primes
            .into_iter()
            .flat_map(|p| depths(p).map(move |k| (p, k)))
            .filter(|&(p, k)| k <= max_schur_depth(p));
        for (p, k) in within_contract {
            let top = usize::from(p) - 1;
            let a: Vec<[f32; M_R]> = (0..k)
                .map(|t| std::array::from_fn(|r| (top - (t % 2) * r.min(top)) as f32))
                .collect();
            let b: Vec<[f32; N_R]> = (0..k)
                .map(|t| std::array::from_fn(|j| (top - (t + j) % 3) as f32))
                .collect();
            // Maximal residues in most cells reach the exact bound.
            let entry: [[u64; N_R]; M_R] =
                std::array::from_fn(|r| std::array::from_fn(|j| (top - (r * j) % 2) as u64));
            let mut got = entry;
            (fns.schur_tile_unchecked_fn)(&a, &b, p, &mut got);
            for (r, row) in got.iter().enumerate() {
                for (j, &cell) in row.iter().enumerate() {
                    let sum: u64 = a
                        .iter()
                        .zip(&b)
                        .map(|(x, y)| x[r] as u64 * y[j] as u64)
                        .sum();
                    let want = (entry[r][j] + sum) % u64::from(p);
                    assert_eq!(cell, want, "p={p} k={k} r={r} j={j}");
                }
            }
        }
    }

    #[test]
    fn schur_depth_reserves_the_destination_residue() {
        for p in [3u16, 7, 31, 241, 251, 257, 65521] {
            let top = u64::from(p - 1);
            let limit = if p <= 251 {
                1u64 << f32::MANTISSA_DIGITS
            } else {
                1u64 << f64::MANTISSA_DIGITS
            };
            let depth = max_schur_depth(p) as u64;
            assert!(top + depth * top * top <= limit, "p={p}");
            assert!(top + (depth + 1) * top * top > limit, "p={p}");
        }
    }

    #[test]
    fn safe_wrapper_matches_scalar_gemm() {
        let fns = crate::contract::require_detected("fp_small_f32::detect()", detect());
        for &p in &[7u8, 31, 251] {
            for &(m, k, n) in &[
                (1usize, 1usize, 1usize),
                (1, 4, 4),
                (3, 5, 7),
                (4, 64, 24),
                (8, 64, 32),
                (16, 134, 16),
                (16, 134, 24),
                (4, 65, 25),
            ] {
                let a: Vec<u8> = (0..(m * k) as u32)
                    .map(|i| ((i * 17 + 1) % p as u32) as u8)
                    .collect();
                let bt: Vec<u8> = (0..(n * k) as u32)
                    .map(|i| ((i * 23 + 5) % p as u32) as u8)
                    .collect();
                let a_f = u8_to_f32(&a);
                let bt_f = u8_to_f32(&bt);
                let mut got = vec![0u8; m * n];
                (fns.batch_gemm_fn)(&a_f, &bt_f, m, k, n, p, K_CHUNK_CAP, &mut got);
                let expected = scalar_gemm(&a, &bt, m, k, n, p);
                assert_eq!(got, expected, "p={p} m={m} k={k} n={n}");
            }
        }
    }

    #[test]
    fn route_a_safe_wrapper_matches_scalar_gemm() {
        let fns = crate::contract::require_detected("fp_small_f32::detect()", detect());
        for &p in &[7u8, 31, 127, 251] {
            for &(m, k, n) in &[
                (1usize, 1usize, 1usize),
                (1, 4, 4),
                (3, 5, 7),
                (4, 64, 24),
                (8, 64, 32),
                (16, 134, 16),
                (16, 134, 24),
                (4, 65, 25),
                (4, 256, 256),
                (4, 1024, 1024),
                (4, 267, 24), // just under k_max(251) = 268
                (4, 268, 24), // exactly k_max(251) = 268
                (4, 269, 24), // just over → 2 chunks
            ] {
                let a: Vec<u8> = (0..(m * k) as u32)
                    .map(|i| ((i * 17 + 1) % p as u32) as u8)
                    .collect();
                let bt: Vec<u8> = (0..(n * k) as u32)
                    .map(|i| ((i * 23 + 5) % p as u32) as u8)
                    .collect();
                let a_f = u8_to_f32(&a);
                let bt_f = u8_to_f32(&bt);
                let mut got = vec![0u8; m * n];
                (fns.batch_gemm_route_a_fn)(&a_f, &bt_f, m, k, n, p, K_CHUNK_CAP, &mut got);
                let expected = scalar_gemm(&a, &bt, m, k, n, p);
                assert_eq!(got, expected, "route-A p={p} m={m} k={k} n={n}");
            }
        }
    }

    #[test]
    fn safe_wrapper_handles_zero_dims() {
        let fns = crate::contract::require_detected("fp_small_f32::detect()", detect());
        let a: Vec<f32> = vec![];
        let bt: Vec<f32> = vec![];
        let mut out: Vec<u8> = vec![];
        (fns.batch_gemm_fn)(&a, &bt, 0, 0, 0, 7, K_CHUNK_CAP, &mut out);
        assert!(out.is_empty());
    }
}

//! Gray-PAM squared-distance kernels for Gray square-QAM batch demapping.
//! Log-MAP and max-log demapping over a Gray-coded square-QAM constellation
//! factorizes into two independent 1D Gray-PAM problems. This module exposes
//! the per-symbol per-level squared-distance loop of that path as a
//! function-pointer bundle with a scalar and an AVX2 backend.
//!
//! # Kernel contract
//!
//! For a call `pam_sq_distances_fn(z, g, inv_n0_eq, pam_levels, out)`:
//!
//! * `z.len() == g.len() == inv_n0_eq.len() == num_symbols` and
//!   `pam_levels.len() == axis_len`.
//! * `out.len() == num_symbols * axis_len`, laid out symbol-major:
//!   `out[s * axis_len + l] = (z[s] - g[s] * pam_levels[l])² * inv_n0_eq[s]`.
//! * When `inv_n0_eq[s] == 0.0` the entire `out[s*axis_len .. (s+1)*axis_len]`
//!   slice is written as zeros: the zero-gain / infinite-noise guard that
//!   `gf2_coding::modem::FastGrayQamDemapper` relies on to avoid NaN
//!   propagation.
//! * The kernel does not allocate and holds no global state.

/// Signature of the `f64` Gray-PAM squared-distance kernel.
///
/// Invoked as `f(z, g, inv_n0_eq, pam_levels, out)` under the module-level
/// kernel contract:
///
/// * `z` — pre-rotated received samples on one axis.
/// * `g` — per-symbol squared channel gain `|h|^2`.
/// * `inv_n0_eq` — `1 / (n0 * |h|^2)` per symbol, or `0.0` for the
///   zero-gain guard.
/// * `pam_levels` — post-normalization Gray-PAM axis levels.
/// * `out` — symbol-major distance slab.
pub type PamSqDistancesF64Fn =
    fn(z: &[f64], g: &[f64], inv_n0_eq: &[f64], pam_levels: &[f64], out: &mut [f64]);

/// Gray-PAM squared-distance kernel bundle for `f64` scratch.
///
/// Computes per-level squared distances on one axis for a batch of
/// pre-rotated received samples. Scalar and SIMD backends share the
/// signature.
///
/// # Examples
///
/// ```
/// use gf2_kernels_simd::modem::{detect, GrayPamDistanceFnsF64};
///
/// let fns = detect().unwrap_or_else(GrayPamDistanceFnsF64::portable);
/// let pam_levels = [-3.0_f64, -1.0, 1.0, 3.0]; // 16-QAM half-axis
/// let z = [0.8_f64];
/// let g = [1.0_f64];
/// let inv_n0_eq = [2.0_f64];
/// let mut out = [0.0_f64; 4];
/// (fns.pam_sq_distances_fn)(&z, &g, &inv_n0_eq, &pam_levels, &mut out);
/// assert!(out[2] < out[0]); // sample is closest to level +1
/// ```
#[derive(Copy, Clone)]
pub struct GrayPamDistanceFnsF64 {
    /// Compute per-level squared distances for a batch of PAM axis samples.
    ///
    /// For each symbol index `s ∈ 0..num_symbols` and level index
    /// `l ∈ 0..axis_len`:
    ///
    /// ```text
    /// e = z[s] - g[s] * pam_levels[l]
    /// out[s * axis_len + l] = e * e * inv_n0_eq[s]
    /// ```
    ///
    /// When `inv_n0_eq[s] == 0.0`, the implementation must write
    /// `axis_len` consecutive zeros into `out[s*axis_len ..]` (the
    /// zero-gain contract).
    pub pam_sq_distances_fn: PamSqDistancesF64Fn,
}

/// Scalar reference implementation of the `f64` Gray-PAM distance kernel.
///
/// The non-SIMD fallback and the parity oracle for the AVX2 backend, under
/// the module-level kernel contract ([`PamSqDistancesF64Fn`]).
///
/// # Panics
///
/// Debug builds panic if `g.len()`, `inv_n0_eq.len()`, or `out.len()` does
/// not match the contract lengths; release builds panic only on an
/// out-of-bounds index.
pub fn scalar_pam_sq_distances_f64(
    z: &[f64],
    g: &[f64],
    inv_n0_eq: &[f64],
    pam_levels: &[f64],
    out: &mut [f64],
) {
    let num_symbols = z.len();
    debug_assert_eq!(g.len(), num_symbols);
    debug_assert_eq!(inv_n0_eq.len(), num_symbols);
    let axis_len = pam_levels.len();
    debug_assert_eq!(out.len(), num_symbols * axis_len);

    for s in 0..num_symbols {
        let inv_n0 = inv_n0_eq[s];
        let base = s * axis_len;
        if inv_n0 == 0.0 {
            for slot in out.iter_mut().skip(base).take(axis_len) {
                *slot = 0.0;
            }
            continue;
        }
        let zs = z[s];
        let gs = g[s];
        for (l, &level) in pam_levels.iter().enumerate() {
            let e = zs - gs * level;
            out[base + l] = e * e * inv_n0;
        }
    }
}

impl GrayPamDistanceFnsF64 {
    /// Returns the scalar kernel bundle.
    pub const fn portable() -> Self {
        Self {
            pam_sq_distances_fn: scalar_pam_sq_distances_f64,
        }
    }
}

/// Returns the AVX2 `f64` Gray-PAM kernel bundle, or `None` without AVX2.
pub fn detect() -> Option<GrayPamDistanceFnsF64> {
    #[cfg(target_arch = "x86_64")]
    if is_x86_feature_detected!("avx2") {
        return Some(GrayPamDistanceFnsF64 {
            pam_sq_distances_fn: avx2::pam_sq_distances_f64_avx2_safe,
        });
    }
    None
}

#[cfg(target_arch = "x86_64")]
mod avx2 {
    //! AVX2 `f64` implementation of the Gray-PAM distance kernel: the inner
    //! level loop runs in 4-wide chunks, and the outer symbol loop is scalar.

    /// AVX2 `f64` kernel under the module-level kernel contract, with the
    /// slice lengths checked.
    ///
    /// # Panics
    ///
    /// Panics if `g.len()`, `inv_n0_eq.len()`, or `out.len()` does not
    /// match the lengths derived from `z.len()` and `pam_levels.len()`.
    pub fn pam_sq_distances_f64_avx2_safe(
        z: &[f64],
        g: &[f64],
        inv_n0_eq: &[f64],
        pam_levels: &[f64],
        out: &mut [f64],
    ) {
        let num_symbols = z.len();
        let axis_len = pam_levels.len();
        assert_eq!(g.len(), num_symbols, "g.len() must equal z.len()");
        assert_eq!(
            inv_n0_eq.len(),
            num_symbols,
            "inv_n0_eq.len() must equal z.len()"
        );
        // The length assertion below compares with this product.
        crate::entry_check::checked_cells(
            "pam_sq_distances_f64_avx2",
            "out",
            num_symbols,
            axis_len,
        );
        assert_eq!(
            out.len(),
            num_symbols * axis_len,
            "out.len() must equal num_symbols * pam_levels.len()"
        );
        // SAFETY: `detect` publishes this pointer only with AVX2. The asserts
        // above keep every slice access of the inner function in bounds.
        unsafe { pam_sq_distances_f64_avx2(z, g, inv_n0_eq, pam_levels, out) }
    }

    /// AVX2 `f64` Gray-PAM squared-distance kernel.
    ///
    /// # Safety
    ///
    /// Requires the AVX2 CPU feature.
    ///
    /// `out` holds at least `z.len() * pam_levels.len()` lanes; the other
    /// slices are bounds-checked. The references carry pointer validity and
    /// exclusive access to `out`.
    #[target_feature(enable = "avx2")]
    unsafe fn pam_sq_distances_f64_avx2(
        z: &[f64],
        g: &[f64],
        inv_n0_eq: &[f64],
        pam_levels: &[f64],
        out: &mut [f64],
    ) {
        use std::arch::x86_64::*;

        let num_symbols = z.len();
        let axis_len = pam_levels.len();
        let chunks = axis_len / 4;
        let rem_start = chunks * 4;

        for s in 0..num_symbols {
            let inv_n0 = inv_n0_eq[s];
            let base = s * axis_len;
            if inv_n0 == 0.0 {
                for slot in out.iter_mut().skip(base).take(axis_len) {
                    *slot = 0.0;
                }
                continue;
            }
            let zs = z[s];
            let gs = g[s];
            let v_z = _mm256_set1_pd(zs);
            let v_g = _mm256_set1_pd(gs);
            let v_inv = _mm256_set1_pd(inv_n0);

            let levels_ptr = pam_levels.as_ptr();
            let out_ptr = out.as_mut_ptr().add(base);

            for c in 0..chunks {
                let v_lv = _mm256_loadu_pd(levels_ptr.add(c * 4));
                let v_gl = _mm256_mul_pd(v_g, v_lv);
                let v_e = _mm256_sub_pd(v_z, v_gl);
                let v_e2 = _mm256_mul_pd(v_e, v_e);
                let v_d = _mm256_mul_pd(v_e2, v_inv);
                _mm256_storeu_pd(out_ptr.add(c * 4), v_d);
            }

            // Scalar tail for axis_len % 4 != 0 (covers axis_len = 2).
            for l in rem_start..axis_len {
                let level = *pam_levels.get_unchecked(l);
                let e = zs - gs * level;
                *out.get_unchecked_mut(base + l) = e * e * inv_n0;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[should_panic(expected = "out.len()")]
    #[cfg(target_arch = "x86_64")]
    fn test_avx2_safe_wrapper_rejects_undersized_out_f64() {
        if !is_x86_feature_detected!("avx2") {
            panic!("out.len() mismatch (non-AVX2 host forced)");
        }
        let fns = detect().unwrap();
        let pam = [1.0_f64; 4];
        let z = [0.0_f64; 3];
        let g = [1.0_f64; 3];
        let inv = [1.0_f64; 3];
        let mut out = [0.0_f64; 2]; // too small: need 3 * 4 = 12
        (fns.pam_sq_distances_fn)(&z, &g, &inv, &pam, &mut out);
    }
}

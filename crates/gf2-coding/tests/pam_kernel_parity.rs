//! SIMD PAM distance kernels match their scalar reference.

use gf2_core::rng::Lcg;
use gf2_kernels_simd::modem::*;

fn pam_levels_for_axis_len(axis_len: usize) -> Vec<f64> {
    // Gray-PAM axis levels are (2l + 1 - axis_len) after centering.
    (0..axis_len)
        .map(|l| (2 * l as i32 + 1 - axis_len as i32) as f64)
        .collect()
}

#[test]
fn test_scalar_zero_inv_n0_emits_zero_slab() {
    let axis_len = 4;
    let pam = pam_levels_for_axis_len(axis_len);
    let z = vec![0.5_f64, 1.0, -0.5];
    let g = vec![1.0_f64, 1.0, 1.0];
    let inv_n0 = vec![2.0_f64, 0.0, 1.5];
    let mut out = vec![f64::NAN; z.len() * axis_len];
    scalar_pam_sq_distances_f64(&z, &g, &inv_n0, &pam, &mut out);

    // Middle symbol (index 1) has inv_n0 = 0: all four slots must be 0.
    for l in 0..axis_len {
        assert_eq!(out[axis_len + l], 0.0);
    }
    for (s, _) in z.iter().enumerate().filter(|(s, _)| *s != 1) {
        for l in 0..axis_len {
            assert!(out[s * axis_len + l].is_finite());
        }
    }
}

#[test]
fn test_scalar_f64_matches_manual() {
    let pam = vec![-3.0_f64, -1.0, 1.0, 3.0];
    let z = vec![0.7_f64];
    let g = vec![1.0_f64];
    let inv_n0 = vec![2.0_f64];
    let mut out = vec![0.0_f64; 4];
    scalar_pam_sq_distances_f64(&z, &g, &inv_n0, &pam, &mut out);
    for (l, &level) in pam.iter().enumerate() {
        let e = z[0] - g[0] * level;
        let expected = e * e * inv_n0[0];
        assert!((out[l] - expected).abs() < 1e-12);
    }
}

fn run_parity_f64(axis_len: usize, num_symbols: usize, seed: u64) {
    let pam = pam_levels_for_axis_len(axis_len);
    let mut rng = Lcg::new(seed | 1);
    let mut z = Vec::with_capacity(num_symbols);
    let mut g = Vec::with_capacity(num_symbols);
    let mut inv_n0 = Vec::with_capacity(num_symbols);
    for s in 0..num_symbols {
        z.push(rng.next_unit_f64() * 2.5);
        g.push(0.5 + rng.next_positive_f64(0.0, 1.5));
        let iv = if s % 13 == 7 {
            0.0
        } else {
            rng.next_positive_f64(0.1, 4.0)
        };
        inv_n0.push(iv);
    }
    let len = num_symbols * axis_len;
    let mut out_scalar = vec![0.0_f64; len];
    let mut out_detected = vec![0.0_f64; len];
    scalar_pam_sq_distances_f64(&z, &g, &inv_n0, &pam, &mut out_scalar);
    let fns = gf2_kernels_simd::contract::require_detected("avx2", detect());
    (fns.pam_sq_distances_fn)(&z, &g, &inv_n0, &pam, &mut out_detected);
    for i in 0..len {
        let a = out_scalar[i];
        let b = out_detected[i];
        let dx = (a - b).abs();
        let tol = 1e-12 * (a.abs().max(1.0));
        assert!(
            dx <= tol,
            "f64 parity mismatch at {i} (axis_len={axis_len}, num_symbols={num_symbols}): \
             scalar={a}, detected={b}, |d|={dx}"
        );
    }
}

#[test]
fn test_parity_scalar_vs_detected_f64_axes() {
    for &axis_len in &[2usize, 4, 8, 16] {
        for &n in &[0usize, 1, 7, 8, 15, 16, 17, 32] {
            run_parity_f64(axis_len, n, 0xDECAF ^ (n as u64) ^ (axis_len as u64));
        }
    }
}

#[test]
fn test_parity_zero_symbols_noop() {
    let pam = pam_levels_for_axis_len(8);
    let z: [f64; 0] = [];
    let g: [f64; 0] = [];
    let inv: [f64; 0] = [];
    let mut out: [f64; 0] = [];
    scalar_pam_sq_distances_f64(&z, &g, &inv, &pam, &mut out);
    let fns = gf2_kernels_simd::contract::require_detected("avx2", detect());
    (fns.pam_sq_distances_fn)(&z, &g, &inv, &pam, &mut out);
}

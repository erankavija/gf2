use gf2_core::rng::Lcg;
use gf2_kernels_simd::modem::*;

fn pam_levels_for_axis_len(axis_len: usize) -> Vec<f32> {
    // Gray-PAM axis levels are (2l + 1 - axis_len) after centering.
    (0..axis_len)
        .map(|l| (2 * l as i32 + 1 - axis_len as i32) as f32)
        .collect()
}

fn pam_levels_for_axis_len_f64(axis_len: usize) -> Vec<f64> {
    (0..axis_len)
        .map(|l| (2 * l as i32 + 1 - axis_len as i32) as f64)
        .collect()
}

#[test]
fn test_scalar_zero_inv_n0_emits_zero_slab() {
    let axis_len = 4;
    let pam = pam_levels_for_axis_len(axis_len);
    let z = vec![0.5_f32, 1.0, -0.5];
    let g = vec![1.0_f32, 1.0, 1.0];
    let inv_n0 = vec![2.0_f32, 0.0, 1.5];
    let mut out = vec![f32::NAN; z.len() * axis_len];
    scalar_pam_sq_distances_f32(&z, &g, &inv_n0, &pam, &mut out);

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

fn run_parity_f32(axis_len: usize, num_symbols: usize, seed: u64) {
    let pam = pam_levels_for_axis_len(axis_len);
    let mut rng = Lcg::new(seed | 1);
    let mut z = Vec::with_capacity(num_symbols);
    let mut g = Vec::with_capacity(num_symbols);
    let mut inv_n0 = Vec::with_capacity(num_symbols);
    for s in 0..num_symbols {
        z.push(rng.next_unit_f32() * 2.5);
        g.push(0.5 + rng.next_positive_f32(0.0, 1.5));
        // Exercise the zero-gain branch on every 13th symbol.
        let iv = if s % 13 == 7 {
            0.0
        } else {
            rng.next_positive_f32(0.1, 4.0)
        };
        inv_n0.push(iv);
    }
    let len = num_symbols * axis_len;
    let mut out_scalar = vec![0.0_f32; len];
    let mut out_detected = vec![0.0_f32; len];
    scalar_pam_sq_distances_f32(&z, &g, &inv_n0, &pam, &mut out_scalar);
    let fns = detect_f32();
    (fns.pam_sq_distances_fn)(&z, &g, &inv_n0, &pam, &mut out_detected);
    for i in 0..len {
        let a = out_scalar[i];
        let b = out_detected[i];
        let dx = (a - b).abs();
        let tol = 1e-5_f32 * (a.abs().max(1.0));
        assert!(
            dx <= tol,
            "f32 parity mismatch at {i} (axis_len={axis_len}, num_symbols={num_symbols}): \
             scalar={a}, detected={b}, |d|={dx}"
        );
    }
}

fn run_parity_f64(axis_len: usize, num_symbols: usize, seed: u64) {
    let pam = pam_levels_for_axis_len_f64(axis_len);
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
    let fns = detect_f64();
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
fn test_parity_scalar_vs_detected_f32_axis2() {
    // BPSK (axis_len = 2) has no 8-wide AVX2 path; test the tail.
    for &n in &[0usize, 1, 7, 8, 9, 15, 16, 17, 31, 32, 33] {
        run_parity_f32(2, n, 0xA1B2C3D4 ^ (n as u64));
    }
}

#[test]
fn test_parity_scalar_vs_detected_f32_axis4() {
    // 16-QAM half-axis: axis_len = 4, also smaller than the 8-wide
    // AVX2 lane — exercises the scalar tail path under SIMD
    // dispatch.
    for &n in &[0usize, 1, 7, 8, 9, 15, 16, 17] {
        run_parity_f32(4, n, 0xBEEF ^ (n as u64));
    }
}

#[test]
fn test_parity_scalar_vs_detected_f32_axis8() {
    // 64-QAM half-axis: axis_len = 8, exactly fills one AVX2 f32
    // vector.
    for &n in &[0usize, 1, 7, 8, 9, 15, 16, 17, 31, 32, 33] {
        run_parity_f32(8, n, 0xC0FFEE ^ (n as u64));
    }
}

#[test]
fn test_parity_scalar_vs_detected_f32_axis16() {
    // 256-QAM half-axis: axis_len = 16, two AVX2 f32 vectors.
    for &n in &[0usize, 1, 7, 8, 9, 15, 16, 17, 31, 32, 33] {
        run_parity_f32(16, n, 0xFACADE ^ (n as u64));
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
    let z: [f32; 0] = [];
    let g: [f32; 0] = [];
    let inv: [f32; 0] = [];
    let mut out: [f32; 0] = [];
    scalar_pam_sq_distances_f32(&z, &g, &inv, &pam, &mut out);
    let fns = detect_f32();
    (fns.pam_sq_distances_fn)(&z, &g, &inv, &pam, &mut out);
}

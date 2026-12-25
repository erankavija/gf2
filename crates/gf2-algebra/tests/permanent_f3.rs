//! GPU bit-identity test for the F_3 HIP permanent kernel against the CPU
//! reference `permanent_bipedal3`, and the dispatcher's order bounds.

#![cfg(feature = "hip")]

use gf2_algebra::packed::Bipedal3Matrix;
use gf2_algebra::permanent::permanent_bipedal3;
use gf2_algebra::test_support::random_matrix_with_rng;
use gf2_core::gfp::Fp;
use gf2_core::rng::Lcg;
use gf2_kernels_hip::host::DeviceId;
use gf2_kernels_hip::permanent::permanent_gf3_batch_dispatch;

/// Compares `m_count` random n×n GF(3) matrices, drawn from the stream of
/// `seed`, between the GPU batch kernel and `permanent_bipedal3`.
fn run_bit_identity_check(n: usize, m_count: usize, seed: u64) {
    assert!((1..=63).contains(&n), "n must be in 1..=63");
    assert!(m_count >= 1, "m_count must be >= 1");

    let mat_bytes = n * n; // bytes per matrix (one u8 per GF(3) element)

    let mut rng = Lcg::new(seed);
    let host_matrices: Vec<u8> = (0..m_count)
        .flat_map(|_| random_matrix_with_rng::<3>(&mut rng, n))
        .map(|v| v.value() as u8)
        .collect();

    let cpu_results: Vec<u64> = (0..m_count)
        .map(|i| {
            let slice = &host_matrices[i * mat_bytes..(i + 1) * mat_bytes];
            let fp3_data: Vec<Fp<3>> = slice.iter().map(|&v| Fp::<3>::new(v as u64)).collect();
            let mat = Bipedal3Matrix::from_row_major(n, n, &fp3_data);
            permanent_bipedal3(&mat).value()
        })
        .collect();

    let gpu_results =
        permanent_gf3_batch_dispatch(&host_matrices, n, m_count, DeviceId::default()).unwrap();

    for i in 0..m_count {
        assert_eq!(
            gpu_results[i], cpu_results[i],
            "permanent mismatch at matrix {i}: GPU={} CPU={} (n={n})",
            gpu_results[i], cpu_results[i]
        );
    }
}

#[test]
fn test_permanent_bipedal3_gpu_bit_identity_n16() {
    run_bit_identity_check(16, 100, 0xDEAD_BEEF_CAFE_1600u64);
}

// The dimension bound is checked before any device call, so these run without
// a device and walk no Gray code.
#[test]
#[should_panic(expected = "n must be in 1..=63, got n = 64")]
fn gf3_batch_dispatch_refuses_n64() {
    let _ = permanent_gf3_batch_dispatch(&vec![0u8; 64 * 64], 64, 1, DeviceId::default());
}

/// n = 63 passes the dimension check and reaches the batch-length check.
#[test]
#[should_panic(expected = "matrix batch size mismatch")]
fn gf3_batch_dispatch_admits_n63() {
    let _ = permanent_gf3_batch_dispatch(&[0u8; 1], 63, 1, DeviceId::default());
}

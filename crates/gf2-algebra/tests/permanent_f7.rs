//! GPU bit-identity tests for the F_7 HIP permanent kernel against the CPU
//! reference `permanent_packed7`, and a checksum test of the device
//! `d_MUL_LUT` against the host `MUL_LUT`. The CPU reference panics for n > 16
//! (`Packed7::LANES`), so the bit-identity tests use n ∈ {8, 12}.

#![cfg(all(feature = "hip", feature = "f7"))]

use gf2_algebra::packed::packed7::MUL_LUT;
use gf2_algebra::packed::Packed7Matrix;
use gf2_algebra::permanent::permanent_packed7;
use gf2_algebra::test_support::random_matrix_with_rng;
use gf2_core::gfp::Fp;
use gf2_core::rng::Lcg;
use gf2_kernels_hip::host::{synchronize_device, DeviceBuffer, DeviceId};
use gf2_kernels_hip::permanent::{
    compute_lut_checksum_gpu, init_permanent_gf7_from_slices, permanent_gf7_batch_dispatch,
};

/// Compares `m_count` random n×n GF(7) matrices, drawn from the stream of
/// `seed`, between the GPU batch kernel and `permanent_packed7`.
fn run_bit_identity_check(n: usize, m_count: usize, seed: u64) {
    assert!(
        (1..=16).contains(&n),
        "n must be in 1..=16 (CPU reference `permanent_packed7` limit)"
    );
    assert!(m_count >= 1, "m_count must be >= 1");

    let mat_bytes = n * n; // bytes per matrix (one u8 per GF(7) element)

    let mut rng = Lcg::new(seed);
    let host_matrices: Vec<u8> = (0..m_count)
        .flat_map(|_| random_matrix_with_rng::<7>(&mut rng, n))
        .map(|v| v.value() as u8)
        .collect();

    let cpu_results: Vec<u64> = (0..m_count)
        .map(|i| {
            let slice = &host_matrices[i * mat_bytes..(i + 1) * mat_bytes];
            let fp7_data: Vec<Fp<7>> = slice.iter().map(|&v| Fp::<7>::new(v as u64)).collect();
            let mat = Packed7Matrix::from_row_major(n, n, &fp7_data);
            permanent_packed7(&mat).value()
        })
        .collect();

    // The library takes the LUTs from the caller; the init is idempotent.
    use gf2_algebra::packed::packed7::{ADD_LUT, SUB_LUT};
    init_permanent_gf7_from_slices(&ADD_LUT, &SUB_LUT, &MUL_LUT).expect("register the LUTs");

    let gpu_results =
        permanent_gf7_batch_dispatch(&host_matrices, n, m_count, DeviceId::default()).unwrap();

    for i in 0..m_count {
        assert_eq!(
            gpu_results[i], cpu_results[i],
            "permanent mismatch at matrix {i}: GPU={} CPU={} (n={n})",
            gpu_results[i], cpu_results[i]
        );
    }
}

#[test]
fn test_permanent_packed7_gpu_bit_identity_n8() {
    run_bit_identity_check(8, 100, 0xF7CA_FEDE_ADBE_EF08u64);
}

#[test]
fn test_permanent_packed7_gpu_bit_identity_n12() {
    run_bit_identity_check(12, 100, 0xF7CA_FEDE_ADBE_EF12u64);
}

#[test]
#[allow(unsafe_code)] // Launches the checksum kernel.
fn test_permanent_packed7_constant_lut_checksum_matches_host() {
    use gf2_algebra::packed::packed7::{ADD_LUT, SUB_LUT};

    let host_sum: u64 = MUL_LUT.iter().map(|&b| b as u64).sum();

    let d_out = DeviceBuffer::<u64>::new(1, DeviceId::default()).unwrap();

    init_permanent_gf7_from_slices(&ADD_LUT, &SUB_LUT, &MUL_LUT).expect("upload the LUTs");

    // SAFETY: d_out owns one device u64 and the LUTs were initialized above.
    unsafe { compute_lut_checksum_gpu(d_out.as_mut_ptr().cast()) }.expect("launch the checksum");
    synchronize_device().unwrap();

    let mut gpu_sum = 0;
    d_out
        .copy_to_host(std::slice::from_mut(&mut gpu_sum))
        .unwrap();

    assert_eq!(
        host_sum, gpu_sum,
        "GPU __constant__ MUL_LUT byte-checksum mismatch: host={host_sum} gpu={gpu_sum}"
    );
}

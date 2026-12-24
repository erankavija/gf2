//! GPU bit-identity tests for the F_3 HIP permanent kernel. Random matrices at
//! n ∈ {16, 24} use the CPU reference; n = 28 uses a block-diagonal matrix.

#![cfg(feature = "hip")]

#[path = "common/mod.rs"]
mod common;

use common::xorshift64;
use gf2_algebra::packed::Bipedal3Matrix;
use gf2_algebra::permanent::permanent_bipedal3_singleword;
use gf2_core::gfp::Fp;
use gf2_kernels_hip::permanent::permanent_gf3_batch_dispatch;

fn rand_fp3(state: &mut u64) -> u8 {
    // 2^64 mod 3 = 1, so the modulo bias is negligible.
    (xorshift64(state) % 3) as u8
}

/// Compares `m_count` random n×n GF(3) matrices, drawn from xorshift64 state
/// `seed`, between the GPU batch kernel and `permanent_bipedal3_singleword`.
fn run_bit_identity_check(n: usize, m_count: usize, seed: u64) {
    assert!((1..=63).contains(&n), "n must be in 1..=63");
    assert!(m_count >= 1, "m_count must be >= 1");

    let mat_bytes = n * n; // bytes per matrix (one u8 per GF(3) element)

    let mut rng = seed;
    let mut host_matrices: Vec<u8> = Vec::with_capacity(m_count * mat_bytes);
    for _ in 0..(m_count * n * n) {
        host_matrices.push(rand_fp3(&mut rng));
    }

    let cpu_results: Vec<u64> = (0..m_count)
        .map(|i| {
            let slice = &host_matrices[i * mat_bytes..(i + 1) * mat_bytes];
            let fp3_data: Vec<Fp<3>> = slice.iter().map(|&v| Fp::<3>::new(v as u64)).collect();
            let mat = Bipedal3Matrix::from_row_major(&fp3_data, n, n);
            permanent_bipedal3_singleword(&mat).value()
        })
        .collect();

    let gpu_results = permanent_gf3_batch_dispatch(&host_matrices, n, m_count, 0).unwrap();

    for i in 0..m_count {
        assert_eq!(
            gpu_results[i], cpu_results[i],
            "permanent mismatch at matrix {i}: GPU={} CPU={} (n={n})",
            gpu_results[i], cpu_results[i]
        );
    }
}

/// Compares block-diagonal n=28 matrices with the product of their order-14
/// CPU permanents.
fn run_block_diagonal_identity_check(m_count: usize, seed: u64) {
    const BLOCK_N: usize = 14;
    const N: usize = 2 * BLOCK_N;
    assert!(m_count >= 1, "m_count must be >= 1");

    let mut rng = seed;
    let mut host_matrices = Vec::with_capacity(m_count * N * N);
    let mut cpu_results = Vec::with_capacity(m_count);

    for _ in 0..m_count {
        let mut matrix = vec![0u8; N * N];
        let mut block_a = Vec::with_capacity(BLOCK_N * BLOCK_N);
        let mut block_b = Vec::with_capacity(BLOCK_N * BLOCK_N);

        for row in 0..BLOCK_N {
            for col in 0..BLOCK_N {
                let a = rand_fp3(&mut rng);
                let b = rand_fp3(&mut rng);
                block_a.push(Fp::<3>::new(a as u64));
                block_b.push(Fp::<3>::new(b as u64));
                matrix[row * N + col] = a;
                matrix[(row + BLOCK_N) * N + col + BLOCK_N] = b;
            }
        }

        let mat_a = Bipedal3Matrix::from_row_major(&block_a, BLOCK_N, BLOCK_N);
        let mat_b = Bipedal3Matrix::from_row_major(&block_b, BLOCK_N, BLOCK_N);
        let permanent_a = permanent_bipedal3_singleword(&mat_a).value();
        let permanent_b = permanent_bipedal3_singleword(&mat_b).value();
        cpu_results.push((permanent_a * permanent_b) % 3);
        host_matrices.extend(matrix);
    }

    let gpu_results = permanent_gf3_batch_dispatch(&host_matrices, N, m_count, 0).unwrap();

    for i in 0..m_count {
        assert_eq!(
            gpu_results[i], cpu_results[i],
            "permanent mismatch at matrix {i}: GPU={} CPU={} (n={N})",
            gpu_results[i], cpu_results[i]
        );
    }
}

#[test]
#[ignore = "slow: gfx1030 device required"]
fn test_permanent_bipedal3_gpu_bit_identity_n16() {
    if gf2_kernels_hip::host::device_mem_info().is_err() {
        eprintln!("skipping test_permanent_bipedal3_gpu_bit_identity_n16: no usable GPU (device_mem_info failed)");
        return;
    }
    run_bit_identity_check(16, 100, 0xDEAD_BEEF_CAFE_1600u64);
}

#[test]
#[ignore = "slow: gfx1030 device required"]
fn test_permanent_bipedal3_gpu_bit_identity_n24() {
    if gf2_kernels_hip::host::device_mem_info().is_err() {
        eprintln!("skipping test_permanent_bipedal3_gpu_bit_identity_n24: no usable GPU (device_mem_info failed)");
        return;
    }
    run_bit_identity_check(24, 100, 0xDEAD_BEEF_CAFE_2400u64);
}

#[test]
#[ignore = "slow: gfx1030 device required"]
fn test_permanent_bipedal3_gpu_bit_identity_n28() {
    if gf2_kernels_hip::host::device_mem_info().is_err() {
        eprintln!("skipping test_permanent_bipedal3_gpu_bit_identity_n28: no usable GPU (device_mem_info failed)");
        return;
    }
    // The permanent is multiplicative over a block-diagonal matrix,
    // perm(diag(A, B)) = perm(A) perm(B), so the expected value is the
    // product of the two seeded 14×14 CPU permanents.
    run_block_diagonal_identity_check(1, 0xDEAD_BEEF_CAFE_2800u64);
}

// The dimension bound is checked before any device call, so these run without
// a device and walk no Gray code.
#[test]
#[should_panic(expected = "n must be in 1..=63, got n = 64")]
fn gf3_batch_dispatch_refuses_n64() {
    let _ = permanent_gf3_batch_dispatch(&vec![0u8; 64 * 64], 64, 1, 0);
}

/// n = 63 passes the dimension check and reaches the batch-length check.
#[test]
#[should_panic(expected = "matrix batch size mismatch")]
fn gf3_batch_dispatch_admits_n63() {
    let _ = permanent_gf3_batch_dispatch(&[0u8; 1], 63, 1, 0);
}

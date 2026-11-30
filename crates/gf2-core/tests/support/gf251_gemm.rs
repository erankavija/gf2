use gf2_core::bench_seed::fp_matrix_from_seed;
use gf2_core::field::matrix::gemm;
use gf2_core::gfp::simd_ops::try_canonical_byte_lane_gemm;
use gf2_core::gfp::Fp;

pub(crate) fn check_parity(m: usize, k: usize, n: usize, seed_a: u64, seed_b: u64) {
    // The conformance suite checks portable fallback against schoolbook.
    if gf2_kernels_simd::fp_small::detect().is_none() {
        return;
    }
    let a = fp_matrix_from_seed::<251>(m, k, seed_a);
    let b = fp_matrix_from_seed::<251>(k, n, seed_b);
    let a_flat: Vec<_> = (0..m).flat_map(|i| a.row(i).iter().copied()).collect();
    let b_t = b.transpose();
    let b_t_flat: Vec<_> = (0..n).flat_map(|j| b_t.row(j).iter().copied()).collect();

    let mut baseline = vec![Fp::new(0); m * n];
    assert!(try_canonical_byte_lane_gemm(
        &a_flat,
        &b_t_flat,
        m,
        k,
        n,
        &mut baseline
    ));
    let routed = gemm(&a, &b);
    for (i, row) in baseline.chunks_exact(n).enumerate() {
        assert_eq!(routed.row(i), row, "shape {m}×{k}×{n}, row {i}");
    }
}

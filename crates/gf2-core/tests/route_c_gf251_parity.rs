//! GF(251) integer-panel kernel parity against the canonical byte-lane product.

#![cfg(feature = "simd")]

use gf2_core::gfp::simd_ops::{force_gf251_gemm_route, PrimeGemmRoute};

#[path = "support/gf251_gemm.rs"]
mod gf251_gemm;
#[path = "support/fresh_case.rs"]
mod support;
use gf251_gemm::check_parity;

support::fresh_tuning_test!(
    route_c_matches_baseline_at_criterion_n_values,
    {
        force_gf251_gemm_route(Some(PrimeGemmRoute::U8Panel));
        let ns = [
            1usize, 15, 16, 17, 23, 24, 25, 47, 48, 49, 63, 64, 65, 95, 96, 97, 121, 255, 256, 257,
            1023, 1024,
        ];
        for &n in &ns {
            check_parity(n, n, n, 1, 2);
        }
    },
    route_c_matches_baseline_at_k_chunk_boundary,
    {
        force_gf251_gemm_route(Some(PrimeGemmRoute::U8Panel));
        // k brackets KC = 256 and includes odd values for the pair tail.
        let m = 4;
        let n = 256;
        let ks = [
            1usize, 2, 64, 127, 128, 255, 256, 257, 511, 512, 1023, 1024, 1025,
        ];
        for &k in &ks {
            check_parity(m, k, n, 3, 4);
        }
    },
    route_c_matches_baseline_at_m_partial,
    {
        force_gf251_gemm_route(Some(PrimeGemmRoute::U8Panel));
        // m not a multiple of MR = 4 → trailing partial row tile.
        let k = 256;
        let n = 256;
        for &m in &[1usize, 2, 3, 5, 6, 7, 9, 33] {
            check_parity(m, k, n, 5, 6);
        }
    },
    route_c_matches_baseline_at_n_partial,
    {
        force_gf251_gemm_route(Some(PrimeGemmRoute::U8Panel));
        // n not a multiple of NR = 24 → trailing partial column panel.
        let m = 4;
        let k = 64;
        for &n in &[1usize, 8, 23, 24, 25, 47, 48, 49, 95, 96, 97, 121] {
            check_parity(m, k, n, 7, 8);
        }
    }
);

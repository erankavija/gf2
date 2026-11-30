//! GF(251) f32/FMA cascade parity against the canonical byte-lane product.

#![cfg(feature = "simd")]

use gf2_core::tuning::Gf251GemmRoute;

#[path = "support/gf251_gemm.rs"]
mod gf251_gemm;
#[path = "support/core_tuning.rs"]
mod support;
use gf251_gemm::check_parity;

support::fresh_tuning_test!(
    route_a_matches_baseline_at_criterion_n_values,
    {
        support::install_gf251_route(Gf251GemmRoute::F32Cascade);
        let ns = [1usize, 15, 16, 17, 63, 64, 65, 255, 256, 257, 1023, 1024];
        for &n in &ns {
            check_parity(n, n, n, 1, 2);
        }
    },
    route_a_matches_baseline_at_k_chunk_boundary,
    {
        support::install_gf251_route(Gf251GemmRoute::F32Cascade);
        // k brackets k_max(p=251) = 268 and K_CHUNK_CAP = 1024, the single-chunk
        // to multi-chunk transitions.
        let m = 4;
        let n = 256;
        let ks = [1usize, 64, 256, 267, 268, 269, 512, 1023, 1024, 1025];
        for &k in &ks {
            check_parity(m, k, n, 3, 4);
        }
    },
    route_a_matches_baseline_at_m_partial,
    {
        support::install_gf251_route(Gf251GemmRoute::F32Cascade);
        // m not a multiple of M_R = 4 → trailing partial row tile.
        let k = 256;
        let n = 256;
        for &m in &[1usize, 2, 3, 5, 6, 7, 9, 33] {
            check_parity(m, k, n, 5, 6);
        }
    },
    route_a_matches_baseline_at_n_partial,
    {
        support::install_gf251_route(Gf251GemmRoute::F32Cascade);
        // n not a multiple of N_R = 24 → trailing partial column panel.
        let m = 4;
        let k = 64;
        for &n in &[1usize, 8, 23, 24, 25, 47, 48, 49, 95, 96, 97, 121] {
            check_parity(m, k, n, 7, 8);
        }
    }
);

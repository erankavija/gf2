//! GF(251) route reporting with automatic and forced GEMM routes.
#![cfg(feature = "simd")]

use gf2_core::field::{matrix::FieldMatrix, FiniteField};
use gf2_core::gfp::simd_ops::{force_gf251_gemm_route, PrimeGemmRoute};
use gf2_core::gfp::Fp;
use gf2_core::reference::{self, Routes};
use gf2_core::tuning::CoreTuning;

#[path = "support/fresh_case.rs"]
mod support;

fn check_route(forced: Option<PrimeGemmRoute>) {
    force_gf251_gemm_route(forced);

    let baseline = if gf2_kernels_simd::fp_small::detect().is_some() {
        PrimeGemmRoute::ByteLaneBaseline
    } else {
        // A forced route leaves the default packed fallback in place.
        PrimeGemmRoute::ScalarByte
    };
    let f32_available = gf2_kernels_simd::fp_small_f32::detect().is_some();
    let panel_available = gf2_kernels_simd::fp_small_panel::detect().is_some();

    for n in [64, 511, 512, 513] {
        let expected = match forced {
            Some(PrimeGemmRoute::U8Panel) if panel_available => PrimeGemmRoute::U8Panel,
            _ => baseline,
        };
        assert_eq!(
            reference::prime_gemm_route::<Fp<251>>(Routes::AUTOMATIC, 64, 64, n),
            expected,
            "{n} columns"
        );
        assert_eq!(
            reference::prime_gemm_route::<Fp<241>>(Routes::AUTOMATIC, 64, 64, n),
            baseline
        );
    }
    let m = 2 * gf2_kernels_simd::fp_small_f32::M_R;
    let k = CoreTuning::CONSERVATIVE
        .gemm()
        .axpy_fast_path_min_volume()
        .div_ceil(m);
    let a = FieldMatrix::<Fp<251>>::zeros(m, k);
    for n in [1, 128, 256] {
        let b = FieldMatrix::zeros(k, n);
        let mut out = FieldMatrix::zeros(m, n);
        let used = Fp::<251>::try_simd_schur_update(
            gf2_core::reference::Routes::AUTOMATIC,
            &a.submat(.., ..),
            &b.submat(.., ..),
            &mut out.submat_mut(.., ..),
            None,
        );
        assert_eq!(
            used,
            f32_available && forced.is_none() && n > 1,
            "{n} columns"
        );
    }
    assert_eq!(
        reference::prime_gemm_route::<Fp<251>>(Routes::AUTOMATIC, 64, 0, 512),
        PrimeGemmRoute::Deferred
    );
}

support::fresh_tuning_test!(
    gf251_auto,
    {
        check_route(None);
    },
    gf251_integer_panel_request,
    {
        check_route(Some(PrimeGemmRoute::U8Panel));
    },
    gf251_byte_lane_baseline,
    {
        check_route(Some(PrimeGemmRoute::ByteLaneBaseline));
    }
);

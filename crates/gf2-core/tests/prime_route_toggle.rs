//! GF(251) route reporting with structural and installed GEMM preferences.
#![cfg(feature = "simd")]

use gf2_core::field::{matrix::FieldMatrix, FiniteField};
use gf2_core::gfp::simd_ops::{prime_gemm_route, PrimeGemmRoute};
use gf2_core::gfp::Fp;
use gf2_core::tuning::{CoreTuning, Gf251GemmRoute};

#[path = "support/core_tuning.rs"]
mod support;

fn check_route(preference: Gf251GemmRoute) {
    support::install_gf251_route(preference);

    let baseline = if gf2_kernels_simd::fp_small::detect().is_some() {
        PrimeGemmRoute::ByteLaneBaseline
    } else {
        // The GF(251) preference leaves the default packed fallback in place.
        PrimeGemmRoute::ScalarByte
    };
    let f32_available = gf2_kernels_simd::fp_small_f32::detect().is_some();
    let panel_available = gf2_kernels_simd::fp_small_panel::detect().is_some();
    let bound = CoreTuning::CONSERVATIVE.prime_route().f32_min_cols();

    for n in [bound - 1, bound, bound + 1] {
        let expected = match preference {
            Gf251GemmRoute::Auto if n >= bound && f32_available => PrimeGemmRoute::F32CascadeTabled,
            Gf251GemmRoute::F32Cascade if f32_available => PrimeGemmRoute::F32CascadeTabled,
            Gf251GemmRoute::IntegerPanel if panel_available => PrimeGemmRoute::U8Panel,
            _ => baseline,
        };
        assert_eq!(prime_gemm_route::<251>(64, 64, n), expected, "{n} columns");
        assert_eq!(prime_gemm_route::<241>(64, 64, n), baseline);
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
            f32_available
                && (preference == Gf251GemmRoute::F32Cascade
                    || (preference == Gf251GemmRoute::Auto && n > 1))
        );
    }
    assert_eq!(
        prime_gemm_route::<251>(64, 0, bound),
        PrimeGemmRoute::Deferred
    );
}

support::fresh_tuning_test!(
    gf251_auto,
    {
        check_route(Gf251GemmRoute::Auto);
    },
    gf251_f32_cascade,
    {
        check_route(Gf251GemmRoute::F32Cascade);
    },
    gf251_integer_panel,
    {
        check_route(Gf251GemmRoute::IntegerPanel);
    },
    gf251_byte_lane_baseline,
    {
        check_route(Gf251GemmRoute::ByteLaneBaseline);
    }
);

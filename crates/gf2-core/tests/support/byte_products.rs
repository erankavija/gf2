//! Shared byte-kernel availability and forced GF(251) product cases.

use super::{gf251_product_conformance, support};

pub(super) fn byte_vectors() -> bool {
    cfg!(feature = "simd") && gf2_kernels_simd::fp_small::detect().is_some()
}

/// Forces the ordinary GF(251) route for this fresh process.
#[cfg(feature = "simd")]
fn force_gf251(route: gf2_core::gfp::simd_ops::PrimeGemmRoute) {
    gf2_core::gfp::simd_ops::force_gf251_gemm_route(Some(route));
}

support::fresh_tuning_test!(
    gf251_f32_cascade_product_conformance,
    {
        #[cfg(feature = "simd")]
        force_gf251(gf2_core::gfp::simd_ops::PrimeGemmRoute::F32CascadeTabled);
        gf251_product_conformance();
    },
    gf251_integer_panel_product_conformance,
    {
        #[cfg(feature = "simd")]
        force_gf251(gf2_core::gfp::simd_ops::PrimeGemmRoute::U8Panel);
        gf251_product_conformance();
    },
    gf251_byte_lane_product_conformance,
    {
        #[cfg(feature = "simd")]
        force_gf251(gf2_core::gfp::simd_ops::PrimeGemmRoute::ByteLaneBaseline);
        gf251_product_conformance();
    }
);

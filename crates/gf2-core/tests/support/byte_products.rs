//! Shared byte-kernel availability and installed GF(251) product cases.

use super::{gf251_product_conformance, support};
use gf2_core::tuning::Gf251GemmRoute;

pub(super) fn byte_vectors() -> bool {
    cfg!(feature = "simd") && gf2_kernels_simd::fp_small::detect().is_some()
}

support::fresh_tuning_test!(
    gf251_f32_cascade_product_conformance,
    {
        support::install_gf251_route(Gf251GemmRoute::F32Cascade);
        gf251_product_conformance();
    },
    gf251_integer_panel_product_conformance,
    {
        support::install_gf251_route(Gf251GemmRoute::IntegerPanel);
        gf251_product_conformance();
    },
    gf251_byte_lane_product_conformance,
    {
        support::install_gf251_route(Gf251GemmRoute::ByteLaneBaseline);
        gf251_product_conformance();
    }
);

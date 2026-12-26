//! Backend selection above the installed profile threshold.

#[path = "support/core_tuning.rs"]
mod support;

use gf2_core::{
    kernels::{
        ops::{popcount_route, PopcountRoute},
        select_backend_for_size,
        simd::maybe_simd,
        SelectedBackend,
    },
    tuning,
};

support::fresh_tuning_test!(
    an_installed_threshold_above_the_vector_width_moves_the_resolved_routes,
    {
        let profile = support::prepared_core_json(r#"{"bit_backend": {"simd_min_words": 16}}"#)
            .expect("test profile is valid");
        tuning::install(profile).expect("profile has not been resolved");
        assert_eq!(tuning::active().bit_backend().simd_min_words(), Some(16));

        let (route, simd) = if maybe_simd().is_some() {
            (PopcountRoute::SimdNibbleLut, SelectedBackend::Simd)
        } else {
            (PopcountRoute::Scalar, SelectedBackend::Scalar)
        };
        for words in [4, 8, 15] {
            assert_eq!(popcount_route(words), PopcountRoute::Scalar, "{words}");
            // The direct word ops keep the one-width boundary, 4 words for AVX2.
            assert_eq!(select_backend_for_size(words), simd, "{words}");
        }
        assert_eq!(popcount_route(16), route);
        assert_eq!(popcount_route(17), route);
    }
);

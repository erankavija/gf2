//! Backend selection under an installed tuning profile.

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
    an_installed_threshold_below_the_vector_width_moves_the_resolved_routes,
    {
        let profile = support::prepared_core_json(r#"{"bit_backend": {"simd_min_words": 2}}"#)
            .expect("test profile is valid");
        assert_eq!(tuning::install(profile), Ok(()));
        let bundle = maybe_simd().is_some();
        for words in 0..=5 {
            assert_eq!(
                popcount_route(words),
                if bundle && words >= 2 {
                    PopcountRoute::SimdNibbleLut
                } else {
                    PopcountRoute::Scalar
                },
                "{words} words under an installed threshold of 2"
            );
            // The direct word ops keep the one-width boundary, 4 words for AVX2.
            assert_eq!(
                select_backend_for_size(words),
                if bundle && words >= 4 {
                    SelectedBackend::Simd
                } else {
                    SelectedBackend::Scalar
                },
                "{words} words under an installed threshold of 2"
            );
        }
    }
);

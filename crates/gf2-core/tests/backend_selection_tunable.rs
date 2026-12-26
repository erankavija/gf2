//! Backend selection follows the tunable threshold.

#[path = "support/core_tuning.rs"]
mod support;

use gf2_core::{
    kernels::{
        ops::{popcount_route, PopcountRoute},
        select_backend_for_size, SelectedBackend,
    },
    tuning::{self, CoreTuning},
};

support::fresh_tuning_test!(an_omitted_threshold_derives_from_the_vector_width, {
    assert_eq!(
        CoreTuning::CONSERVATIVE.bit_backend().simd_min_words(),
        None
    );
    let prepared =
        support::prepared_core_json(r#"{"bit_backend": {}}"#).expect("test profile is valid");
    assert_eq!(
        prepared
            .section::<CoreTuning>()
            .unwrap()
            .unwrap()
            .section
            .bit_backend()
            .simd_min_words(),
        None
    );
    tuning::install(prepared).expect("profile has not been resolved");

    match gf2_kernels_simd::detect().map(|fns| fns.vector_words) {
        Some(4) => {
            assert_eq!(select_backend_for_size(3), SelectedBackend::Scalar);
            assert_eq!(select_backend_for_size(4), SelectedBackend::Simd);
            assert_eq!(popcount_route(3), PopcountRoute::Scalar);
            assert_eq!(popcount_route(4), PopcountRoute::SimdNibbleLut);
        }
        Some(words) => panic!("no expectations for vectors of {words} words"),
        None => {
            for words in [0, 1, 4, 8, 1024] {
                assert_eq!(select_backend_for_size(words), SelectedBackend::Scalar);
                assert_eq!(popcount_route(words), PopcountRoute::Scalar);
            }
        }
    }
});

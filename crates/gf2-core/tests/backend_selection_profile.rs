//! Reference thresholds and automatic direct word operations.

use gf2_core::{
    kernels::{ops::PopcountRoute, select_backend_for_size, simd::maybe_simd, SelectedBackend},
    reference::{popcount_route, BitBackend, Routes},
};

#[test]
fn a_forced_threshold_below_the_vector_width_moves_the_resolved_routes() {
    let routes = Routes::AUTOMATIC.with_bit_backend(BitBackend::SimdFrom(2));
    let bundle = maybe_simd().is_some();
    for words in 0..=5 {
        assert_eq!(
            popcount_route(routes, words),
            if bundle && words >= 2 {
                PopcountRoute::SimdNibbleLut
            } else {
                PopcountRoute::Scalar
            },
            "{words} words under a forced threshold of 2"
        );
        // The direct word ops keep the one-width boundary, 4 words for AVX2.
        assert_eq!(
            select_backend_for_size(words),
            if bundle && words >= 4 {
                SelectedBackend::Simd
            } else {
                SelectedBackend::Scalar
            },
            "{words} words under a forced threshold of 2"
        );
    }
}

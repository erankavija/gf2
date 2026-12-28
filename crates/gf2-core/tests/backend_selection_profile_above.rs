//! Reference thresholds and automatic direct word operations.

use gf2_core::{
    kernels::{ops::PopcountRoute, select_backend_for_size, simd::maybe_simd, SelectedBackend},
    reference::{popcount_route, BitBackend, Routes},
};

#[test]
fn a_forced_threshold_above_the_vector_width_moves_the_resolved_routes() {
    let routes = Routes::AUTOMATIC.with_bit_backend(BitBackend::SimdFrom(16));
    let (route, simd) = if maybe_simd().is_some() {
        (PopcountRoute::SimdNibbleLut, SelectedBackend::Simd)
    } else {
        (PopcountRoute::Scalar, SelectedBackend::Scalar)
    };
    for words in [4, 8, 15] {
        assert_eq!(
            popcount_route(routes, words),
            PopcountRoute::Scalar,
            "{words}"
        );
        // The direct word ops keep the one-width boundary, 4 words for AVX2.
        assert_eq!(select_backend_for_size(words), simd, "{words}");
    }
    assert_eq!(popcount_route(routes, 16), route);
    assert_eq!(popcount_route(routes, 17), route);
}

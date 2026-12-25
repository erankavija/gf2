//! Backend selection with and without the `simd` feature.

use gf2_core::kernels::backend::{select_backend_for_size, SelectedBackend};

/// Whether this build and host route bit ops to the kernel bundle at all.
fn routes_to_simd() -> bool {
    #[cfg(feature = "simd")]
    return gf2_core::kernels::simd::maybe_simd().is_some();
    #[cfg(not(feature = "simd"))]
    false
}

/// The backend of a buffer at or above the threshold.
fn routed_backend() -> SelectedBackend {
    if routes_to_simd() {
        SelectedBackend::Simd
    } else {
        SelectedBackend::Scalar
    }
}

#[test]
fn test_backend_selection_small_buffers() {
    // Every vector width is at least four words.
    for words in [0, 1, 3] {
        assert_eq!(
            select_backend_for_size(words),
            SelectedBackend::Scalar,
            "{words}"
        );
    }
}

#[test]
fn test_backend_selection_threshold() {
    // The threshold is one vector width, four words for AVX2.
    let expected = routed_backend();
    assert_eq!(select_backend_for_size(4), expected);
}

#[test]
fn test_backend_selection_large_buffers() {
    let expected = routed_backend();
    for words in [16, 256, 1024] {
        assert_eq!(select_backend_for_size(words), expected, "{words}");
    }
}

#[test]
#[cfg(feature = "simd")]
fn test_simd_backend_availability() {
    use gf2_core::kernels::simd::maybe_simd;
    use gf2_core::kernels::Backend;

    let backend = gf2_kernels_simd::contract::require_detected("avx2", maybe_simd());
    assert!(!backend.name().is_empty());
}

#[test]
fn test_operations_work_with_selected_backend() {
    use gf2_core::kernels::ops::{and_inplace, not_inplace, or_inplace, popcount, xor_inplace};

    let mut dst = vec![0xFFFFFFFFFFFFFFFFu64; 4];
    let src = vec![0x0F0F0F0F0F0F0F0Fu64; 4];
    xor_inplace(&mut dst, &src);
    assert_eq!(dst, vec![0xF0F0F0F0F0F0F0F0u64; 4]);

    let mut dst = vec![0xFFFFFFFFFFFFFFFFu64; 64];
    let src = vec![0x5555555555555555u64; 64];

    and_inplace(&mut dst, &src);
    assert_eq!(dst, vec![0x5555555555555555u64; 64]);

    or_inplace(&mut dst, &vec![0xAAAAAAAAAAAAAAAAu64; 64]);
    assert_eq!(dst, vec![0xFFFFFFFFFFFFFFFFu64; 64]);

    not_inplace(&mut dst);
    assert_eq!(dst, vec![0x0000000000000000u64; 64]);

    let count = popcount(&vec![0xFFFFFFFFFFFFFFFFu64; 64]);
    assert_eq!(count, 64 * 64);
}

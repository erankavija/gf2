//! Backend selection with and without the `simd` feature.

use gf2_core::kernels::backend::select_backend_for_size;

/// Whether this build and host route bit ops to the kernel bundle at all.
fn routes_to_simd() -> bool {
    #[cfg(feature = "simd")]
    return gf2_core::kernels::simd::maybe_simd().is_some();
    #[cfg(not(feature = "simd"))]
    false
}

#[test]
fn test_backend_selection_small_buffers() {
    // Every vector width is at least four words.
    for words in [0, 1, 3] {
        assert_eq!(select_backend_for_size(words).name(), "scalar", "{words}");
    }
}

#[test]
fn test_backend_selection_threshold() {
    // The threshold is one vector width, four words for AVX2.
    let expected = if routes_to_simd() { "simd" } else { "scalar" };
    assert_eq!(select_backend_for_size(4).name(), expected);
}

#[test]
fn test_backend_selection_large_buffers() {
    let expected = if routes_to_simd() { "simd" } else { "scalar" };
    for words in [16, 256, 1024] {
        assert_eq!(select_backend_for_size(words).name(), expected, "{words}");
    }
}

#[test]
#[cfg(feature = "simd")]
fn test_simd_backend_availability() {
    use gf2_core::kernels::simd::maybe_simd;
    use gf2_core::kernels::Backend;

    let simd = maybe_simd();

    if let Some(backend) = simd {
        println!("SIMD backend available: {}", backend.name());
        assert!(!backend.name().is_empty());
    } else {
        println!("SIMD backend not available (CPU doesn't support required instructions)");
    }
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

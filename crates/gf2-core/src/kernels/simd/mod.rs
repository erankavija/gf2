//! [`Backend`] over the AVX2 kernels of `gf2-kernels-simd`, selected by
//! runtime CPU detection.

use crate::kernels::Backend;
use std::sync::LazyLock;

/// [`Backend`] over the safe function bundle that `gf2-kernels-simd` detects.
#[derive(Copy, Clone)]
pub struct SimdBackend {
    pub(in crate::kernels) fns: gf2_kernels_simd::LogicalFns,
    name: &'static str,
}

impl SimdBackend {
    /// Returns the backend for the current CPU, or `None` if it lacks the
    /// required SIMD instructions.
    pub fn detect() -> Option<Self> {
        gf2_kernels_simd::detect().map(|fns| SimdBackend { fns, name: "avx2" })
    }
}

/// The SIMD threshold in words of the `resolve_*` functions: the installed
/// `bit_backend.simd_min_words` value, otherwise the selected bundle's vector
/// width.
fn resolve_threshold(simd_min_words: Option<usize>, fns: &gf2_kernels_simd::LogicalFns) -> usize {
    simd_min_words.unwrap_or(fns.vector_words)
}

impl Backend for SimdBackend {
    fn name(&self) -> &'static str {
        self.name
    }

    fn and(&self, dst: &mut [u64], src: &[u64]) {
        (self.fns.and_fn)(dst, src)
    }

    fn or(&self, dst: &mut [u64], src: &[u64]) {
        (self.fns.or_fn)(dst, src)
    }

    fn xor(&self, dst: &mut [u64], src: &[u64]) {
        (self.fns.xor_fn)(dst, src)
    }

    fn not(&self, buf: &mut [u64]) {
        (self.fns.not_fn)(buf)
    }

    fn popcount(&self, buf: &[u64]) -> u64 {
        (self.fns.popcnt_fn)(buf)
    }

    // Single-word operations keep the trait's scalar defaults.
}

/// The detected backend and the threshold of the `resolve_*` functions,
/// which is `usize::MAX` without a backend.
struct Routing {
    min_words: usize,
    backend: Option<SimdBackend>,
}

impl Routing {
    /// The backend a `resolve_*` function binds for `words` words: none below
    /// the threshold or without a detected backend.
    #[inline]
    fn bind(&self, words: usize) -> Option<&SimdBackend> {
        self.backend.as_ref().filter(|_| words >= self.min_words)
    }
}

/// Global SIMD backend instance, lazily initialized on first access. The
/// initialization reads the process tuning's `bit_backend.simd_min_words`
/// once, which resolves process tuning on every host.
static SIMD_BACKEND: LazyLock<Routing> = LazyLock::new(|| {
    let simd_min_words = crate::tuning::active().bit_backend().simd_min_words();
    let backend = SimdBackend::detect();
    let min_words = match &backend {
        Some(simd) => resolve_threshold(simd_min_words, &simd.fns),
        None => usize::MAX,
    };
    Routing { min_words, backend }
});

/// Get the SIMD backend if available.
///
/// The first call, or the first `resolve_*` call of
/// [`ops`](crate::kernels::ops), reads `bit_backend.simd_min_words` from
/// process tuning, which freezes it: a later [`crate::tuning::install`] fails with
/// [`AlreadyResolved`](crate::tuning::AlreadyResolved), its
/// `first_resolution.cause` being
/// [`ResolutionCause::FirstAccess`](crate::tuning::ResolutionCause::FirstAccess).
#[inline]
pub fn maybe_simd() -> Option<&'static SimdBackend> {
    SIMD_BACKEND.backend.as_ref()
}

/// The backend that a `resolve_*` function binds for `words` words.
#[inline]
pub(crate) fn simd_for(words: usize) -> Option<&'static SimdBackend> {
    SIMD_BACKEND.bind(words)
}

// The GF(2^m) accessors below expose `crate::simd`, which is `pub(crate)` and
// owns the kernel detection state, to external test crates.

/// GF(2^m) batch kernel bundle; `None` on hosts lacking AVX2, VPCLMULQDQ,
/// PCLMULQDQ or SSE4.1.
#[inline]
pub fn maybe_gf2m_batch() -> Option<&'static gf2_kernels_simd::gf2m_batch::Gf2mBatchFns> {
    crate::simd::maybe_gf2m_batch()
}

/// GF(2^m) panelized GEMM kernel bundle, under the host requirements of
/// [`maybe_gf2m_batch`].
#[inline]
pub fn maybe_gf2m_gemm() -> Option<&'static gf2_kernels_simd::gf2m_gemm::Gf2mGemmFns> {
    crate::simd::maybe_gf2m_gemm()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_simd_backend_detection() {
        let backend = SimdBackend::detect();

        if let Some(backend) = backend {
            println!("SIMD backend available: {}", backend.name());
            assert!(!backend.name().is_empty());
        } else {
            println!("SIMD backend not available on this CPU");
        }
    }

    #[test]
    fn an_absent_backend_binds_the_scalar_route_at_every_length() {
        let routing = Routing {
            min_words: usize::MAX,
            backend: None,
        };
        for words in [0, 1, 4, usize::MAX] {
            assert!(routing.bind(words).is_none(), "{words}");
        }
    }

    #[test]
    fn an_override_replaces_the_vector_width() {
        let simd = gf2_kernels_simd::contract::require_detected("avx2", maybe_simd());
        assert_eq!(resolve_threshold(Some(16), &simd.fns), 16);
        assert_eq!(resolve_threshold(Some(0), &simd.fns), 0);
        assert_eq!(resolve_threshold(None, &simd.fns), simd.fns.vector_words);
    }

    #[test]
    fn test_simd_backend_implements_trait() {
        let backend = gf2_kernels_simd::contract::require_detected("avx2", maybe_simd());
        assert!(!backend.name().is_empty());
    }
}

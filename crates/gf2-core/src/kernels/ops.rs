//! Slice operations with scalar and SIMD backends. The word operations route
//! at the structural thresholds of
//! [`select_backend_for_size`](crate::kernels::select_backend_for_size); the
//! `resolve_*` functions bind SIMD from one detected vector width.
//! Byte XOR shares the dispatch of [`Gf2mField::gf256_axpy`](crate::gf2m::Gf2mField::gf256_axpy).

use crate::kernels::backend::{structural_fns, BIT_OP_VECTOR_WORDS, NOT_MIN_WORDS};
#[cfg(feature = "simd")]
use crate::reference::BitBackend;
use crate::reference::{Choices, Ordinary};

#[cfg(test)]
std::thread_local! {
    /// Portable kernels bound by the `resolve_*` and `bind_*` functions.
    pub(crate) static SCALAR_BINDINGS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// SIMD kernels bound by the same functions.
    pub(crate) static SIMD_BINDINGS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The kernel-bundle entry `simd` picks when [`resolve_simd`] binds the
/// bundle, otherwise `scalar`.
#[inline]
fn resolve<F>(
    choice: impl Choices,
    word_len: usize,
    simd: fn(&gf2_kernels_simd::LogicalFns) -> F,
    scalar: F,
) -> F {
    resolve_simd(choice, word_len, simd).unwrap_or(scalar)
}

/// The SIMD entry `simd` picks, or `None` below the threshold or without a
/// detected bundle. The ordinary threshold is one vector width.
#[inline]
#[cfg_attr(not(feature = "simd"), allow(unused_variables))]
fn resolve_simd<F>(
    choice: impl Choices,
    word_len: usize,
    simd: fn(&gf2_kernels_simd::LogicalFns) -> F,
) -> Option<F> {
    #[cfg(feature = "simd")]
    if let Some(fns) = match choice.routes().bit_backend {
        BitBackend::Automatic => crate::kernels::simd::simd_for(word_len).map(|bound| &bound.fns),
        BitBackend::SimdFrom(words) if word_len >= words => crate::simd::maybe_simd(),
        BitBackend::Scalar | BitBackend::SimdFrom(_) => None,
    } {
        #[cfg(test)]
        SIMD_BINDINGS.set(SIMD_BINDINGS.get() + 1);
        return Some(simd(fns));
    }
    #[cfg(test)]
    SCALAR_BINDINGS.set(SCALAR_BINDINGS.get() + 1);
    None
}

/// Vector width used by the row kernels at this stride, in words.
pub(crate) fn bind_vector_words(choice: impl Choices, word_len: usize) -> usize {
    resolve(choice, word_len, |fns| fns.vector_words, 1)
}

/// In-place XOR resolved by [`resolve_xor_inplace`] for one word width, so a
/// loop over rows of that width selects the backend once.
pub type XorInplaceFn = fn(&mut [u64], &[u64]);

#[inline]
fn scalar_xor_inplace(dst: &mut [u64], src: &[u64]) {
    debug_assert_eq!(
        dst.len(),
        src.len(),
        "xor_inplace: dst and src must have same length"
    );

    crate::kernels::Backend::xor(&crate::kernels::scalar::SCALAR_BACKEND, dst, src);
}

/// Returns the XOR for `word_len`-word rows: the detected SIMD
/// `LogicalFns::xor_fn` from the SIMD threshold, otherwise the scalar
/// backend's. The threshold is one detected vector width.
#[inline]
pub fn resolve_xor_inplace(word_len: usize) -> XorInplaceFn {
    bind_xor_inplace(Ordinary, word_len)
}

/// [`resolve_xor_inplace`] under the choices of one call.
#[inline]
pub(crate) fn bind_xor_inplace(choice: impl Choices, word_len: usize) -> XorInplaceFn {
    resolve(choice, word_len, |fns| fns.xor_fn, scalar_xor_inplace)
}

/// Multi-source XOR resolved by [`resolve_xor_sources`]:
/// `dst[i] ^= s₀[i] ^ s₁[i] ^ …` over the shortest of `dst` and the sources,
/// with one load and store of `dst` per eight sources.
pub type XorSourcesFn = fn(&mut [u64], &[&[u64]]);

/// Returns the multi-source XOR for `word_len`-word rows: the detected SIMD
/// `LogicalFns::xor_sources_fn` at the threshold of [`resolve_xor_inplace`],
/// otherwise the scalar loop.
#[inline]
pub fn resolve_xor_sources(word_len: usize) -> XorSourcesFn {
    bind_xor_sources(Ordinary, word_len)
}

/// [`resolve_xor_sources`] under the choices of one call.
#[inline]
pub(crate) fn bind_xor_sources(choice: impl Choices, word_len: usize) -> XorSourcesFn {
    resolve(
        choice,
        word_len,
        |fns| fns.xor_sources_fn,
        gf2_kernels_simd::xor_sources_scalar,
    )
}

/// Resolves a grouped product update at the same stride as the table build.
pub(crate) fn bind_xor_product_rows(
    choice: impl Choices,
    word_len: usize,
) -> gf2_kernels_simd::XorProductRowsFn {
    resolve(
        choice,
        word_len,
        |fns| fns.xor_product_rows_fn,
        gf2_kernels_simd::xor_product_rows_scalar,
    )
}

/// The SIMD table-extension kernel for `word_len`-word table rows, at the
/// threshold of [`resolve_xor_inplace`], or `None` below it. A loop over
/// extensions resolves once and passes the result to [`extend_table_rows`].
#[inline]
pub(crate) fn extend_table_kernel(
    choice: impl Choices,
    word_len: usize,
) -> Option<gf2_kernels_simd::ExtendTableRowsFn> {
    resolve_simd(choice, word_len, |fns| fns.extend_table_rows_fn)
}

/// Extends a table with the `kernel` from [`extend_table_kernel`]. Without one
/// the portable loop is called directly and inlines into the caller.
#[inline(always)]
pub(crate) fn extend_table_rows(
    kernel: Option<gf2_kernels_simd::ExtendTableRowsFn>,
    table: &mut [u64],
    table_stride: usize,
    bit: usize,
    pivot: &[u64],
) {
    match kernel {
        Some(kernel) => kernel(table, table_stride, bit, pivot),
        None => gf2_kernels_simd::extend_table_rows_scalar(table, table_stride, bit, pivot),
    }
}

/// Returns the [`gf2_kernels_simd::XorTableRowsFn`] for `word_len`-word rows
/// at the threshold of [`resolve_xor_inplace`]. The pivot window and XOR
/// suffix have independent starts, and table entries may have a padded stride.
#[inline]
pub fn resolve_xor_table_rows(word_len: usize) -> gf2_kernels_simd::XorTableRowsFn {
    bind_xor_table_rows(Ordinary, word_len)
}

/// [`resolve_xor_table_rows`] under the choices of one call.
#[inline]
pub(crate) fn bind_xor_table_rows(
    choice: impl Choices,
    word_len: usize,
) -> gf2_kernels_simd::XorTableRowsFn {
    resolve(
        choice,
        word_len,
        |fns| fns.xor_table_rows_fn,
        gf2_kernels_simd::xor_table_rows_scalar,
    )
}

/// Returns the [`gf2_kernels_simd::XorTableRowsIndexedFn`] for
/// `word_len`-word rows at the threshold of [`resolve_xor_inplace`].
#[inline]
pub fn resolve_xor_table_rows_indexed(word_len: usize) -> gf2_kernels_simd::XorTableRowsIndexedFn {
    bind_xor_table_rows_indexed(Ordinary, word_len)
}

/// [`resolve_xor_table_rows_indexed`] under the choices of one call.
#[inline]
pub(crate) fn bind_xor_table_rows_indexed(
    choice: impl Choices,
    word_len: usize,
) -> gf2_kernels_simd::XorTableRowsIndexedFn {
    resolve(
        choice,
        word_len,
        |fns| fns.xor_table_rows_indexed_fn,
        gf2_kernels_simd::xor_table_rows_indexed_scalar,
    )
}

/// Returns the [`gf2_kernels_simd::XorTableRowsAccumulateFn`] for
/// `word_len`-word rows at the threshold of [`resolve_xor_inplace`].
#[inline]
pub fn resolve_xor_table_rows_accumulate(
    word_len: usize,
) -> gf2_kernels_simd::XorTableRowsAccumulateFn {
    bind_xor_table_rows_accumulate(Ordinary, word_len)
}

/// [`resolve_xor_table_rows_accumulate`] under the choices of one call.
#[inline]
pub(crate) fn bind_xor_table_rows_accumulate(
    choice: impl Choices,
    word_len: usize,
) -> gf2_kernels_simd::XorTableRowsAccumulateFn {
    resolve(
        choice,
        word_len,
        |fns| fns.xor_table_rows_accumulate_fn,
        gf2_kernels_simd::xor_table_rows_accumulate_scalar,
    )
}

/// Performs bitwise XOR: dst\[i\] ^= src\[i\] for all i.
///
/// # Panics
///
/// Panics in debug mode if slices have different lengths.
#[inline]
pub fn xor_inplace(dst: &mut [u64], src: &[u64]) {
    debug_assert_eq!(
        dst.len(),
        src.len(),
        "xor_inplace: dst and src must have same length"
    );

    structural_xor(dst.len())(dst, src);
}

/// The single-call path does not resolve or freeze process tuning.
#[inline]
pub(crate) fn structural_xor(word_len: usize) -> XorInplaceFn {
    if let Some(fns) = structural_fns(word_len, BIT_OP_VECTOR_WORDS) {
        return fns.xor_fn;
    }
    scalar_xor_inplace
}

/// XORs each byte of `src` into the corresponding byte of `dst` in linear
/// time. Both slices may start at arbitrary byte offsets.
///
/// # Panics
///
/// Panics if the slice lengths differ.
#[inline]
pub fn xor_bytes_inplace(dst: &mut [u8], src: &[u8]) {
    xor_bytes_kernel()(dst, src);
}

/// Binds [`xor_bytes_inplace`] once for byte regions of any length and alignment.
/// The returned function runs in linear time and panics if the lengths differ.
#[inline]
pub fn xor_bytes_kernel() -> gf2_kernels_simd::gf256_region::XorFn {
    crate::gf256_region(false).xor_fn
}

/// Performs bitwise AND: dst\[i\] &= src\[i\] for all i.
///
/// # Panics
///
/// Panics in debug mode if slices have different lengths.
#[inline]
pub fn and_inplace(dst: &mut [u64], src: &[u64]) {
    debug_assert_eq!(
        dst.len(),
        src.len(),
        "and_inplace: dst and src must have same length"
    );

    use crate::kernels::Backend;

    if let Some(fns) = structural_fns(dst.len(), BIT_OP_VECTOR_WORDS) {
        return (fns.and_fn)(dst, src);
    }
    crate::kernels::scalar::SCALAR_BACKEND.and(dst, src);
}

/// Performs bitwise OR: dst\[i\] |= src\[i\] for all i.
///
/// # Panics
///
/// Panics in debug mode if slices have different lengths.
#[inline]
pub fn or_inplace(dst: &mut [u64], src: &[u64]) {
    debug_assert_eq!(
        dst.len(),
        src.len(),
        "or_inplace: dst and src must have same length"
    );

    use crate::kernels::Backend;

    if let Some(fns) = structural_fns(dst.len(), BIT_OP_VECTOR_WORDS) {
        return (fns.or_fn)(dst, src);
    }
    crate::kernels::scalar::SCALAR_BACKEND.or(dst, src);
}

/// Performs bitwise NOT: buf\[i\] = !buf\[i\] for all i. It routes to SIMD
/// at twice the threshold of the other ops, see
/// [`select_backend_for_size`](crate::kernels::select_backend_for_size).
#[inline]
pub fn not_inplace(buf: &mut [u64]) {
    use crate::kernels::Backend;

    if let Some(fns) = structural_fns(buf.len(), NOT_MIN_WORDS) {
        return (fns.not_fn)(buf);
    }
    crate::kernels::scalar::SCALAR_BACKEND.not(buf);
}

/// Route [`resolve_popcount`] and [`resolve_and_popcount`] take for a width,
/// reported by [`popcount_route`] and [`and_popcount_route`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PopcountRoute {
    /// The scalar backend's portable count, which every width below the
    /// bit-backend SIMD threshold retains and which a host without the kernel
    /// bundle takes at every width.
    Scalar,
    /// Every vector through a `VPSHUFB` nibble lookup summed by `VPSADBW`.
    SimdNibbleLut,
}

impl PopcountRoute {
    /// A stable lowercase name for provenance records.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Scalar => "scalar",
            Self::SimdNibbleLut => "simd-nibble-lut",
        }
    }
}

/// Reports the route [`resolve_popcount`] takes for `word_len` words:
/// [`PopcountRoute::Scalar`] below its SIMD threshold and on a host without
/// the kernel bundle.
#[must_use]
pub fn popcount_route(word_len: usize) -> PopcountRoute {
    popcount_route_dispatch(Ordinary, word_len)
}

pub(crate) fn popcount_route_dispatch(choice: impl Choices, words: usize) -> PopcountRoute {
    resolve(
        choice,
        words,
        |_| PopcountRoute::SimdNibbleLut,
        PopcountRoute::Scalar,
    )
}

/// Reports the route [`resolve_and_popcount`] takes for `word_len` words,
/// which is the route [`popcount_route`] reports.
#[must_use]
pub fn and_popcount_route(word_len: usize) -> PopcountRoute {
    popcount_route(word_len)
}

/// Population count resolved by [`resolve_popcount`] for one word width.
pub type PopcountFn = fn(&[u64]) -> u64;

/// Fused AND-population-count resolved by [`resolve_and_popcount`] for one
/// word width.
pub type AndPopcountFn = fn(&[u64], &[u64]) -> u64;

#[inline]
fn scalar_popcount(buf: &[u64]) -> u64 {
    crate::kernels::Backend::popcount(&crate::kernels::scalar::SCALAR_BACKEND, buf)
}

#[inline]
fn scalar_and_popcount(lhs: &[u64], rhs: &[u64]) -> u64 {
    lhs.iter()
        .zip(rhs)
        .map(|(left, right)| u64::from((left & right).count_ones()))
        .sum()
}

/// Returns the population count for `word_len` words: `LogicalFns::popcnt_fn`,
/// a per-vector `VPSHUFB` nibble lookup, at and above the threshold of
/// [`resolve_xor_inplace`] when the kernel bundle is available, otherwise the
/// scalar backend's count.
#[inline]
pub fn resolve_popcount(word_len: usize) -> PopcountFn {
    bind_popcount(Ordinary, word_len)
}

/// [`resolve_popcount`] under the choices of one call.
#[inline]
pub(crate) fn bind_popcount(choice: impl Choices, word_len: usize) -> PopcountFn {
    resolve(choice, word_len, |fns| fns.popcnt_fn, scalar_popcount)
}

/// Returns the count of `lhs & rhs` for `word_len` words, computed without
/// materializing the AND: `LogicalFns::and_popcnt_fn` at and above the
/// threshold of [`resolve_xor_inplace`] when the kernel bundle is available,
/// otherwise a scalar fused count. The count covers the shorter of the two slices.
#[inline]
pub fn resolve_and_popcount(word_len: usize) -> AndPopcountFn {
    bind_and_popcount(Ordinary, word_len)
}

/// [`resolve_and_popcount`] under the choices of one call.
#[inline]
pub(crate) fn bind_and_popcount(choice: impl Choices, word_len: usize) -> AndPopcountFn {
    resolve(
        choice,
        word_len,
        |fns| fns.and_popcnt_fn,
        scalar_and_popcount,
    )
}

/// Counts the number of set bits across all words.
#[inline]
pub fn popcount(buf: &[u64]) -> u64 {
    use crate::kernels::Backend;

    if let Some(fns) = structural_fns(buf.len(), BIT_OP_VECTOR_WORDS) {
        return (fns.popcnt_fn)(buf);
    }
    crate::kernels::scalar::SCALAR_BACKEND.popcount(buf)
}

/// Counts the set bits of `lhs & rhs` over the shorter slice.
#[inline]
pub fn and_popcount(lhs: &[u64], rhs: &[u64]) -> u64 {
    if let Some(fns) = structural_fns(lhs.len().min(rhs.len()), BIT_OP_VECTOR_WORDS) {
        return (fns.and_popcnt_fn)(lhs, rhs);
    }
    scalar_and_popcount(lhs, rhs)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Eight-word rows resolve to the detected kernel when the resolved route is
    /// SIMD, otherwise to the portable update.
    #[test]
    fn resolve_xor_table_rows_selects_the_detected_kernel() {
        let simd = popcount_route(8) != PopcountRoute::Scalar;
        let expected = match (simd, gf2_kernels_simd::detect()) {
            (true, Some(fns)) => fns.xor_table_rows_fn,
            _ => gf2_kernels_simd::xor_table_rows_scalar,
        };
        assert!(std::ptr::fn_addr_eq(resolve_xor_table_rows(8), expected));
    }

    #[test]
    fn test_xor_inplace_basic() {
        let mut dst = vec![0xFF, 0x00];
        let src = vec![0x0F, 0xF0];
        xor_inplace(&mut dst, &src);
        assert_eq!(dst, vec![0xF0, 0xF0]);
    }

    #[test]
    fn test_xor_inplace_identical() {
        let mut dst = vec![0xAAAAAAAAAAAAAAAAu64, 0x5555555555555555u64];
        let src = vec![0xAAAAAAAAAAAAAAAAu64, 0x5555555555555555u64];
        xor_inplace(&mut dst, &src);
        assert_eq!(dst, vec![0, 0]);
    }

    #[test]
    fn test_xor_inplace_empty() {
        let mut dst: Vec<u64> = vec![];
        let src: Vec<u64> = vec![];
        xor_inplace(&mut dst, &src);
        assert_eq!(dst.len(), 0);
    }

    #[test]
    fn test_xor_inplace_single_word() {
        let mut dst = vec![0xFFFFFFFFFFFFFFFFu64];
        let src = vec![0x0F0F0F0F0F0F0F0Fu64];
        xor_inplace(&mut dst, &src);
        assert_eq!(dst, vec![0xF0F0F0F0F0F0F0F0u64]);
    }

    #[test]
    fn test_xor_inplace_large_buffer() {
        let mut dst = vec![0xAAAAAAAAAAAAAAAAu64; 256];
        let src = vec![0x5555555555555555u64; 256];
        xor_inplace(&mut dst, &src);
        assert_eq!(dst, vec![0xFFFFFFFFFFFFFFFFu64; 256]);
    }

    #[test]
    #[should_panic(expected = "xor_inplace: dst and src must have same length")]
    #[cfg(debug_assertions)]
    fn test_xor_inplace_length_mismatch_panics() {
        let mut dst = vec![0xFF];
        let src = vec![0x0F, 0xF0];
        xor_inplace(&mut dst, &src);
    }

    #[test]
    fn test_and_inplace_basic() {
        let mut dst = vec![0xFF, 0xFF];
        let src = vec![0x0F, 0xF0];
        and_inplace(&mut dst, &src);
        assert_eq!(dst, vec![0x0F, 0xF0]);
    }

    #[test]
    fn test_and_inplace_large_buffer() {
        let mut dst = vec![0xFFFFFFFFFFFFFFFFu64; 256];
        let src = vec![0x5555555555555555u64; 256];
        and_inplace(&mut dst, &src);
        assert_eq!(dst, vec![0x5555555555555555u64; 256]);
    }

    #[test]
    fn test_or_inplace_basic() {
        let mut dst = vec![0xF0, 0x0F];
        let src = vec![0x0F, 0xF0];
        or_inplace(&mut dst, &src);
        assert_eq!(dst, vec![0xFF, 0xFF]);
    }

    #[test]
    fn test_or_inplace_large_buffer() {
        let mut dst = vec![0xAAAAAAAAAAAAAAAAu64; 256];
        let src = vec![0x5555555555555555u64; 256];
        or_inplace(&mut dst, &src);
        assert_eq!(dst, vec![0xFFFFFFFFFFFFFFFFu64; 256]);
    }

    #[test]
    fn test_not_inplace_basic() {
        let mut buf = vec![0xFFFFFFFFFFFFFFFFu64, 0x0000000000000000u64];
        not_inplace(&mut buf);
        assert_eq!(buf, vec![0x0000000000000000u64, 0xFFFFFFFFFFFFFFFFu64]);
    }

    #[test]
    fn test_not_inplace_large_buffer() {
        let mut buf = vec![0xAAAAAAAAAAAAAAAAu64; 256];
        not_inplace(&mut buf);
        assert_eq!(buf, vec![0x5555555555555555u64; 256]);
    }

    #[test]
    fn test_not_inplace_empty() {
        let mut buf: Vec<u64> = vec![];
        not_inplace(&mut buf);
        assert_eq!(buf.len(), 0);
    }

    #[test]
    fn test_popcount_basic() {
        let buf = vec![0xFFu64, 0xF0F0F0F0F0F0F0F0u64];
        let count = popcount(&buf);
        assert_eq!(count, 8 + 32);
    }

    #[test]
    fn test_popcount_empty() {
        let buf: Vec<u64> = vec![];
        let count = popcount(&buf);
        assert_eq!(count, 0);
    }

    #[test]
    fn test_popcount_large_buffer() {
        let buf = vec![0xFFFFFFFFFFFFFFFFu64; 256];
        let count = popcount(&buf);
        assert_eq!(count, 64 * 256);
    }

    #[test]
    fn test_popcount_zeros() {
        let buf = vec![0u64; 100];
        let count = popcount(&buf);
        assert_eq!(count, 0);
    }

    /// Equivalence on both sides of the routed thresholds under
    /// `@/inv/backend-behavioral-equivalence`.
    mod threshold_equivalence {
        use super::*;
        use crate::bench_seed::splitmix64;
        use crate::kernels::backend::contract::{assert_each, backends};
        use crate::kernels::scalar::SCALAR_BACKEND;
        use crate::kernels::Backend;
        use crate::{BitMatrix, BitVec};

        type BackendBinary = fn(&dyn Backend, &mut [u64], &[u64]);
        type BitVecBinary = fn(&mut BitVec, &BitVec);
        type WordOp = fn(u64, u64) -> u64;

        /// Structural thresholds for the binary operations and NOT. Exercise
        /// AVX2 boundaries even when the host only provides scalar kernels.
        fn thresholds() -> (usize, usize) {
            #[cfg(feature = "simd")]
            if crate::simd::maybe_simd().is_some() {
                return (BIT_OP_VECTOR_WORDS, NOT_MIN_WORDS);
            }
            (4, 8)
        }

        /// Boundary word counts and the neighbors of each threshold.
        fn word_counts() -> Vec<usize> {
            let (threshold, not_threshold) = thresholds();
            let mut counts: Vec<usize> = [threshold, not_threshold]
                .into_iter()
                .flat_map(|t| [t.saturating_sub(1), t, t + 1])
                .collect();
            counts.extend([0, 1, 63, 64, 65]);
            counts.sort_unstable();
            counts.dedup();
            counts
        }

        /// The word-boundary bit lengths and the bit lengths around each of
        /// [`word_counts`].
        fn bit_lengths() -> Vec<usize> {
            let mut lengths = vec![0, 1, 63, 64, 65];
            for words in word_counts() {
                let bits = 64 * words;
                lengths.extend([bits.saturating_sub(1), bits, bits + 1]);
            }
            lengths.sort_unstable();
            lengths.dedup();
            lengths
        }

        fn words(count: usize, seed: u64) -> Vec<u64> {
            let mut state = seed;
            (0..count).map(|_| splitmix64(&mut state)).collect()
        }

        fn scalar_binary(dst: &[u64], src: &[u64], op: BackendBinary) -> Vec<u64> {
            let mut expected = dst.to_vec();
            op(&SCALAR_BACKEND, &mut expected, src);
            expected
        }

        #[test]
        fn routed_word_ops_match_the_scalar_backend_across_both_thresholds() {
            for count in word_counts() {
                let dst = words(count, 0xA5A5_0001 ^ count as u64);
                let src = words(count, 0x5A5A_0002 ^ count as u64);
                let binary: [(&str, XorInplaceFn, BackendBinary); 4] = [
                    ("xor_inplace", xor_inplace, |b, d, s| b.xor(d, s)),
                    (
                        "resolve_xor_inplace",
                        |d, s| resolve_xor_inplace(d.len())(d, s),
                        |b, d, s| b.xor(d, s),
                    ),
                    ("and_inplace", and_inplace, |b, d, s| b.and(d, s)),
                    ("or_inplace", or_inplace, |b, d, s| b.or(d, s)),
                ];
                for (name, routed, scalar) in binary {
                    let mut got = dst.clone();
                    routed(&mut got, &src);
                    assert_eq!(
                        got,
                        scalar_binary(&dst, &src, scalar),
                        "{name}, {count} words"
                    );
                }

                let mut got = dst.clone();
                not_inplace(&mut got);
                let mut expected = dst.clone();
                SCALAR_BACKEND.not(&mut expected);
                assert_eq!(got, expected, "not_inplace, {count} words");

                let ones = SCALAR_BACKEND.popcount(&dst);
                assert_eq!(popcount(&dst), ones, "popcount, {count} words");
                assert_eq!(
                    resolve_popcount(count)(&dst),
                    ones,
                    "resolve_popcount, {count} words"
                );
                let and_ones = scalar_and_popcount(&dst, &src);
                assert_eq!(
                    and_popcount(&dst, &src),
                    and_ones,
                    "and_popcount, {count} words"
                );
                assert_eq!(
                    resolve_and_popcount(count)(&dst, &src),
                    and_ones,
                    "resolve_and_popcount, {count} words"
                );
            }
        }

        #[test]
        fn resolved_and_checked_row_xor_match_bitwise_updates() {
            for cols in bit_lengths() {
                let mut expected = BitMatrix::zeros(3, cols);
                for col in 0..cols {
                    expected.set(col % 3, col, true);
                }
                let mut checked = expected.clone();
                let mut reused = expected.clone();
                let xor = resolve_xor_inplace(reused.stride_words());
                for (dst, src) in [(0, 2), (2, 1), (2, 2), (1, 0)] {
                    for col in 0..cols {
                        expected.set(dst, col, expected.get(dst, col) ^ expected.get(src, col));
                    }
                    checked.row_xor(dst, src);
                    reused.row_xor_unchecked(dst, src, xor);
                    assert_eq!(checked, expected);
                    assert_eq!(reused, expected);
                }
            }
        }

        #[test]
        fn routed_multi_source_xor_matches_the_fold_across_both_thresholds() {
            for count in word_counts() {
                let dst = words(count, 0x0BAD_F00D ^ count as u64);
                for source_count in 1..=9 {
                    let owned: Vec<Vec<u64>> = (0..source_count)
                        .map(|k| words(count, 0x5EED_0000 + 64 * k as u64 + count as u64))
                        .collect();
                    let sources: Vec<&[u64]> = owned.iter().map(Vec::as_slice).collect();
                    let expected: Vec<u64> = (0..count)
                        .map(|i| sources.iter().fold(dst[i], |acc, source| acc ^ source[i]))
                        .collect();
                    let mut got = dst.clone();
                    resolve_xor_sources(count)(&mut got, &sources);
                    assert_eq!(got, expected, "{source_count} sources, {count} words");
                }
            }
        }

        #[test]
        fn every_backend_matches_the_scalar_backend_across_both_thresholds() {
            assert_each(&backends(), |backend| {
                for count in word_counts() {
                    let dst = words(count, 0xC0DE_0003 ^ count as u64);
                    let src = words(count, 0xC0DE_0004 ^ count as u64);
                    let ops: [(&str, BackendBinary); 3] = [
                        ("xor", |b, d, s| b.xor(d, s)),
                        ("and", |b, d, s| b.and(d, s)),
                        ("or", |b, d, s| b.or(d, s)),
                    ];
                    for (name, op) in ops {
                        let mut got = dst.clone();
                        op(*backend, &mut got, &src);
                        assert_eq!(
                            got,
                            scalar_binary(&dst, &src, op),
                            "{} {name}, {count} words",
                            backend.name()
                        );
                    }
                    let mut got = dst.clone();
                    backend.not(&mut got);
                    let mut expected = dst.clone();
                    SCALAR_BACKEND.not(&mut expected);
                    assert_eq!(got, expected, "{} not, {count} words", backend.name());
                    assert_eq!(
                        backend.popcount(&dst),
                        SCALAR_BACKEND.popcount(&dst),
                        "{} popcount, {count} words",
                        backend.name()
                    );
                }
            });
        }

        #[test]
        fn bitvec_ops_keep_a_zero_tail_across_the_word_boundaries_and_thresholds() {
            for len in bit_lengths() {
                let count = len.div_ceil(64);
                let a = BitVec::from_words(words(count, 0xB17_0005 ^ len as u64), len);
                let b = BitVec::from_words(words(count, 0xB17_0006 ^ len as u64), len);
                let tail = |v: &BitVec| match len % 64 {
                    0 => true,
                    used => v.words().last().is_none_or(|w| w >> used == 0),
                };
                let binary: [(&str, BitVecBinary, WordOp); 3] = [
                    ("xor", BitVec::xor_into, |x, y| x ^ y),
                    ("and", BitVec::and_into, |x, y| x & y),
                    ("or", BitVec::or_into, |x, y| x | y),
                ];
                for (name, op, word) in binary {
                    let mut got = a.clone();
                    op(&mut got, &b);
                    let expected: Vec<u64> = a
                        .words()
                        .iter()
                        .zip(b.words())
                        .map(|(&x, &y)| word(x, y))
                        .collect();
                    assert_eq!(got.words(), expected.as_slice(), "{name}, {len} bits");
                    assert!(tail(&got), "{name} tail, {len} bits");
                }
                let mut got = a.clone();
                got.not_into();
                let expected = BitVec::from_words(a.words().iter().map(|w| !w).collect(), len);
                assert_eq!(got.words(), expected.words(), "not, {len} bits");
                assert!(tail(&got), "not tail, {len} bits");
                assert_eq!(
                    a.count_ones(),
                    a.words()
                        .iter()
                        .map(|w| w.count_ones() as usize)
                        .sum::<usize>(),
                    "count_ones, {len} bits"
                );
            }
        }
    }

    #[test]
    fn extend_table_kernel_selects_the_detected_kernel() {
        let simd = popcount_route(8) != PopcountRoute::Scalar;
        match (
            simd,
            gf2_kernels_simd::detect(),
            extend_table_kernel(Ordinary, 8),
        ) {
            (true, Some(fns), Some(kernel)) => {
                assert!(std::ptr::fn_addr_eq(kernel, fns.extend_table_rows_fn))
            }
            (false, _, None) | (_, None, None) => {}
            (simd, detected, kernel) => panic!(
                "simd route {simd}, detected {}, kernel {}",
                detected.is_some(),
                kernel.is_some()
            ),
        }
    }
}

#[cfg(kani)]
mod kani_proofs {
    use super::*;

    #[kani::proof]
    #[kani::unwind(3)]
    fn xor_equivalence() {
        let len: usize = kani::any();
        kani::assume(len >= 1 && len <= 2);

        let mut dst = vec![0u64; len];
        let mut expected = vec![0u64; len];
        let mut src = vec![0u64; len];

        for i in 0..len {
            dst[i] = kani::any();
            expected[i] = dst[i];
            src[i] = kani::any();
        }

        for i in 0..len {
            expected[i] ^= src[i];
        }

        xor_inplace(&mut dst, &src);

        for i in 0..len {
            assert!(dst[i] == expected[i]);
        }
    }

    #[kani::proof]
    #[kani::unwind(3)]
    fn and_equivalence() {
        let len: usize = kani::any();
        kani::assume(len >= 1 && len <= 2);

        let mut dst = vec![0u64; len];
        let mut expected = vec![0u64; len];
        let mut src = vec![0u64; len];

        for i in 0..len {
            dst[i] = kani::any();
            expected[i] = dst[i];
            src[i] = kani::any();
        }

        for i in 0..len {
            expected[i] &= src[i];
        }

        and_inplace(&mut dst, &src);

        for i in 0..len {
            assert!(dst[i] == expected[i]);
        }
    }

    #[kani::proof]
    #[kani::unwind(3)]
    fn or_equivalence() {
        let len: usize = kani::any();
        kani::assume(len >= 1 && len <= 2);

        let mut dst = vec![0u64; len];
        let mut expected = vec![0u64; len];
        let mut src = vec![0u64; len];

        for i in 0..len {
            dst[i] = kani::any();
            expected[i] = dst[i];
            src[i] = kani::any();
        }

        for i in 0..len {
            expected[i] |= src[i];
        }

        or_inplace(&mut dst, &src);

        for i in 0..len {
            assert!(dst[i] == expected[i]);
        }
    }

    #[kani::proof]
    #[kani::unwind(3)]
    fn not_equivalence() {
        let len: usize = kani::any();
        kani::assume(len >= 1 && len <= 2);

        let mut buf = vec![0u64; len];
        let mut expected = vec![0u64; len];

        for i in 0..len {
            let v: u64 = kani::any();
            buf[i] = v;
            expected[i] = !v;
        }

        not_inplace(&mut buf);

        for i in 0..len {
            assert!(buf[i] == expected[i]);
        }
    }
}

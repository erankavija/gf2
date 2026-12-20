//! Matrix algorithms over GF(2).

mod charpoly;
pub mod gauss;
pub mod m4rm;
pub(crate) mod matmul;
pub(crate) mod ple;
pub mod rref;
#[cfg(any(test, feature = "test-support"))]
pub(crate) mod strassen;

fn alignment_bytes(width: usize) -> usize {
    if width == 1 {
        align_of::<u64>()
    } else {
        width * size_of::<u64>()
    }
}

/// The spare words cover every possible offset from a word-aligned allocation.
fn aligned_capacity(len: usize, width: usize) -> usize {
    len.checked_add(width - 1)
        .expect("aligned word buffer too large")
}

/// A vector-aligned span of `len` words. Only newly added words are zeroed.
fn aligned_words(storage: &mut Vec<u64>, len: usize, width: usize) -> &mut [u64] {
    let required = aligned_capacity(len, width);
    storage.reserve_exact(required.saturating_sub(storage.len()));
    let offset = storage.as_ptr().align_offset(alignment_bytes(width));
    if storage.len() < offset + len {
        storage.resize(offset + len, 0);
    }
    let words = &mut storage[offset..][..len];
    debug_assert_eq!(words.as_ptr().align_offset(alignment_bytes(width)), 0);
    words
}

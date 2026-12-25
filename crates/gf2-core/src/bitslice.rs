//! Immutable and mutable views of a window of bits within a `u64` word store.

use std::ops::{Bound, Range, RangeBounds};

pub(crate) fn resolve_range(range: impl RangeBounds<usize>, len: usize) -> Range<usize> {
    let start = match range.start_bound() {
        Bound::Included(&start) => start,
        Bound::Excluded(&start) => start.checked_add(1).expect("range start overflows usize"),
        Bound::Unbounded => 0,
    };
    let end = match range.end_bound() {
        Bound::Included(&end) => end.checked_add(1).expect("range end overflows usize"),
        Bound::Excluded(&end) => end,
        Bound::Unbounded => len,
    };
    assert!(
        start <= end && end <= len,
        "range out of bounds (len={len})"
    );
    start..end
}

/// Immutable view of a bit slice.
#[derive(Copy, Clone)]
pub struct BitSlice<'a> {
    pub(crate) words: &'a [u64],
    pub(crate) offset: usize, // bit offset from the start of `words`
    pub(crate) len_bits: usize,
}

impl std::fmt::Debug for BitSlice<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BitSlice")
            .field("len_bits", &self.len_bits)
            .finish_non_exhaustive()
    }
}

impl<'a> BitSlice<'a> {
    /// Length in bits.
    #[inline]
    pub fn len(&self) -> usize {
        self.len_bits
    }

    /// Whether the length is zero.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len_bits == 0
    }

    /// Bit at index `i` relative to the slice start.
    ///
    /// # Panics
    ///
    /// Panics if `i >= self.len()`.
    pub fn get(&self, i: usize) -> bool {
        assert!(i < self.len_bits, "BitSlice index out of bounds");
        let abs = self.offset + i;
        let w = abs >> 6;
        let b = abs & 63;
        ((self.words[w] >> b) & 1) != 0
    }

    /// Counts set bits in a range relative to the slice start, in time
    /// proportional to the number of words touched.
    ///
    /// # Panics
    ///
    /// Panics if the range is reversed or extends beyond the slice length.
    pub fn count_ones_range(&self, range: impl RangeBounds<usize>) -> usize {
        let range = resolve_range(range, self.len_bits);
        if range.is_empty() {
            return 0;
        }

        let start = self.offset + range.start;
        let last = self.offset + range.end - 1;
        let mut words = &self.words[start / 64..=last / 64];
        let first_mask = u64::MAX << (start % 64);
        let last_mask = u64::MAX >> (63 - last % 64);
        if let [word] = words {
            return (word & first_mask & last_mask).count_ones() as usize;
        }

        let mut count = 0;
        if first_mask != u64::MAX {
            count += (words[0] & first_mask).count_ones() as usize;
            words = &words[1..];
        }
        if last_mask != u64::MAX {
            let last_word = words.len() - 1;
            count += (words[last_word] & last_mask).count_ones() as usize;
            words = &words[..last_word];
        }
        count + crate::kernels::ops::popcount(words) as usize
    }
}

/// Mutable view of a bit slice.
pub struct BitSliceMut<'a> {
    pub(crate) words: &'a mut [u64],
    pub(crate) offset: usize,
    pub(crate) len_bits: usize,
}

impl std::fmt::Debug for BitSliceMut<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BitSliceMut")
            .field("len_bits", &self.len_bits)
            .finish_non_exhaustive()
    }
}

impl<'a> BitSliceMut<'a> {
    /// Length in bits.
    #[inline]
    pub fn len(&self) -> usize {
        self.len_bits
    }

    /// Whether the length is zero.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len_bits == 0
    }

    /// Bit at index `i` relative to the slice start.
    ///
    /// # Panics
    ///
    /// Panics if `i >= self.len()`.
    pub fn get(&self, i: usize) -> bool {
        assert!(i < self.len_bits, "BitSlice index out of bounds");
        let abs = self.offset + i;
        let w = abs >> 6;
        let b = abs & 63;
        ((self.words[w] >> b) & 1) != 0
    }

    /// Writes `bit` at index `i` relative to the slice start.
    ///
    /// # Panics
    ///
    /// Panics if `i >= self.len()`.
    pub fn set(&mut self, i: usize, bit: bool) {
        assert!(i < self.len_bits, "BitSlice index out of bounds");
        let abs = self.offset + i;
        let w = abs >> 6;
        let b = abs & 63;
        let mask = 1u64 << b;
        if bit {
            self.words[w] |= mask;
        } else {
            self.words[w] &= !mask;
        }
    }
}

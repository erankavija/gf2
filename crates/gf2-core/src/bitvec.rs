//! Core BitVec type for bit string manipulation.

use std::fmt;
use std::ops::{BitAndAssign, BitOrAssign, BitXorAssign, RangeBounds};
use std::sync::OnceLock;

/// Reverses the lowest `num_bits` bits of `x`.
#[inline]
fn reverse_bits(mut x: usize, num_bits: usize) -> usize {
    let mut result = 0;
    for _ in 0..num_bits {
        result = (result << 1) | (x & 1);
        x >>= 1;
    }
    result
}

/// Two-level popcount index behind [`BitVec::rank`] and [`BitVec::select`].
#[derive(Debug, Clone)]
struct RankSelectIndex {
    /// Cumulative popcount at each superblock (512-bit boundary)
    superblocks: Vec<usize>,
    /// Popcount within superblock for each block (64-bit boundary)
    blocks: Vec<u16>,
    /// Total popcount of the vector
    total: usize,
}

/// An owning, growable bit string backed by `Vec<u64>`.
///
/// The first rank or select query that needs the index builds it in one pass
/// over the backing words. Later queries read it without locking. Mutable
/// access to the backing words discards the index.
///
/// ## Invariants
///
/// 1. `data` stores bits in little-endian order within each word.
/// 2. Bit `i` is stored at `data[i >> 6] & (1u64 << (i & 63))`.
/// 3. Padding bits beyond `len_bits` in the last word are always zero.
/// 4. `data.len() * 64 >= len_bits`, with exactly enough words allocated.
#[derive(Debug)]
pub struct BitVec {
    data: Vec<u64>,
    len_bits: usize,
    rank_select_index: OnceLock<RankSelectIndex>,
}

impl Clone for BitVec {
    fn clone(&self) -> Self {
        Self {
            data: self.data.clone(),
            len_bits: self.len_bits,
            // The clone builds its own index on demand.
            rank_select_index: OnceLock::new(),
        }
    }
}

impl PartialEq for BitVec {
    fn eq(&self, other: &Self) -> bool {
        self.len_bits == other.len_bits && self.data == other.data
    }
}

impl Eq for BitVec {}

/// Reads the 64 packed bits of `words` starting at bit `offset`, bit $j$ of
/// the result carrying bit `offset + j`.
///
/// Bits past the end of `words` read as zero, the zero tail padding a packed
/// buffer maintains.
#[inline]
pub fn packed_window(words: &[u64], offset: usize) -> u64 {
    let word = offset / 64;
    let bit = offset % 64;
    let low = words.get(word).copied().unwrap_or(0) >> bit;
    let high = if bit == 0 {
        0
    } else {
        words.get(word + 1).copied().unwrap_or(0) << (64 - bit)
    };
    low | high
}

/// Copies a little-endian bit run between word slices, preserving surrounding bits.
///
/// # Panics
///
/// Panics if either range exceeds the corresponding word slice.
///
/// # Complexity
///
/// Copies $O(1 + \lceil \mathrm{len}/64 \rceil)$ words.
#[inline]
pub fn copy_packed_bits(
    data: &mut [u64],
    offset: usize,
    source: &[u64],
    source_offset: usize,
    len_bits: usize,
) {
    assert!(offset
        .checked_add(len_bits)
        .is_some_and(|end| end.div_ceil(64) <= data.len()));
    assert!(source_offset
        .checked_add(len_bits)
        .is_some_and(|end| end.div_ceil(64) <= source.len()));
    if len_bits == 0 {
        return;
    }
    write_run(data, offset, len_bits, source, source_offset);
}

#[inline]
fn write_run(
    data: &mut [u64],
    offset: usize,
    len_bits: usize,
    source: &[u64],
    source_offset: usize,
) {
    let mut done = 0;
    let lead = offset % 64;
    if lead != 0 {
        let count = (64 - lead).min(len_bits);
        let mask = (u64::MAX >> (64 - count)) << lead;
        let target = &mut data[offset / 64];
        *target = (*target & !mask) | ((packed_window(source, source_offset) << lead) & mask);
        done = count;
    }

    let first = (offset + done) / 64;
    let whole = (len_bits - done) / 64;
    let start = source_offset + done;
    let (word, shift) = (start / 64, start % 64);
    let body = &mut data[first..first + whole];
    if shift == 0 {
        body.copy_from_slice(&source[word..word + whole]);
    } else {
        // Every body word but possibly the last has its high part in the
        // next source word; past the source that part is zero padding.
        let paired = whole.min(source.len().saturating_sub(word + 1));
        for (target, pair) in body[..paired].iter_mut().zip(source[word..].windows(2)) {
            *target = (pair[0] >> shift) | (pair[1] << (64 - shift));
        }
        for (index, target) in body.iter_mut().enumerate().skip(paired) {
            *target = source[word + index] >> shift;
        }
    }
    done += whole * 64;

    let rest = len_bits - done;
    if rest != 0 {
        let mask = (1u64 << rest) - 1;
        let target = &mut data[(offset + done) / 64];
        *target = (*target & !mask) | (packed_window(source, source_offset + done) & mask);
    }
}

/// Out of line, so inlined writers keep only the emptiness test of [`BitVec::words_mut`].
#[cold]
#[inline(never)]
fn discard_index(index: &mut OnceLock<RankSelectIndex>) {
    drop(index.take());
}

impl BitVec {
    /// Creates an empty `BitVec`.
    pub fn new() -> Self {
        Self {
            data: Vec::new(),
            len_bits: 0,
            rank_select_index: OnceLock::new(),
        }
    }

    /// Creates a `BitVec` with at least the specified bit capacity.
    pub fn with_capacity(bits: usize) -> Self {
        let words = bits.div_ceil(64);
        Self {
            data: Vec::with_capacity(words),
            len_bits: 0,
            rank_select_index: OnceLock::new(),
        }
    }

    /// Creates a `BitVec` with `len` bits, all initialized to zero.
    pub fn zeros(len: usize) -> Self {
        let num_words = len.div_ceil(64);
        Self {
            data: vec![0u64; num_words],
            len_bits: len,
            rank_select_index: OnceLock::new(),
        }
    }

    /// Creates a `BitVec` with `len` bits, all initialized to one.
    pub fn ones(len: usize) -> Self {
        if len == 0 {
            return Self {
                data: Vec::new(),
                len_bits: 0,
                rank_select_index: OnceLock::new(),
            };
        }

        let num_words = len.div_ceil(64);
        let mut data = vec![u64::MAX; num_words];

        let used_bits = len % 64;
        if used_bits != 0 {
            let mask = (1u64 << used_bits) - 1;
            data[num_words - 1] = mask;
        }

        Self {
            data,
            len_bits: len,
            rank_select_index: OnceLock::new(),
        }
    }

    /// Creates a `BitVec` from raw word data with specified bit length.
    ///
    /// Words beyond `len_bits.div_ceil(64)` are discarded and bits at or
    /// above `len_bits` in the last kept word are cleared.
    ///
    /// # Panics
    ///
    /// Panics if `data.len() * 64 < len_bits`.
    pub fn from_words(mut data: Vec<u64>, len_bits: usize) -> Self {
        let required_words = len_bits.div_ceil(64);
        assert!(
            data.len() >= required_words,
            "Insufficient words: need {}, got {}",
            required_words,
            data.len()
        );
        data.truncate(required_words);

        let mut bv = Self {
            data,
            len_bits,
            rank_select_index: OnceLock::new(),
        };
        bv.mask_tail();
        bv
    }

    /// Packs one bit per `bool`, bit `i` set when `bits[i]` is `true`.
    ///
    /// # Complexity
    ///
    /// One pass that assembles each 64-bit word before storing it.
    pub fn from_bools(bits: &[bool]) -> Self {
        Self::pack_words(bits, |bit| bit)
    }

    /// Packs one bit per byte, bit `i` set when `bits[i]` is nonzero, the
    /// form of hard decisions held one per byte.
    ///
    /// # Complexity
    ///
    /// One pass that assembles each 64-bit word before storing it.
    pub fn from_bit_bytes(bits: &[u8]) -> Self {
        Self::pack_words(bits, |bit| bit != 0)
    }

    fn pack_words<T: Copy>(bits: &[T], is_one: impl Fn(T) -> bool) -> Self {
        let pack = |chunk: &[T]| {
            chunk
                .iter()
                .enumerate()
                .fold(0u64, |word, (j, &bit)| word | (u64::from(is_one(bit)) << j))
        };
        let (words, tail) = bits.as_chunks::<64>();
        let mut data = Vec::with_capacity(bits.len().div_ceil(64));
        data.extend(words.iter().map(|word| pack(word)));
        if !tail.is_empty() {
            data.push(pack(tail));
        }
        Self {
            data,
            len_bits: bits.len(),
            rank_select_index: OnceLock::new(),
        }
    }

    /// Underlying word storage.
    #[inline]
    pub fn words(&self) -> &[u64] {
        &self.data
    }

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

    /// Appends a bit to the end of the `BitVec`.
    pub fn push_bit(&mut self, bit: bool) {
        let word_idx = self.len_bits / 64;
        let bit_idx = self.len_bits % 64;

        if bit_idx == 0 {
            self.words_mut().push(0);
        }

        if bit {
            self.words_mut()[word_idx] |= 1u64 << bit_idx;
        }

        self.len_bits += 1;
    }

    /// Removes and returns the last bit, or `None` if empty.
    pub fn pop_bit(&mut self) -> Option<bool> {
        if self.len_bits == 0 {
            return None;
        }

        self.len_bits -= 1;
        let word_idx = self.len_bits / 64;
        let bit_idx = self.len_bits % 64;

        let bit = (self.data[word_idx] >> bit_idx) & 1 == 1;

        // Clear the bit to maintain invariant
        self.words_mut()[word_idx] &= !(1u64 << bit_idx);

        if bit_idx == 0 && !self.data.is_empty() {
            self.words_mut().pop();
        }

        Some(bit)
    }

    /// Returns the value of the bit at the given index.
    ///
    /// # Panics
    ///
    /// Panics if `idx >= self.len()`.
    #[inline]
    pub fn get(&self, idx: usize) -> bool {
        assert!(idx < self.len_bits, "index out of bounds");
        self.get_unchecked(idx)
    }

    /// Reads a bit with the precondition `idx < self.len()`.
    /// An invalid index trips a debug assertion and may read padding or
    /// panic on the backing word bounds in release builds.
    #[inline]
    pub(crate) fn get_unchecked(&self, idx: usize) -> bool {
        debug_assert!(idx < self.len_bits);
        let word_idx = idx / 64;
        let bit_idx = idx % 64;
        (self.data[word_idx] >> bit_idx) & 1 == 1
    }

    /// Sets the bit at the given index to the specified value.
    ///
    /// # Panics
    ///
    /// Panics if `idx >= self.len()`.
    pub fn set(&mut self, idx: usize, bit: bool) {
        assert!(idx < self.len_bits, "index out of bounds");
        let word_idx = idx / 64;
        let bit_idx = idx % 64;

        if bit {
            self.words_mut()[word_idx] |= 1u64 << bit_idx;
        } else {
            self.words_mut()[word_idx] &= !(1u64 << bit_idx);
        }
    }

    /// Overwrites bits `offset..offset + len_bits` with the low `len_bits`
    /// bits of the packed run `source`, bit $j$ of the run landing at
    /// `offset + j`.
    ///
    /// Bits of `source` at or above `len_bits` are ignored and every other
    /// bit of `self` is kept.
    ///
    /// # Panics
    ///
    /// Panics if `offset + len_bits > self.len()` or if `source` holds fewer
    /// than `len_bits` bits.
    ///
    /// # Complexity
    ///
    /// $O(\lceil \text{len\_bits}/64 \rceil)$ word operations; a word-aligned
    /// `offset` copies whole words.
    pub fn write_bits(&mut self, offset: usize, source: &[u64], len_bits: usize) {
        assert!(
            source.len() >= len_bits.div_ceil(64),
            "Insufficient words: need {}, got {}",
            len_bits.div_ceil(64),
            source.len()
        );
        if offset == 0 && len_bits == self.len_bits {
            return self.overwrite(source);
        }
        self.write_run(offset, len_bits, source, 0);
    }

    /// Overwrites every bit with the low `self.len()` bits of `source`: whole
    /// words copied and the tail masked, with no head word or shifted reads;
    /// up to two words, as a short codeword holds, stored directly. Out of
    /// line, so the partial writes inline as before.
    #[inline(never)]
    fn overwrite(&mut self, source: &[u64]) {
        let tail = u64::MAX >> (self.len_bits.wrapping_neg() % 64);
        match self.words_mut().as_mut_slice() {
            [] => {}
            [word] => *word = source[0] & tail,
            [low, high] => {
                *low = source[0];
                *high = source[1] & tail;
            }
            words => {
                let last = words.len() - 1;
                words.copy_from_slice(&source[..=last]);
                words[last] &= tail;
            }
        }
    }

    /// Overwrites bits `offset..offset + len_bits` with bits
    /// `source_offset..source_offset + len_bits` of `source`.
    ///
    /// # Panics
    ///
    /// Panics if either range exceeds its vector's length.
    ///
    /// # Complexity
    ///
    /// $O(\lceil \text{len\_bits}/64 \rceil)$ word operations.
    pub fn copy_bits(
        &mut self,
        offset: usize,
        source: &BitVec,
        source_offset: usize,
        len_bits: usize,
    ) {
        assert!(
            source_offset
                .checked_add(len_bits)
                .is_some_and(|end| end <= source.len_bits),
            "source bit range out of bounds"
        );
        self.write_run(offset, len_bits, source.words(), source_offset);
    }

    /// Writes at `offset` the `len_bits` bits of `source` from bit
    /// `source_offset` up: a masked head word, whole destination words read
    /// at one fixed shift, and a masked tail word.
    #[inline]
    fn write_run(&mut self, offset: usize, len_bits: usize, source: &[u64], source_offset: usize) {
        offset
            .checked_add(len_bits)
            .filter(|&end| end <= self.len_bits)
            .expect("bit range out of bounds");
        if len_bits != 0 {
            write_run(self.words_mut(), offset, len_bits, source, source_offset);
        }
    }

    /// `a.and_into(&b)` is `a &= &b`: ANDs `other` into `self` in place.
    ///
    /// # Panics
    ///
    /// Panics if `self.len() != other.len()`.
    pub fn and_into(&mut self, other: &BitVec) {
        assert_eq!(self.len_bits, other.len_bits, "BitVec lengths must match");
        crate::kernels::ops::and_inplace(self.words_mut(), &other.data);
    }

    /// `a.or_into(&b)` is `a |= &b`: ORs `other` into `self` in place.
    ///
    /// # Panics
    ///
    /// Panics if `self.len() != other.len()`.
    pub fn or_into(&mut self, other: &BitVec) {
        assert_eq!(self.len_bits, other.len_bits, "BitVec lengths must match");
        crate::kernels::ops::or_inplace(self.words_mut(), &other.data);
    }

    /// `a.xor_into(&b)` is `a ^= &b`: XORs `other` into `self` in place.
    ///
    /// # Panics
    ///
    /// Panics if `self.len() != other.len()`.
    pub fn xor_into(&mut self, other: &BitVec) {
        assert_eq!(self.len_bits, other.len_bits, "BitVec lengths must match");
        crate::kernels::ops::xor_inplace(self.words_mut(), &other.data);
    }

    /// Complements every bit in place; the tail padding stays zero.
    #[inline]
    pub fn not_into(&mut self) {
        crate::kernels::ops::not_inplace(self.words_mut());
        self.mask_tail();
    }

    /// Shifts all bits left by `k` positions. Bits shifted out are lost; zeros fill from the right.
    ///
    /// # Routes
    ///
    /// A `k` that is a whole number of words consults the logical kernel bundle,
    /// which needs this crate's non-default `simd` cargo feature and the `avx2`
    /// processor feature. Any other `k` goes to
    /// [`crate::residual_shift`], whose kernel route needs the same cargo
    /// feature and the `bmi2` processor feature and whose fallback is the
    /// portable funnel.
    pub fn shift_left(&mut self, k: usize) {
        self.shift_left_routed(k, false);
    }

    /// [`shift_left`](Self::shift_left) when `left`, otherwise
    /// [`shift_right`](Self::shift_right), with the residual branch held on
    /// [`ScalarFunnel`](crate::residual_shift::ResidualShiftRoute::ScalarFunnel)
    /// for this call when `scalar_only`.
    #[cfg(any(test, feature = "test-support"))]
    pub fn shift_with_residual_choice(&mut self, k: usize, left: bool, scalar_only: bool) {
        if left {
            self.shift_left_routed(k, scalar_only);
        } else {
            self.shift_right_routed(k, scalar_only);
        }
    }

    fn shift_left_routed(&mut self, k: usize, scalar_only: bool) {
        if k == 0 || self.len_bits == 0 {
            return;
        }

        if k >= self.len_bits {
            self.words_mut().fill(0);
            return;
        }

        let word_shift = k / 64;
        let bit_shift = k % 64;

        if bit_shift == 0 {
            #[cfg(feature = "simd")]
            if let Some(fns) = crate::simd::maybe_simd() {
                (fns.shift_left_words_fn)(self.words_mut(), word_shift);
                self.mask_tail();
                return;
            }
            let data = self.words_mut();
            for i in (word_shift..data.len()).rev() {
                data[i] = data[i - word_shift];
            }
            let zeroed = word_shift.min(data.len());
            data[..zeroed].fill(0);
        } else {
            crate::residual_shift::shift_left(
                self.words_mut(),
                word_shift,
                bit_shift as u32,
                scalar_only,
            );
        }

        self.mask_tail();
    }

    /// Shifts all bits right by `k` positions. Bits shifted out are lost; zeros fill from the left.
    ///
    /// # Routes
    ///
    /// The same two branches as [`BitVec::shift_left`], under the same cargo
    /// feature and processor features.
    pub fn shift_right(&mut self, k: usize) {
        self.shift_right_routed(k, false);
    }

    fn shift_right_routed(&mut self, k: usize, scalar_only: bool) {
        if k == 0 || self.len_bits == 0 {
            return;
        }

        if k >= self.len_bits {
            self.words_mut().fill(0);
            return;
        }

        let word_shift = k / 64;
        let bit_shift = k % 64;

        if bit_shift == 0 {
            #[cfg(feature = "simd")]
            if let Some(fns) = crate::simd::maybe_simd() {
                (fns.shift_right_words_fn)(self.words_mut(), word_shift);
                self.mask_tail();
                return;
            }
            let data = self.words_mut();
            let kept = data.len() - word_shift;
            for i in 0..kept {
                data[i] = data[i + word_shift];
            }
            data[kept..].fill(0);
        } else {
            crate::residual_shift::shift_right(
                self.words_mut(),
                word_shift,
                bit_shift as u32,
                scalar_only,
            );
        }

        self.mask_tail();
    }

    /// Returns the number of set bits (population count).
    pub fn count_ones(&self) -> usize {
        crate::kernels::ops::popcount(&self.data) as usize
    }

    /// Counts set bits in the given range, in time proportional to the number
    /// of words touched.
    ///
    /// # Panics
    ///
    /// Panics if the range is reversed or extends beyond the vector length.
    pub fn count_ones_range(&self, range: impl RangeBounds<usize>) -> usize {
        self.bit_slice(..).count_ones_range(range)
    }

    /// Returns `true` if the number of set bits is odd.
    pub fn parity(&self) -> bool {
        self.data
            .iter()
            .map(|&w| (w.count_ones() & 1) != 0)
            .fold(false, |acc, p| acc ^ p)
    }

    /// Returns mutable access to the backing words and discards the rank/select index.
    ///
    /// Every mutation of `data` goes through this accessor. The slot is
    /// reset only when it holds an index; an unconditional reset would cost
    /// a store on every writer.
    #[inline]
    pub(crate) fn words_mut(&mut self) -> &mut Vec<u64> {
        if self.rank_select_index.get_mut().is_some() {
            discard_index(&mut self.rank_select_index);
        }
        &mut self.data
    }

    fn ensure_index(&self) -> &RankSelectIndex {
        self.rank_select_index.get_or_init(|| {
            let num_words = self.data.len();
            let num_superblocks = num_words.div_ceil(8);
            let mut superblocks = Vec::with_capacity(num_superblocks);
            let mut blocks = Vec::with_capacity(num_words);

            let mut cumulative = 0usize;

            for sb_idx in 0..num_superblocks {
                superblocks.push(cumulative);
                let mut sb_count = 0u16;

                let start_word = sb_idx * 8;
                let end_word = ((sb_idx + 1) * 8).min(num_words);

                for word in &self.data[start_word..end_word] {
                    blocks.push(sb_count);
                    let word_count = word.count_ones() as u16;
                    sb_count += word_count;
                }

                cumulative += sb_count as usize;
            }

            RankSelectIndex {
                superblocks,
                blocks,
                total: cumulative,
            }
        })
    }

    /// Returns the number of set bits in the range `[0..=idx]`.
    ///
    /// # Panics
    ///
    /// Panics if `idx >= self.len()`.
    ///
    /// # Complexity
    ///
    /// O(1) once the index is built; the first query builds it in one
    /// O(n / 64) pass.
    pub fn rank(&self, idx: usize) -> usize {
        assert!(idx < self.len_bits, "index out of bounds");

        let index = self.ensure_index();

        let word_idx = idx / 64;
        let bit_idx = idx % 64;
        let sb_idx = word_idx / 8;

        let mut count = index.superblocks[sb_idx];
        count += index.blocks[word_idx] as usize;

        // `1 << 64` overflows, so bit 63 takes the full mask.
        let mask = if bit_idx == 63 {
            u64::MAX
        } else {
            (1u64 << (bit_idx + 1)) - 1
        };
        count += (self.data[word_idx] & mask).count_ones() as usize;

        count
    }

    /// Returns the position of the k-th set bit (0-indexed).
    ///
    /// Returns `None` if there are fewer than `k + 1` set bits in the vector.
    ///
    /// # Complexity
    ///
    /// A binary search over the index once it is built; the first query
    /// builds it in one O(n / 64) pass.
    pub fn select(&self, k: usize) -> Option<usize> {
        let index = self.ensure_index();
        if k >= index.total {
            return None;
        }

        let target = k + 1;

        // `superblocks[i]` is the cumulative count before superblock `i`, so an
        // exact match at `i` places the target bit in superblock `i - 1`.
        let sb_idx = match index.superblocks.binary_search(&target) {
            Ok(i) => i.saturating_sub(1),
            Err(i) => i.saturating_sub(1),
        };

        if sb_idx >= index.superblocks.len() {
            return None;
        }
        let sb_base = index.superblocks[sb_idx];
        let start_word = sb_idx * 8;
        let end_word = ((sb_idx + 1) * 8).min(self.data.len());

        for word_idx in start_word..end_word {
            let count_before_word = sb_base + index.blocks[word_idx] as usize;
            let count_after_word = count_before_word + self.data[word_idx].count_ones() as usize;

            if target <= count_before_word {
                continue;
            }

            if target > count_after_word {
                continue;
            }
            let in_word_target = target - count_before_word;
            let mut word = self.data[word_idx];
            let mut count = 0;

            for bit_pos in 0..64 {
                if word & 1 == 1 {
                    count += 1;
                    if count == in_word_target {
                        let idx = word_idx * 64 + bit_pos;
                        return if idx < self.len_bits { Some(idx) } else { None };
                    }
                }
                word >>= 1;
            }
        }

        None
    }

    /// Returns the index of the first set bit, or `None` if all bits are zero.
    pub fn find_first_set(&self) -> Option<usize> {
        for (i, &word) in self.data.iter().enumerate() {
            if word != 0 {
                let bit_in_word = word.trailing_zeros() as usize;
                let idx = i * 64 + bit_in_word;
                if idx < self.len_bits {
                    return Some(idx);
                }
            }
        }
        None
    }

    /// Returns the index of the last set bit, or `None` if all bits are zero.
    pub fn find_last_set(&self) -> Option<usize> {
        for (i, &word) in self.data.iter().enumerate().rev() {
            if word != 0 {
                let leading = word.leading_zeros() as usize;
                let bit_in_word = 63 - leading;
                let idx = i * 64 + bit_in_word;
                if idx < self.len_bits {
                    return Some(idx);
                }
            }
        }
        None
    }

    /// Finds the index of the first set bit (1).
    ///
    /// Returns `None` if the bit vector is empty or contains only zeros.
    pub fn find_first_one(&self) -> Option<usize> {
        #[cfg(feature = "simd")]
        if let Some(fns) = crate::simd::maybe_simd() {
            return (fns.find_first_one_fn)(&self.data).filter(|&pos| pos < self.len_bits);
        }
        for (i, &word) in self.data.iter().enumerate() {
            if word != 0 {
                let bit_in_word = word.trailing_zeros() as usize;
                let pos = i * 64 + bit_in_word;
                if pos < self.len_bits {
                    return Some(pos);
                }
            }
        }
        None
    }

    /// Finds the index of the first clear bit (0).
    ///
    /// Returns `None` if the bit vector is empty or contains only ones.
    pub fn find_first_zero(&self) -> Option<usize> {
        #[cfg(feature = "simd")]
        if let Some(fns) = crate::simd::maybe_simd() {
            return (fns.find_first_zero_fn)(&self.data).filter(|&pos| pos < self.len_bits);
        }
        for (i, &word) in self.data.iter().enumerate() {
            if word != !0u64 {
                let bit_in_word = (!word).trailing_zeros() as usize;
                let pos = i * 64 + bit_in_word;
                if pos < self.len_bits {
                    return Some(pos);
                }
            }
        }
        None
    }

    /// Creates a `BitVec` from a byte slice in little-endian order.
    ///
    /// The length is `bytes.len() * 8`; bit `8 * i + j` is bit `j` of `bytes[i]`.
    pub fn from_bytes_le(bytes: &[u8]) -> Self {
        let len_bits = bytes.len() * 8;
        let num_words = len_bits.div_ceil(64);
        let mut data = vec![0u64; num_words];

        for (i, &byte) in bytes.iter().enumerate() {
            let word_idx = i / 8;
            let byte_in_word = i % 8;
            data[word_idx] |= (byte as u64) << (byte_in_word * 8);
        }

        Self {
            data,
            len_bits,
            rank_select_index: OnceLock::new(),
        }
    }

    /// Converts the `BitVec` to a byte vector in little-endian order.
    ///
    /// The returned vector has `(self.len() + 7) / 8` bytes.
    pub fn to_bytes_le(&self) -> Vec<u8> {
        let num_bytes = self.len_bits.div_ceil(8);
        let mut bytes = vec![0u8; num_bytes];

        for (i, byte) in bytes.iter_mut().enumerate() {
            let word_idx = i / 8;
            let byte_in_word = i % 8;
            if word_idx < self.data.len() {
                *byte = (self.data[word_idx] >> (byte_in_word * 8)) as u8;
            }
        }
        if !self.len_bits.is_multiple_of(8) {
            let last_byte_bits = self.len_bits % 8;
            let mask = (1u8 << last_byte_bits) - 1;
            if let Some(last) = bytes.last_mut() {
                *last &= mask;
            }
        }

        bytes
    }

    /// Returns an immutable `BitSlice` view for the given range.
    ///
    /// Panics if the range is out of bounds.
    pub fn bit_slice<R: RangeBounds<usize>>(&self, range: R) -> crate::BitSlice<'_> {
        let range = crate::bitslice::resolve_range(range, self.len_bits);
        crate::BitSlice {
            words: &self.data,
            offset: range.start,
            len_bits: range.len(),
        }
    }

    /// Returns a mutable `BitSliceMut` view for the specified range.
    /// Panics if out of bounds.
    pub fn bit_slice_mut<R: RangeBounds<usize>>(&mut self, range: R) -> crate::BitSliceMut<'_> {
        let range = crate::bitslice::resolve_range(range, self.len_bits);
        crate::BitSliceMut {
            words: self.words_mut(),
            offset: range.start,
            len_bits: range.len(),
        }
    }

    /// Creates a new `BitVec` by copying bits from a `BitSlice` view.
    pub fn from_bitslice(slice: crate::BitSlice) -> Self {
        if slice.len_bits == 0 {
            return Self::new();
        }
        let mut out = BitVec::with_capacity(slice.len_bits);
        for i in 0..slice.len_bits {
            out.push_bit(slice.get(i));
        }
        out
    }

    /// Creates a `BitVec` with random bits using the provided RNG.
    ///
    /// Each bit has probability 0.5 of being set. For custom probabilities,
    /// use [`BitVec::random_with_probability`].
    #[cfg(feature = "rand")]
    pub fn random<R: rand::Rng>(len_bits: usize, rng: &mut R) -> Self {
        if len_bits == 0 {
            return Self::new();
        }

        let num_words = len_bits.div_ceil(64);
        let mut data = vec![0u64; num_words];
        rng.fill(&mut data[..]);

        let mut bv = Self {
            data,
            len_bits,
            rank_select_index: OnceLock::new(),
        };
        bv.mask_tail();
        bv
    }

    /// Creates a `BitVec` with random bits from an RNG seeded with `seed`; equal
    /// seeds give equal vectors (`test_bitvec_random_seeded_deterministic`).
    #[cfg(feature = "rand")]
    pub fn random_seeded(len_bits: usize, seed: u64) -> Self {
        use rand::rngs::StdRng;
        use rand::SeedableRng;

        let mut rng = StdRng::seed_from_u64(seed);
        Self::random(len_bits, &mut rng)
    }

    /// Creates a `BitVec` with random bits where each bit is set with probability `p`.
    ///
    /// # Panics
    ///
    /// Panics if `p` is not in the range [0.0, 1.0].
    #[cfg(feature = "rand")]
    pub fn random_with_probability<R: rand::Rng>(len_bits: usize, p: f64, rng: &mut R) -> Self {
        assert!(
            (0.0..=1.0).contains(&p),
            "Probability must be in range [0.0, 1.0], got {}",
            p
        );

        if len_bits == 0 {
            return Self::new();
        }

        if p == 0.0 {
            return Self {
                data: vec![0u64; len_bits.div_ceil(64)],
                len_bits,
                rank_select_index: OnceLock::new(),
            };
        }
        if p == 1.0 {
            let mut bv = Self {
                data: vec![u64::MAX; len_bits.div_ceil(64)],
                len_bits,
                rank_select_index: OnceLock::new(),
            };
            bv.mask_tail();
            return bv;
        }
        if (p - 0.5).abs() < 1e-10 {
            return Self::random(len_bits, rng);
        }
        let mut bv = Self::with_capacity(len_bits);
        for _ in 0..len_bits {
            bv.push_bit(rng.gen_bool(p));
        }
        bv
    }

    /// Fills this `BitVec` with random bits using the provided RNG.
    ///
    /// The length of the bit vector remains unchanged.
    #[cfg(feature = "rand")]
    pub fn fill_random<R: rand::Rng>(&mut self, rng: &mut R) {
        if !self.data.is_empty() {
            rng.fill(&mut self.words_mut()[..]);
            self.mask_tail();
        }
    }

    /// Clears all bits, setting the length to zero.
    pub fn clear(&mut self) {
        self.words_mut().clear();
        self.len_bits = 0;
    }

    /// Resizes the `BitVec` to `new_len_bits`, filling with `fill_bit`.
    pub fn resize(&mut self, new_len_bits: usize, fill_bit: bool) {
        if new_len_bits == self.len_bits {
            return;
        }

        if new_len_bits < self.len_bits {
            self.len_bits = new_len_bits;
            let new_num_words = new_len_bits.div_ceil(64);
            self.words_mut().truncate(new_num_words);
            self.mask_tail();
        } else {
            let old_len = self.len_bits;
            let new_num_words = new_len_bits.div_ceil(64);
            self.words_mut()
                .resize(new_num_words, if fill_bit { u64::MAX } else { 0 });
            self.len_bits = new_len_bits;

            if fill_bit {
                for i in old_len..new_len_bits {
                    self.set(i, true);
                }
            }

            self.mask_tail();
        }
    }

    /// Masks out padding bits in the last word to maintain the invariant.
    #[inline]
    pub(crate) fn mask_tail(&mut self) {
        if self.len_bits == 0 {
            return;
        }
        let bits_in_last_word = self.len_bits % 64;
        if bits_in_last_word != 0 {
            if let Some(last) = self.words_mut().last_mut() {
                let mask = (1u64 << bits_in_last_word) - 1;
                *last &= mask;
            }
        }
    }

    /// Creates a bit-reversed copy of the first `n_bits`.
    ///
    /// Bit-reversal permutation reorders bits such that bit at position `i`
    /// moves to position with binary representation reversed.
    ///
    /// # Panics
    ///
    /// Panics if `n_bits` is not a power of 2 or if `n_bits > self.len()`.
    pub fn bit_reversed(&self, n_bits: usize) -> BitVec {
        assert!(
            n_bits.is_power_of_two() || n_bits == 0,
            "n_bits must be a power of 2"
        );
        assert!(n_bits <= self.len_bits, "n_bits exceeds BitVec length");

        let mut result = self.clone();
        result.bit_reverse_into(n_bits);
        result
    }

    /// Bit-reverses the first `n_bits` in place.
    ///
    /// # Panics
    ///
    /// Panics if `n_bits` is not a power of 2 or if `n_bits > self.len()`.
    pub fn bit_reverse_into(&mut self, n_bits: usize) {
        assert!(
            n_bits.is_power_of_two() || n_bits == 0,
            "n_bits must be a power of 2"
        );
        assert!(n_bits <= self.len_bits, "n_bits exceeds BitVec length");

        if n_bits <= 1 {
            return;
        }

        let num_bits_to_reverse = n_bits.trailing_zeros() as usize;

        for i in 0..n_bits {
            let j = reverse_bits(i, num_bits_to_reverse);
            // Only swap if i < j to avoid double-swapping
            if i < j {
                let bit_i = self.get(i);
                let bit_j = self.get(j);
                self.set(i, bit_j);
                self.set(j, bit_i);
            }
        }
    }

    /// Applies polar transform G_N = [1 0; 1 1]^⊗log2(n) to first `n` bits.
    ///
    /// # Panics
    ///
    /// Panics if `n` is not a power of 2 or if `n > self.len()`.
    ///
    /// # Complexity
    ///
    /// O(n log n) where n is the transform size.
    pub fn polar_transform(&self, n: usize) -> BitVec {
        assert!(n.is_power_of_two(), "n must be a power of 2");
        assert!(n <= self.len_bits, "n exceeds BitVec length");

        let mut result = self.clone();
        result.polar_transform_into(n);
        result
    }

    /// Applies polar transform in place.
    ///
    /// # Panics
    ///
    /// Panics if `n` is not a power of 2 or if `n > self.len()`.
    ///
    /// # Complexity
    ///
    /// O(n log n) where n is the transform size: for `n >= 64` the stages
    /// of stride below 64 run as six masked shifts per word and the others
    /// as word-slice XORs, O((n / 64) log n) word operations; smaller
    /// transforms run bit by bit.
    pub fn polar_transform_into(&mut self, n: usize) {
        assert!(n.is_power_of_two(), "n must be a power of 2");
        assert!(n <= self.len_bits, "n exceeds BitVec length");

        if n <= 1 {
            return;
        }
        if n >= 64 {
            polar_transform_words(&mut self.words_mut()[..n / 64]);
            return;
        }

        // Butterfly: (a, b) -> (a, a XOR b)
        let mut stride = 1;
        while stride < n {
            let mut i = 0;
            while i < n {
                for j in 0..stride {
                    let pos_low = i + j;
                    let pos_high = i + j + stride;

                    let bit_low = self.get(pos_low);
                    let bit_high = self.get(pos_high);
                    self.set(pos_high, bit_low ^ bit_high);
                }
                i += 2 * stride;
            }
            stride *= 2;
        }
    }

    /// Applies inverse polar transform to first `n` bits.
    ///
    /// # Panics
    ///
    /// Panics if `n` is not a power of 2 or if `n > self.len()`.
    ///
    /// # Complexity
    ///
    /// O(n log n) where n is the transform size.
    pub fn polar_transform_inverse(&self, n: usize) -> BitVec {
        assert!(n.is_power_of_two(), "n must be a power of 2");
        assert!(n <= self.len_bits, "n exceeds BitVec length");

        let mut result = self.clone();
        result.polar_transform_inverse_into(n);
        result
    }

    /// Applies inverse polar transform in place.
    ///
    /// # Panics
    ///
    /// Panics if `n` is not a power of 2 or if `n > self.len()`.
    ///
    /// # Complexity
    ///
    /// O(n log n) where n is the transform size.
    pub fn polar_transform_inverse_into(&mut self, n: usize) {
        assert!(n.is_power_of_two(), "n must be a power of 2");
        assert!(n <= self.len_bits, "n exceeds BitVec length");

        if n <= 1 {
            return;
        }

        // The polar transform is an involution.
        self.polar_transform_into(n);
    }
}

/// The polar butterfly `(a, b) -> (a, a XOR b)` at every stride over whole
/// words, `words.len()` a power of two: bits `i` and `i + stride` share a
/// word for strides below 64 and lie in words `stride / 64` apart above.
fn polar_transform_words(words: &mut [u64]) {
    // The low half of every pair at strides 1, 2, 4, 8, 16 and 32.
    const LOW_HALVES: [(u32, u64); 6] = [
        (1, 0x5555_5555_5555_5555),
        (2, 0x3333_3333_3333_3333),
        (4, 0x0f0f_0f0f_0f0f_0f0f),
        (8, 0x00ff_00ff_00ff_00ff),
        (16, 0x0000_ffff_0000_ffff),
        (32, 0x0000_0000_ffff_ffff),
    ];
    for word in words.iter_mut() {
        for (shift, low) in LOW_HALVES {
            *word ^= (*word & low) << shift;
        }
    }
    let mut stride = 1;
    while stride < words.len() {
        for pair in words.chunks_exact_mut(2 * stride) {
            let (low, high) = pair.split_at_mut(stride);
            for (high, low) in high.iter_mut().zip(low.iter()) {
                *high ^= *low;
            }
        }
        stride *= 2;
    }
}

impl BitXorAssign<&BitVec> for BitVec {
    /// XORs `rhs` into `self` in place, as [`BitVec::xor_into`].
    ///
    /// # Panics
    ///
    /// Panics if `self.len() != rhs.len()`.
    fn bitxor_assign(&mut self, rhs: &BitVec) {
        self.xor_into(rhs);
    }
}

impl BitAndAssign<&BitVec> for BitVec {
    /// ANDs `rhs` into `self` in place, as [`BitVec::and_into`].
    ///
    /// # Panics
    ///
    /// Panics if `self.len() != rhs.len()`.
    fn bitand_assign(&mut self, rhs: &BitVec) {
        self.and_into(rhs);
    }
}

impl BitOrAssign<&BitVec> for BitVec {
    /// ORs `rhs` into `self` in place, as [`BitVec::or_into`].
    ///
    /// # Panics
    ///
    /// Panics if `self.len() != rhs.len()`.
    fn bitor_assign(&mut self, rhs: &BitVec) {
        self.or_into(rhs);
    }
}

impl Default for BitVec {
    fn default() -> Self {
        Self::new()
    }
}

impl std::hash::Hash for BitVec {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.len_bits.hash(state);
        let complete_words = self.len_bits / 64;
        for word in &self.data[..complete_words] {
            word.hash(state);
        }
        let remaining_bits = self.len_bits % 64;
        if remaining_bits > 0 {
            // We know padding bits are always zero due to tail masking invariant
            self.data[complete_words].hash(state);
        }
    }
}

impl fmt::Display for BitVec {
    /// Formats the BitVec in nalgebra-like style as a row vector.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[ ")?;
        for i in 0..self.len_bits {
            if self.get(i) {
                write!(f, "1")?;
            } else {
                write!(f, "0")?;
            }
            if i < self.len_bits - 1 {
                write!(f, " ")?;
            }
        }
        write!(f, " ]")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bulk_bit_construction_matches_push_bit_at_the_word_boundaries() {
        const BYTES: [u8; 7] = [0, 1, 0xff, 0, 2, 0x80, 1];
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        for len in [0usize, 1, 63, 64, 65, 127, 128, 129, 200] {
            // A seeded position-dependent pattern, so a misplaced bit shows.
            let bytes: Vec<u8> = (0..len)
                .map(|_| {
                    state = state
                        .wrapping_mul(6_364_136_223_846_793_005)
                        .wrapping_add(1_442_695_040_888_963_407);
                    BYTES[(state >> 33) as usize % BYTES.len()]
                })
                .collect();
            let bools: Vec<bool> = bytes.iter().map(|&b| b != 0).collect();
            let mut expected = BitVec::new();
            for &bit in &bools {
                expected.push_bit(bit);
            }
            let from_bools = BitVec::from_bools(&bools);
            let from_bytes = BitVec::from_bit_bytes(&bytes);
            for (name, built) in [("from_bools", &from_bools), ("from_bit_bytes", &from_bytes)] {
                assert_eq!(built.len(), len, "{name}, len {len}");
                assert_eq!(built.words().len(), len.div_ceil(64), "{name}, len {len}");
                for (i, &bit) in bools.iter().enumerate() {
                    assert_eq!(built.get(i), bit, "{name}, len {len}, bit {i}");
                }
                if len % 64 != 0 {
                    let tail = built.words()[len / 64] >> (len % 64);
                    assert_eq!(tail, 0, "{name}, len {len}: tail padding");
                }
                assert_eq!(*built, expected, "{name}, len {len}");
            }
            if len >= 2 {
                assert!(bools.contains(&true) && bools.contains(&false), "len {len}");
            }
        }
        assert_eq!(BitVec::from_bools(&[true; 65]), BitVec::ones(65));
    }

    #[test]
    fn write_bits_matches_bit_serial_writes_at_the_word_boundaries() {
        let boundaries = [0usize, 1, 63, 64, 65, 127, 128, 129];
        for &offset in &boundaries {
            for &len_bits in &boundaries {
                for slack in [0usize, 1, 63] {
                    let len = offset + len_bits + slack;
                    let seed = (offset * 1000 + len_bits * 10 + slack) as u64;
                    // One word more than the run needs, so the run's own
                    // padding and a trailing word are both dirty.
                    let source = BitVec::random_seeded((len_bits.div_ceil(64) + 1) * 64, seed);
                    let mut written = BitVec::random_seeded(len, seed + 1);
                    let mut expected = written.clone();
                    for bit in 0..len_bits {
                        expected.set(offset + bit, source.get(bit));
                    }

                    written.write_bits(offset, source.words(), len_bits);
                    assert_eq!(
                        written.words(),
                        expected.words(),
                        "offset {offset}, length {len_bits}, slack {slack}"
                    );
                }
            }
        }
    }

    #[test]
    fn copy_bits_matches_bit_serial_copies_at_the_word_boundaries() {
        let boundaries = [0usize, 1, 63, 64, 65, 127, 128, 129];
        for &offset in &boundaries {
            for &source_offset in &boundaries {
                for &len_bits in &boundaries {
                    let seed = (offset * 100_000 + source_offset * 1000 + len_bits) as u64;
                    let source = BitVec::random_seeded(source_offset + len_bits + 1, seed);
                    let mut written = BitVec::random_seeded(offset + len_bits + 1, seed + 1);
                    let mut expected = written.clone();
                    for bit in 0..len_bits {
                        expected.set(offset + bit, source.get(source_offset + bit));
                    }

                    written.copy_bits(offset, &source, source_offset, len_bits);
                    assert_eq!(
                        written.words(),
                        expected.words(),
                        "offset {offset}, source offset {source_offset}, length {len_bits}"
                    );
                }
            }
        }
    }

    #[test]
    #[should_panic(expected = "source bit range out of bounds")]
    fn copy_bits_rejects_a_source_run_past_the_end() {
        BitVec::zeros(130).copy_bits(0, &BitVec::zeros(65), 2, 64);
    }

    #[test]
    #[should_panic(expected = "bit range out of bounds")]
    fn write_bits_rejects_a_run_past_the_end() {
        BitVec::zeros(65).write_bits(2, &[0], 64);
    }

    #[test]
    #[should_panic(expected = "Insufficient words")]
    fn write_bits_rejects_a_short_source() {
        BitVec::zeros(130).write_bits(0, &[0], 65);
    }

    #[test]
    fn test_new() {
        let bv = BitVec::new();
        assert_eq!(bv.len(), 0);
        assert!(bv.is_empty());
    }

    #[test]
    fn test_with_capacity() {
        let bv = BitVec::with_capacity(100);
        assert_eq!(bv.len(), 0);
        assert!(bv.is_empty());
    }

    #[test]
    fn test_zeros() {
        let bv = BitVec::zeros(10);
        assert_eq!(bv.len(), 10);
        assert_eq!(bv.count_ones(), 0);
        for i in 0..10 {
            assert!(!bv.get(i));
        }
    }

    #[test]
    fn test_zeros_empty() {
        let bv = BitVec::zeros(0);
        assert_eq!(bv.len(), 0);
        assert!(bv.is_empty());
    }

    #[test]
    fn test_zeros_word_boundary() {
        let bv = BitVec::zeros(64);
        assert_eq!(bv.len(), 64);
        assert_eq!(bv.count_ones(), 0);
    }

    #[test]
    fn test_zeros_cross_word() {
        let bv = BitVec::zeros(130);
        assert_eq!(bv.len(), 130);
        assert_eq!(bv.count_ones(), 0);
    }

    #[test]
    fn test_ones() {
        let bv = BitVec::ones(10);
        assert_eq!(bv.len(), 10);
        assert_eq!(bv.count_ones(), 10);
        for i in 0..10 {
            assert!(bv.get(i));
        }
    }

    #[test]
    fn test_ones_empty() {
        let bv = BitVec::ones(0);
        assert_eq!(bv.len(), 0);
        assert!(bv.is_empty());
    }

    #[test]
    fn test_ones_word_boundary() {
        let bv = BitVec::ones(64);
        assert_eq!(bv.len(), 64);
        assert_eq!(bv.count_ones(), 64);
        for i in 0..64 {
            assert!(bv.get(i));
        }
    }

    #[test]
    fn test_ones_cross_word() {
        let bv = BitVec::ones(130);
        assert_eq!(bv.len(), 130);
        assert_eq!(bv.count_ones(), 130);
        for i in 0..130 {
            assert!(bv.get(i));
        }
    }

    #[test]
    fn test_ones_partial_word() {
        let bv = BitVec::ones(65);
        assert_eq!(bv.len(), 65);
        assert_eq!(bv.count_ones(), 65);
        assert_eq!(bv.data[1], 0x1);
    }

    #[test]
    fn test_ones_tail_masking() {
        for len in [1, 7, 63, 65, 127, 129] {
            let bv = BitVec::ones(len);
            assert_eq!(bv.len(), len);
            assert_eq!(bv.count_ones(), len);
            if len % 64 != 0 {
                let last_word = bv.data.last().unwrap();
                let used_bits = len % 64;
                let mask = (1u64 << used_bits) - 1;
                assert_eq!(*last_word, mask);
            }
        }
    }

    fn assert_padding_zero(bv: &BitVec) {
        let len = bv.len();
        let used_words = len.div_ceil(64);
        let words = bv.words();
        if !len.is_multiple_of(64) {
            assert_eq!(
                words[used_words - 1] >> (len % 64),
                0,
                "dirty tail padding at len={len}"
            );
        }
        assert!(
            words[used_words..].iter().all(|&w| w == 0),
            "dirty padding word beyond len={len}"
        );
    }

    #[test]
    fn test_from_words_masks_dirty_tail() {
        for len in [0_usize, 1, 63, 64, 65] {
            let bv = BitVec::from_words(vec![u64::MAX; len.div_ceil(64)], len);
            assert_eq!(bv.len(), len);
            assert_padding_zero(&bv);
            assert_eq!(bv.count_ones(), len, "popcount at len={len}");
            assert_eq!(bv, BitVec::ones(len), "equality at len={len}");
        }
    }

    #[test]
    fn test_from_words_drops_excess_words() {
        for len in [0_usize, 1, 63, 64, 65] {
            let bv = BitVec::from_words(vec![u64::MAX; len.div_ceil(64) + 2], len);
            assert_eq!(bv.len(), len);
            assert_padding_zero(&bv);
            assert_eq!(bv.count_ones(), len, "popcount at len={len}");
            assert_eq!(bv, BitVec::ones(len), "equality at len={len}");
        }
    }

    #[test]
    fn test_push_pop_single_bit() {
        let mut bv = BitVec::new();
        bv.push_bit(true);
        assert_eq!(bv.len(), 1);
        assert!(bv.get(0));
        assert_eq!(bv.pop_bit(), Some(true));
        assert_eq!(bv.len(), 0);
    }

    #[test]
    fn test_push_pop_multiple_bits() {
        let mut bv = BitVec::new();
        bv.push_bit(true);
        bv.push_bit(false);
        bv.push_bit(true);
        assert_eq!(bv.len(), 3);
        assert_eq!(bv.pop_bit(), Some(true));
        assert_eq!(bv.pop_bit(), Some(false));
        assert_eq!(bv.pop_bit(), Some(true));
        assert_eq!(bv.pop_bit(), None);
    }

    #[test]
    fn test_get_set() {
        let mut bv = BitVec::new();
        bv.push_bit(false);
        bv.push_bit(true);
        bv.push_bit(false);

        assert!(!bv.get(0));
        assert!(bv.get(1));
        assert!(!bv.get(2));

        bv.set(0, true);
        bv.set(1, false);

        assert!(bv.get(0));
        assert!(!bv.get(1));
    }

    #[test]
    #[should_panic(expected = "index out of bounds")]
    fn test_get_out_of_bounds() {
        let bv = BitVec::new();
        bv.get(0);
    }

    #[test]
    #[should_panic(expected = "index out of bounds")]
    fn test_set_out_of_bounds() {
        let mut bv = BitVec::new();
        bv.set(0, true);
    }

    #[test]
    fn test_and_into() {
        let mut a = BitVec::from_bytes_le(&[0b11110000]);
        let b = BitVec::from_bytes_le(&[0b11001100]);
        a.and_into(&b);
        assert_eq!(a.to_bytes_le(), vec![0b11000000]);
    }

    #[test]
    fn test_or_into() {
        let mut a = BitVec::from_bytes_le(&[0b11110000]);
        let b = BitVec::from_bytes_le(&[0b00001111]);
        a.or_into(&b);
        assert_eq!(a.to_bytes_le(), vec![0b11111111]);
    }

    #[test]
    fn test_xor_into() {
        let mut a = BitVec::from_bytes_le(&[0b11110000]);
        let b = BitVec::from_bytes_le(&[0b11001100]);
        a.xor_into(&b);
        assert_eq!(a.to_bytes_le(), vec![0b00111100]);
    }

    #[test]
    fn test_not_into() {
        let mut bv = BitVec::from_bytes_le(&[0b11110000]);
        bv.not_into();
        assert_eq!(bv.to_bytes_le(), vec![0b00001111]);
    }

    #[test]
    fn test_shift_left() {
        let mut bv = BitVec::from_bytes_le(&[0b00001111]);
        bv.shift_left(2);
        assert_eq!(bv.to_bytes_le(), vec![0b00111100]);
    }

    #[test]
    fn test_shift_right() {
        let mut bv = BitVec::from_bytes_le(&[0b11110000]);
        bv.shift_right(2);
        assert_eq!(bv.to_bytes_le(), vec![0b00111100]);
    }

    #[test]
    fn test_count_ones() {
        let mut bv = BitVec::new();
        bv.push_bit(true);
        bv.push_bit(false);
        bv.push_bit(true);
        bv.push_bit(true);
        assert_eq!(bv.count_ones(), 3);
    }

    #[test]
    fn test_find_first_set() {
        let mut bv = BitVec::new();
        bv.push_bit(false);
        bv.push_bit(false);
        bv.push_bit(true);
        bv.push_bit(false);
        assert_eq!(bv.find_first_set(), Some(2));
    }

    #[test]
    fn test_find_first_set_empty() {
        let bv = BitVec::new();
        assert_eq!(bv.find_first_set(), None);
    }

    #[test]
    fn test_find_first_set_all_zeros() {
        let bv = BitVec::from_bytes_le(&[0, 0, 0]);
        assert_eq!(bv.find_first_set(), None);
    }

    #[test]
    fn test_find_last_set() {
        let mut bv = BitVec::new();
        bv.push_bit(true);
        bv.push_bit(false);
        bv.push_bit(true);
        assert_eq!(bv.find_last_set(), Some(2));
    }

    #[test]
    fn test_find_last_set_empty() {
        let bv = BitVec::new();
        assert_eq!(bv.find_last_set(), None);
    }

    #[test]
    fn test_from_bytes_le_to_bytes_le_roundtrip() {
        let bytes = vec![0xAA, 0x55, 0xFF, 0x00];
        let bv = BitVec::from_bytes_le(&bytes);
        assert_eq!(bv.len(), 32);
        assert_eq!(bv.to_bytes_le(), bytes);
    }

    #[test]
    fn test_clear() {
        let mut bv = BitVec::from_bytes_le(&[0xFF, 0xFF]);
        assert_eq!(bv.len(), 16);
        bv.clear();
        assert_eq!(bv.len(), 0);
        assert!(bv.is_empty());
    }

    #[test]
    fn test_resize_grow_with_zeros() {
        let mut bv = BitVec::new();
        bv.push_bit(true);
        bv.resize(5, false);
        assert_eq!(bv.len(), 5);
        assert!(bv.get(0));
        assert!(!bv.get(1));
        assert!(!bv.get(4));
    }

    #[test]
    fn test_resize_grow_with_ones() {
        let mut bv = BitVec::new();
        bv.push_bit(true);
        bv.resize(5, true);
        assert_eq!(bv.len(), 5);
        assert_eq!(bv.count_ones(), 5);
    }

    #[test]
    fn test_resize_shrink() {
        let mut bv = BitVec::from_bytes_le(&[0xFF]);
        bv.resize(4, false);
        assert_eq!(bv.len(), 4);
        assert_eq!(bv.count_ones(), 4);
    }

    #[test]
    fn test_boundary_63_bits() {
        let mut bv = BitVec::with_capacity(63);
        for _ in 0..63 {
            bv.push_bit(true);
        }
        assert_eq!(bv.len(), 63);
        assert_eq!(bv.count_ones(), 63);
    }

    #[test]
    fn test_boundary_64_bits() {
        let mut bv = BitVec::with_capacity(64);
        for _ in 0..64 {
            bv.push_bit(true);
        }
        assert_eq!(bv.len(), 64);
        assert_eq!(bv.count_ones(), 64);
    }

    #[test]
    fn test_boundary_65_bits() {
        let mut bv = BitVec::with_capacity(65);
        for _ in 0..65 {
            bv.push_bit(true);
        }
        assert_eq!(bv.len(), 65);
        assert_eq!(bv.count_ones(), 65);
    }

    #[test]
    fn test_shift_left_word_boundary() {
        let mut bv = BitVec::with_capacity(128);
        for i in 0..128 {
            bv.push_bit(i < 64);
        }
        bv.shift_left(64);
        assert_eq!(bv.count_ones(), 64);
        assert_eq!(bv.find_first_set(), Some(64));
    }

    #[test]
    fn test_shift_right_word_boundary() {
        let mut bv = BitVec::with_capacity(128);
        for i in 0..128 {
            bv.push_bit(i >= 64);
        }
        bv.shift_right(64);
        assert_eq!(bv.count_ones(), 64);
        assert_eq!(bv.find_last_set(), Some(63));
    }

    #[test]
    fn test_shift_left_beyond_length() {
        let mut bv = BitVec::from_bytes_le(&[0xFF]);
        let orig_len = bv.len();
        bv.shift_left(100);
        assert_eq!(bv.len(), orig_len);
        assert_eq!(bv.count_ones(), 0);
    }

    #[test]
    fn test_shift_left_zero_is_noop() {
        let mut bv = BitVec::from_bytes_le(&[0b10101010]);
        let before = bv.to_bytes_le();
        bv.shift_left(0);
        assert_eq!(bv.to_bytes_le(), before);
    }

    #[test]
    fn test_shift_right_zero_is_noop() {
        let mut bv = BitVec::from_bytes_le(&[0b11001100]);
        let before = bv.to_bytes_le();
        bv.shift_right(0);
        assert_eq!(bv.to_bytes_le(), before);
    }

    #[test]
    fn test_shift_right_beyond_length() {
        let mut bv = BitVec::from_bytes_le(&[0xFF]);
        let orig_len = bv.len();
        bv.shift_right(100);
        assert_eq!(bv.len(), orig_len);
        assert_eq!(bv.count_ones(), 0);
    }

    #[test]
    fn test_non_byte_aligned_length() {
        let mut bv = BitVec::new();
        for i in 0..10 {
            bv.push_bit(i % 2 == 0);
        }
        assert_eq!(bv.len(), 10);
        let bytes = bv.to_bytes_le();
        assert_eq!(bytes.len(), 2);

        let bv2 = BitVec::from_bytes_le(&bytes);
        assert_eq!(bv2.len(), 16);
    }

    #[test]
    fn test_mask_tail_invariant() {
        let mut bv = BitVec::new();
        for _ in 0..10 {
            bv.push_bit(true);
        }
        bv.not_into();
        assert_eq!(bv.count_ones(), 0);
    }

    #[test]
    fn test_bit_slice_basic() {
        let bv = BitVec::from_bytes_le(&[0b1010_1100]);
        let s = bv.bit_slice(2..6);
        assert_eq!(s.len(), 4);
        assert!(s.get(0));
        assert!(s.get(3));
        let round = BitVec::from_bitslice(s);
        assert_eq!(round.len(), 4);
        assert!(round.get(0));
    }

    #[test]
    fn test_bit_slice_boundaries() {
        let mut bv = BitVec::with_capacity(65);
        for i in 0..65 {
            bv.push_bit(i % 3 == 0);
        }
        let s1 = bv.bit_slice(0..63);
        let s2 = bv.bit_slice(0..64);
        let s3 = bv.bit_slice(1..65);
        assert_eq!(s1.len(), 63);
        assert_eq!(s2.len(), 64);
        assert_eq!(s3.len(), 64);
        assert!(s2.get(0));
        assert_eq!(s3.get(0), bv.get(1));
    }

    #[test]
    fn test_parity_empty() {
        let bv = BitVec::new();
        assert!(!bv.parity());
    }

    #[test]
    fn test_parity_single_bit() {
        let mut bv = BitVec::new();
        bv.push_bit(true);
        assert!(bv.parity());
    }

    #[test]
    fn test_parity_two_bits() {
        let mut bv = BitVec::new();
        bv.push_bit(true);
        bv.push_bit(true);
        assert!(!bv.parity());
    }

    #[test]
    fn test_parity_three_bits() {
        let mut bv = BitVec::new();
        bv.push_bit(true);
        bv.push_bit(true);
        bv.push_bit(true);
        assert!(bv.parity());
    }

    #[test]
    fn test_parity_from_bytes() {
        let bv = BitVec::from_bytes_le(&[0xFF]);
        assert!(!bv.parity());

        let bv = BitVec::from_bytes_le(&[0x7F]);
        assert!(bv.parity());

        let bv = BitVec::from_bytes_le(&[0x00]);
        assert!(!bv.parity());
    }

    #[test]
    fn test_parity_xor_property() {
        // parity(a ^ b) == parity(a) ^ parity(b), checked at word-boundary
        // lengths against a bit-by-bit reference parity.
        let mut state = 0x9E37_79B9_7F4A_7C15_u64;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for &len in &[0usize, 1, 63, 64, 65, 128, 130] {
            for _ in 0..8 {
                let words = len.div_ceil(64);
                let a = BitVec::from_words((0..words).map(|_| next()).collect(), len);
                let b = BitVec::from_words((0..words).map(|_| next()).collect(), len);
                let naive = |v: &BitVec| (0..len).fold(false, |acc, i| acc ^ v.get(i));
                let mut x = a.clone();
                x.xor_into(&b);
                assert_eq!(x.parity(), a.parity() ^ b.parity(), "len {len}");
                assert_eq!(x.parity(), naive(&x), "len {len}");
            }
        }
    }

    #[test]
    fn test_parity_matches_count_ones() {
        for byte in 0u8..=255 {
            let bv = BitVec::from_bytes_le(&[byte]);
            assert_eq!(
                bv.parity(),
                (bv.count_ones() % 2) == 1,
                "parity mismatch for byte 0x{:02x}",
                byte
            );
        }
    }

    #[test]
    fn test_find_first_one_empty() {
        let bv = BitVec::new();
        assert_eq!(bv.find_first_one(), None);
    }

    #[test]
    fn test_find_first_one_all_zeros() {
        let bv = BitVec::from_bytes_le(&[0x00, 0x00, 0x00]);
        assert_eq!(bv.find_first_one(), None);
    }

    #[test]
    fn test_find_first_one_first_bit() {
        let bv = BitVec::from_bytes_le(&[0x01]);
        assert_eq!(bv.find_first_one(), Some(0));
    }

    #[test]
    fn test_find_first_one_last_bit_of_word() {
        let mut bv = BitVec::new();
        for _ in 0..63 {
            bv.push_bit(false);
        }
        bv.push_bit(true);
        assert_eq!(bv.find_first_one(), Some(63));
    }

    #[test]
    fn test_find_first_one_second_word() {
        let mut bv = BitVec::new();
        for _ in 0..64 {
            bv.push_bit(false);
        }
        bv.push_bit(true);
        assert_eq!(bv.find_first_one(), Some(64));
    }

    #[test]
    fn test_find_first_one_middle_bit() {
        let bv = BitVec::from_bytes_le(&[0b0001_0000]);
        assert_eq!(bv.find_first_one(), Some(4));
    }

    #[test]
    fn test_find_first_one_multiple_bits() {
        let bv = BitVec::from_bytes_le(&[0b1111_1000]);
        assert_eq!(bv.find_first_one(), Some(3));
    }

    #[test]
    fn test_find_first_one_respects_length() {
        let bv = BitVec::from_bytes_le(&[0xFF]);
        assert_eq!(bv.len(), 8);
        assert_eq!(bv.find_first_one(), Some(0));
    }

    #[test]
    fn test_find_first_zero_empty() {
        let bv = BitVec::new();
        assert_eq!(bv.find_first_zero(), None);
    }

    #[test]
    fn test_find_first_zero_all_ones() {
        let bv = BitVec::from_bytes_le(&[0xFF, 0xFF, 0xFF]);
        assert_eq!(bv.find_first_zero(), None);
    }

    #[test]
    fn test_find_first_zero_first_bit() {
        let bv = BitVec::from_bytes_le(&[0xFE]);
        assert_eq!(bv.find_first_zero(), Some(0));
    }

    #[test]
    fn test_find_first_zero_middle_bit() {
        let bv = BitVec::from_bytes_le(&[0b1110_1111]);
        assert_eq!(bv.find_first_zero(), Some(4));
    }

    #[test]
    fn test_find_first_zero_second_word() {
        let mut bv = BitVec::new();
        for _ in 0..64 {
            bv.push_bit(true);
        }
        bv.push_bit(false);
        assert_eq!(bv.find_first_zero(), Some(64));
    }

    #[test]
    fn test_find_first_zero_respects_length() {
        let bv = BitVec::from_bytes_le(&[0x00]);
        assert_eq!(bv.len(), 8);
        assert_eq!(bv.find_first_zero(), Some(0));
    }

    #[test]
    #[should_panic(expected = "index out of bounds")]
    fn test_rank_empty() {
        BitVec::new().rank(0);
    }

    #[test]
    fn test_rank_all_zeros() {
        let bv = BitVec::zeros(100);
        for i in 0..100 {
            assert_eq!(bv.rank(i), 0);
        }
    }

    #[test]
    fn test_rank_all_ones() {
        let bv = BitVec::ones(100);
        for i in 0..100 {
            assert_eq!(bv.rank(i), i + 1);
        }
    }

    #[test]
    fn test_rank_single_bit() {
        let mut bv = BitVec::zeros(10);
        bv.set(5, true);

        assert_eq!(bv.rank(0), 0);
        assert_eq!(bv.rank(4), 0);
        assert_eq!(bv.rank(5), 1);
        assert_eq!(bv.rank(6), 1);
        assert_eq!(bv.rank(9), 1);
    }

    #[test]
    fn test_rank_multiple_bits() {
        let bv = BitVec::from_bytes_le(&[0b00101101]);

        assert_eq!(bv.rank(0), 1);
        assert_eq!(bv.rank(1), 1);
        assert_eq!(bv.rank(2), 2);
        assert_eq!(bv.rank(3), 3);
        assert_eq!(bv.rank(4), 3);
        assert_eq!(bv.rank(5), 4);
        assert_eq!(bv.rank(6), 4);
        assert_eq!(bv.rank(7), 4);
    }

    #[test]
    fn test_rank_word_boundary() {
        let mut bv = BitVec::zeros(128);
        bv.set(0, true);
        bv.set(63, true);
        bv.set(64, true);
        bv.set(127, true);

        assert_eq!(bv.rank(0), 1);
        assert_eq!(bv.rank(63), 2);
        assert_eq!(bv.rank(64), 3);
        assert_eq!(bv.rank(127), 4);
    }

    #[test]
    fn test_rank_large() {
        let bytes: Vec<u8> = (0..1024).map(|i| (i % 256) as u8).collect();
        let bv = BitVec::from_bytes_le(&bytes);

        let mut expected = 0;
        for i in 0..bv.len() {
            if bv.get(i) {
                expected += 1;
            }
            assert_eq!(bv.rank(i), expected);
        }
    }

    #[test]
    #[allow(clippy::manual_div_ceil)]
    fn test_rank_alternating_pattern() {
        let bv = BitVec::from_bytes_le(&[0b10101010]);

        for i in 0..8 {
            let expected = (i + 1) / 2;
            assert_eq!(bv.rank(i), expected);
        }
    }

    #[test]
    #[should_panic(expected = "index out of bounds")]
    fn test_rank_out_of_bounds() {
        let bv = BitVec::zeros(10);
        let _ = bv.rank(10);
    }

    #[test]
    fn test_select_empty() {
        let bv = BitVec::new();
        assert_eq!(bv.select(0), None);
        assert_eq!(bv.select(1), None);
    }

    #[test]
    fn test_select_all_zeros() {
        let bv = BitVec::zeros(100);
        assert_eq!(bv.select(0), None);
        assert_eq!(bv.select(1), None);
    }

    #[test]
    fn test_select_all_ones() {
        let bv = BitVec::ones(100);
        for i in 0..100 {
            assert_eq!(bv.select(i), Some(i));
        }
        assert_eq!(bv.select(100), None);
    }

    #[test]
    fn test_select_single_bit() {
        let mut bv = BitVec::zeros(10);
        bv.set(5, true);

        assert_eq!(bv.select(0), Some(5));
        assert_eq!(bv.select(1), None);
    }

    #[test]
    fn test_select_multiple_bits() {
        let bv = BitVec::from_bytes_le(&[0b00101101]);

        assert_eq!(bv.select(0), Some(0));
        assert_eq!(bv.select(1), Some(2));
        assert_eq!(bv.select(2), Some(3));
        assert_eq!(bv.select(3), Some(5));
        assert_eq!(bv.select(4), None);
    }

    #[test]
    fn test_select_word_boundary() {
        let mut bv = BitVec::zeros(128);
        bv.set(0, true);
        bv.set(63, true);
        bv.set(64, true);
        bv.set(127, true);

        assert_eq!(bv.select(0), Some(0));
        assert_eq!(bv.select(1), Some(63));
        assert_eq!(bv.select(2), Some(64));
        assert_eq!(bv.select(3), Some(127));
        assert_eq!(bv.select(4), None);
    }

    #[test]
    fn test_select_large() {
        let bytes: Vec<u8> = (0..256).map(|i| i as u8).collect();
        let bv = BitVec::from_bytes_le(&bytes);

        let mut positions = Vec::new();
        for i in 0..bv.len() {
            if bv.get(i) {
                positions.push(i);
            }
        }
        for (k, &pos) in positions.iter().enumerate() {
            assert_eq!(bv.select(k), Some(pos));
        }
        assert_eq!(bv.select(positions.len()), None);
    }

    #[test]
    fn test_select_alternating_pattern() {
        let bv = BitVec::from_bytes_le(&[0b10101010]);

        assert_eq!(bv.select(0), Some(1));
        assert_eq!(bv.select(1), Some(3));
        assert_eq!(bv.select(2), Some(5));
        assert_eq!(bv.select(3), Some(7));
        assert_eq!(bv.select(4), None);
    }

    #[test]
    fn test_rank_select_concurrent_readers() {
        const READERS: usize = 6;

        let sequential = BitVec::from_bools(&(0..1025).map(|i| i % 7 < 2).collect::<Vec<_>>());
        let ranks: Vec<_> = (0..sequential.len()).map(|i| sequential.rank(i)).collect();
        let selections: Vec<_> = (0..=sequential.count_ones())
            .map(|k| sequential.select(k))
            .collect();
        let shared = sequential.clone();
        assert!(shared.rank_select_index.get().is_none());
        let start = std::sync::Barrier::new(READERS);

        std::thread::scope(|scope| {
            for _ in 0..READERS {
                scope.spawn(|| {
                    start.wait();
                    for (i, &expected) in ranks.iter().enumerate() {
                        assert_eq!(shared.rank(i), expected);
                    }
                    for (k, &expected) in selections.iter().enumerate() {
                        assert_eq!(shared.select(k), expected);
                    }
                });
            }
        });
    }

    #[track_caller]
    fn assert_rank_select_index_invalidated(mutate: impl FnOnce(&mut BitVec)) {
        let mut bv = BitVec::from_words(vec![0b11, 1], 65);
        assert_eq!(bv.rank(64), 3);

        mutate(&mut bv);

        assert!(bv.rank_select_index.get().is_none());
        assert_eq!(bv.select(0), bv.find_first_set());
        if !bv.is_empty() {
            assert_eq!(bv.rank(bv.len() - 1), bv.count_ones());
        }
    }

    #[test]
    fn test_rank_select_invalidation_after_words_mut() {
        assert_rank_select_index_invalidated(|bv| bv.words_mut()[0] = 0);
    }

    #[test]
    fn test_rank_select_invalidation_after_mutation() {
        assert_rank_select_index_invalidated(|bv| bv.set(0, false));
        assert_rank_select_index_invalidated(|bv| bv.push_bit(true));
        assert_rank_select_index_invalidated(|bv| {
            bv.pop_bit();
        });
        assert_rank_select_index_invalidated(|bv| bv.write_bits(0, &[0, 1], 65));
        assert_rank_select_index_invalidated(|bv| bv.write_bits(0, &[0], 2));
        assert_rank_select_index_invalidated(|bv| bv.copy_bits(0, &BitVec::zeros(2), 0, 2));
        assert_rank_select_index_invalidated(|bv| *bv &= &BitVec::zeros(65));
        assert_rank_select_index_invalidated(|bv| *bv |= &BitVec::ones(65));
        assert_rank_select_index_invalidated(|bv| *bv ^= &BitVec::ones(65));
        assert_rank_select_index_invalidated(BitVec::not_into);
        for shift in [1, 64, 65] {
            assert_rank_select_index_invalidated(|bv| bv.shift_left(shift));
            assert_rank_select_index_invalidated(|bv| bv.shift_right(shift));
        }
        assert_rank_select_index_invalidated(|bv| bv.bit_slice_mut(..).set(0, false));
        assert_rank_select_index_invalidated(BitVec::clear);
        assert_rank_select_index_invalidated(|bv| bv.resize(64, false));
        assert_rank_select_index_invalidated(|bv| bv.resize(66, true));
        assert_rank_select_index_invalidated(BitVec::mask_tail);
        assert_rank_select_index_invalidated(|bv| bv.bit_reverse_into(64));
        assert_rank_select_index_invalidated(|bv| bv.polar_transform_into(32));
        assert_rank_select_index_invalidated(|bv| bv.polar_transform_into(64));
        assert_rank_select_index_invalidated(|bv| bv.polar_transform_inverse_into(64));
    }

    #[cfg(feature = "rand")]
    #[test]
    fn test_rank_select_invalidation_after_fill_random() {
        assert_rank_select_index_invalidated(|bv| {
            bv.fill_random(&mut rand::rngs::mock::StepRng::new(0, 0));
        });
    }

    #[test]
    fn test_rank_select_invariant() {
        let bytes: Vec<u8> = (0..128).map(|i| (i % 256) as u8).collect();
        let bv = BitVec::from_bytes_le(&bytes);

        for k in 0..bv.count_ones() {
            if let Some(i) = bv.select(k) {
                assert_eq!(bv.rank(i), k + 1);
            }
        }
    }

    #[test]
    fn test_select_rank_roundtrip() {
        let bytes: Vec<u8> = (0..128).map(|i| (i * 17) as u8).collect();
        let bv = BitVec::from_bytes_le(&bytes);
        let positions: Vec<usize> = (0..bv.len()).filter(|&i| bv.get(i)).collect();
        for &pos in &positions {
            let rank = bv.rank(pos);
            assert_eq!(bv.select(rank - 1), Some(pos));
        }
    }

    #[test]
    fn test_rank_is_cumulative() {
        let bv = BitVec::from_bytes_le(&[0b11010010, 0b00101101]);

        for i in 0..bv.len() - 1 {
            assert!(bv.rank(i) <= bv.rank(i + 1));
            assert!(bv.rank(i + 1) - bv.rank(i) <= 1);
        }
    }
}

#[cfg(test)]
mod select_edge_cases {
    use super::*;

    #[test]
    fn test_select_at_superblock_boundary() {
        // 192 ones in the first superblock make the target of `select(191)`
        // equal to `superblocks[1]`.
        let mut bv = BitVec::zeros(1024);
        for i in 0..191 {
            bv.set(i, true);
        }
        bv.set(509, true);
        assert_eq!(bv.rank(509), 192, "rank(509) should be 192");
        assert_eq!(bv.rank(508), 191, "rank(508) should be 191");
        assert_eq!(bv.select(190), Some(190), "select(190) should return 190");
        assert_eq!(bv.select(191), Some(509), "select(191) should return 509");
        assert_eq!(bv.select(192), None, "select(192) should return None");

        bv.set(518, true);
        assert_eq!(bv.select(192), Some(518), "select(192) should return 518");
    }

    #[test]
    fn test_select_exact_superblock_match() {
        let mut bv = BitVec::zeros(1024);

        for i in 0..512 {
            bv.set(i, true);
        }
        assert_eq!(bv.select(511), Some(511));
        bv.set(600, true);
        assert_eq!(bv.select(512), Some(600));
    }
}

#[cfg(kani)]
mod kani_proofs {
    use super::*;

    /// `len` bits of zero words with `last_word` stored unmasked as the last word.
    fn with_last_word(len: usize, last_word: u64) -> BitVec {
        let mut data = vec![0u64; len.div_ceil(64)];
        *data.last_mut().unwrap() = last_word;
        BitVec {
            data,
            len_bits: len,
            rank_select_index: OnceLock::new(),
        }
    }

    #[kani::proof]
    #[kani::unwind(3)]
    fn mask_tail_zeros_padding() {
        let len: usize = kani::any();
        kani::assume(len >= 1 && len <= 128);

        let last_word: u64 = kani::any();
        let mut bv = with_last_word(len, last_word);
        bv.mask_tail();

        let bits_in_last = len % 64;
        if bits_in_last != 0 {
            assert!(bv.data.last().unwrap() >> bits_in_last == 0);
        }
    }

    #[kani::proof]
    #[kani::unwind(3)]
    fn mask_tail_preserves_valid_bits() {
        let len: usize = kani::any();
        kani::assume(len >= 1 && len <= 128);

        let last_word: u64 = kani::any();
        let mut bv = with_last_word(len, last_word);
        bv.mask_tail();

        let bits_in_last = len % 64;
        if bits_in_last != 0 {
            let mask = (1u64 << bits_in_last) - 1;
            assert!(*bv.data.last().unwrap() == (last_word & mask));
        } else {
            assert!(*bv.data.last().unwrap() == last_word);
        }
    }

    #[kani::proof]
    #[kani::unwind(3)]
    fn ones_constructor_tail_clean() {
        let len: usize = kani::any();
        kani::assume(len >= 1 && len <= 128);

        let bv = BitVec::ones(len);
        let used_bits = len % 64;
        let last = *bv.data.last().unwrap();
        if used_bits != 0 {
            assert!(last >> used_bits == 0);
            assert!(last == (1u64 << used_bits) - 1);
        } else {
            assert!(last == u64::MAX);
        }
        assert!(bv.data.len() == len.div_ceil(64));
    }

    #[kani::proof]
    #[kani::unwind(2)]
    fn shift_left_preserves_invariant() {
        let len: usize = kani::any();
        kani::assume(len >= 1 && len <= 64);
        let k: usize = kani::any();
        kani::assume(k <= 64);

        let word: u64 = kani::any();
        let bits_in_last = len % 64;
        let masked_word = if bits_in_last != 0 {
            word & ((1u64 << bits_in_last) - 1)
        } else {
            word
        };

        let mut bv = BitVec {
            data: vec![masked_word],
            len_bits: len,
            rank_select_index: OnceLock::new(),
        };

        bv.shift_left(k);
        let bits_after = bv.len_bits % 64;
        if bits_after != 0 {
            if let Some(&last) = bv.data.last() {
                assert!(last >> bits_after == 0);
            }
        }
    }

    /// NOT flips the padding bits too, so `not_into` must mask the tail.
    #[kani::proof]
    #[kani::unwind(3)]
    fn not_into_preserves_invariant() {
        let len: usize = kani::any();
        kani::assume(len >= 1 && len <= 128);

        let num_words = len.div_ceil(64);
        let mut data = vec![0u64; num_words];
        for w in data.iter_mut() {
            *w = kani::any();
        }

        let bits_in_last = len % 64;
        if bits_in_last != 0 {
            let mask = (1u64 << bits_in_last) - 1;
            data[num_words - 1] &= mask;
        }

        let mut bv = BitVec {
            data,
            len_bits: len,
            rank_select_index: OnceLock::new(),
        };

        bv.not_into();
        let bits_after = bv.len_bits % 64;
        if bits_after != 0 {
            if let Some(&last) = bv.data.last() {
                assert!(last >> bits_after == 0);
            }
        }
    }

    /// XOR of two clean tails is clean, so no explicit mask is needed.
    #[kani::proof]
    #[kani::unwind(3)]
    fn xor_into_preserves_invariant() {
        let len: usize = kani::any();
        kani::assume(len >= 1 && len <= 128);

        let num_words = len.div_ceil(64);
        let bits_in_last = len % 64;

        let mut data_a = vec![0u64; num_words];
        let mut data_b = vec![0u64; num_words];
        for w in data_a.iter_mut() {
            *w = kani::any();
        }
        for w in data_b.iter_mut() {
            *w = kani::any();
        }

        if bits_in_last != 0 {
            let mask = (1u64 << bits_in_last) - 1;
            data_a[num_words - 1] &= mask;
            data_b[num_words - 1] &= mask;
        }

        let mut a = BitVec {
            data: data_a,
            len_bits: len,
            rank_select_index: OnceLock::new(),
        };
        let b = BitVec {
            data: data_b,
            len_bits: len,
            rank_select_index: OnceLock::new(),
        };

        a.xor_into(&b);
        if bits_in_last != 0 {
            if let Some(&last) = a.data.last() {
                assert!(last >> bits_in_last == 0);
            }
        }
    }

    #[kani::proof]
    #[kani::unwind(2)]
    fn shift_right_preserves_invariant() {
        let len: usize = kani::any();
        kani::assume(len >= 1 && len <= 64);
        let k: usize = kani::any();
        kani::assume(k <= 128);

        let word: u64 = kani::any();
        let bits_in_last = len % 64;
        let masked_word = if bits_in_last != 0 {
            word & ((1u64 << bits_in_last) - 1)
        } else {
            word
        };

        let mut bv = BitVec {
            data: vec![masked_word],
            len_bits: len,
            rank_select_index: OnceLock::new(),
        };

        bv.shift_right(k);
        let bits_after = bv.len_bits % 64;
        if bits_after != 0 {
            if let Some(&last) = bv.data.last() {
                assert!(last >> bits_after == 0);
            }
        }
    }

    /// AND of two clean tails is clean, so no explicit mask is needed.
    #[kani::proof]
    #[kani::unwind(3)]
    fn and_into_preserves_invariant() {
        let len: usize = kani::any();
        kani::assume(len >= 1 && len <= 128);

        let num_words = len.div_ceil(64);
        let bits_in_last = len % 64;

        let mut data_a = vec![0u64; num_words];
        let mut data_b = vec![0u64; num_words];
        for w in data_a.iter_mut() {
            *w = kani::any();
        }
        for w in data_b.iter_mut() {
            *w = kani::any();
        }

        if bits_in_last != 0 {
            let mask = (1u64 << bits_in_last) - 1;
            data_a[num_words - 1] &= mask;
            data_b[num_words - 1] &= mask;
        }

        let mut a = BitVec {
            data: data_a,
            len_bits: len,
            rank_select_index: OnceLock::new(),
        };
        let b = BitVec {
            data: data_b,
            len_bits: len,
            rank_select_index: OnceLock::new(),
        };

        a.and_into(&b);
        if bits_in_last != 0 {
            if let Some(&last) = a.data.last() {
                assert!(last >> bits_in_last == 0);
            }
        }
    }

    /// OR of two clean tails is clean, so no explicit mask is needed.
    #[kani::proof]
    #[kani::unwind(3)]
    fn or_into_preserves_invariant() {
        let len: usize = kani::any();
        kani::assume(len >= 1 && len <= 128);

        let num_words = len.div_ceil(64);
        let bits_in_last = len % 64;

        let mut data_a = vec![0u64; num_words];
        let mut data_b = vec![0u64; num_words];
        for w in data_a.iter_mut() {
            *w = kani::any();
        }
        for w in data_b.iter_mut() {
            *w = kani::any();
        }

        if bits_in_last != 0 {
            let mask = (1u64 << bits_in_last) - 1;
            data_a[num_words - 1] &= mask;
            data_b[num_words - 1] &= mask;
        }

        let mut a = BitVec {
            data: data_a,
            len_bits: len,
            rank_select_index: OnceLock::new(),
        };
        let b = BitVec {
            data: data_b,
            len_bits: len,
            rank_select_index: OnceLock::new(),
        };

        a.or_into(&b);
        if bits_in_last != 0 {
            if let Some(&last) = a.data.last() {
                assert!(last >> bits_in_last == 0);
            }
        }
    }

    #[kani::proof]
    fn set_preserves_invariant() {
        let len: usize = kani::any();
        kani::assume(len >= 1 && len <= 64);

        let word: u64 = kani::any();
        let bits_in_last = len % 64;
        let masked_word = if bits_in_last != 0 {
            word & ((1u64 << bits_in_last) - 1)
        } else {
            word
        };

        let mut bv = BitVec {
            data: vec![masked_word],
            len_bits: len,
            rank_select_index: OnceLock::new(),
        };

        let idx: usize = kani::any();
        kani::assume(idx < len);
        let bit: bool = kani::any();

        bv.set(idx, bit);
        let bits_after = bv.len_bits % 64;
        if bits_after != 0 {
            if let Some(&last) = bv.data.last() {
                assert!(last >> bits_after == 0);
            }
        }
    }

    #[kani::proof]
    #[kani::unwind(3)]
    fn push_bit_preserves_invariant() {
        let len: usize = kani::any();
        kani::assume(len >= 1 && len <= 127);

        let num_words = len.div_ceil(64);
        let bits_in_last = len % 64;

        let mut data = vec![0u64; num_words];
        for w in data.iter_mut() {
            *w = kani::any();
        }

        if bits_in_last != 0 {
            let mask = (1u64 << bits_in_last) - 1;
            data[num_words - 1] &= mask;
        }

        let mut bv = BitVec {
            data,
            len_bits: len,
            rank_select_index: OnceLock::new(),
        };

        let bit: bool = kani::any();
        bv.push_bit(bit);
        let new_bits_in_last = bv.len_bits % 64;
        if new_bits_in_last != 0 {
            if let Some(&last) = bv.data.last() {
                assert!(last >> new_bits_in_last == 0);
            }
        }
    }

    #[kani::proof]
    #[kani::unwind(2)]
    fn resize_shrink_preserves_invariant() {
        let len: usize = kani::any();
        kani::assume(len >= 2 && len <= 64);

        let word: u64 = kani::any();
        let bits_in_last = len % 64;
        let masked_word = if bits_in_last != 0 {
            word & ((1u64 << bits_in_last) - 1)
        } else {
            word
        };

        let mut bv = BitVec {
            data: vec![masked_word],
            len_bits: len,
            rank_select_index: OnceLock::new(),
        };

        let new_len: usize = kani::any();
        kani::assume(new_len >= 1 && new_len < len);

        bv.resize(new_len, false);
        let bits_after = bv.len_bits % 64;
        if bits_after != 0 {
            if let Some(&last) = bv.data.last() {
                assert!(last >> bits_after == 0);
            }
        }
    }

    #[kani::proof]
    #[kani::unwind(2)]
    fn resize_grow_zero_preserves_invariant() {
        let len: usize = kani::any();
        kani::assume(len >= 1 && len <= 32);

        let word: u64 = kani::any();
        let bits_in_last = len % 64;
        let masked_word = if bits_in_last != 0 {
            word & ((1u64 << bits_in_last) - 1)
        } else {
            word
        };

        let mut bv = BitVec {
            data: vec![masked_word],
            len_bits: len,
            rank_select_index: OnceLock::new(),
        };

        let new_len: usize = kani::any();
        kani::assume(new_len > len && new_len <= 64);

        bv.resize(new_len, false);
        let bits_after = bv.len_bits % 64;
        if bits_after != 0 {
            if let Some(&last) = bv.data.last() {
                assert!(last >> bits_after == 0);
            }
        }
    }

    /// Bounds are kept small to avoid OOM from the `set()` loop.
    #[kani::proof]
    #[kani::unwind(5)]
    fn resize_grow_fill_preserves_invariant() {
        let len: usize = kani::any();
        kani::assume(len >= 1 && len <= 2);

        let word: u64 = kani::any();
        let bits_in_last = len % 64;
        let masked_word = if bits_in_last != 0 {
            word & ((1u64 << bits_in_last) - 1)
        } else {
            word
        };

        let mut bv = BitVec {
            data: vec![masked_word],
            len_bits: len,
            rank_select_index: OnceLock::new(),
        };

        let new_len: usize = kani::any();
        kani::assume(new_len > len && new_len <= 4);

        bv.resize(new_len, true);
        let bits_after = bv.len_bits % 64;
        if bits_after != 0 {
            if let Some(&last) = bv.data.last() {
                assert!(last >> bits_after == 0);
            }
        }
    }

    #[kani::proof]
    #[kani::unwind(3)]
    fn clear_preserves_invariant() {
        let len: usize = kani::any();
        kani::assume(len >= 1 && len <= 128);

        let num_words = len.div_ceil(64);
        let mut data = vec![0u64; num_words];
        for w in data.iter_mut() {
            *w = kani::any();
        }

        let mut bv = BitVec {
            data,
            len_bits: len,
            rank_select_index: OnceLock::new(),
        };

        bv.clear();

        assert!(bv.len_bits == 0);
        assert!(bv.data.is_empty());
    }
}

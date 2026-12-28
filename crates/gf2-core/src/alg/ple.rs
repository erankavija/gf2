//! Rank-revealing PLE of bit-packed GF(2) matrices.

use super::rref::{extend_kernel, extend_table, TableSchedule};
use crate::field::{Permutation, Ple};
use crate::kernels::ops::{bind_xor_inplace, bind_xor_table_rows};
use crate::reference::{Choices, Ordinary};
use crate::{BitMatrix, BitVec};

impl BitMatrix {
    /// Factors a rectangular matrix in its input buffer over GF(2).
    /// At most `O(m · n · ⌈n/64⌉)` word operations are needed with fixed-width tables.
    pub fn ple(self) -> Ple<Self> {
        let schedule = TableSchedule::for_trailing_rows(self.rows(), self.cols());
        self.ple_with_schedule(schedule)
    }

    /// [`BitMatrix::ple`] with an explicit table schedule.
    ///
    /// Each table covers up to `schedule.table_bits` pivot rows, clamped to
    /// `1..=10`. A stripe fuses as many tables as `table_bytes` holds over the
    /// stripe's suffix, at most 8 and at most `64 / table_bits`, so later
    /// stripes with shorter suffixes fuse more. The factors do not depend on
    /// the schedule. Complexity is that of [`BitMatrix::ple`].
    pub fn ple_with_schedule(self, schedule: TableSchedule) -> Ple<Self> {
        Ple::<Self>::factor(Ordinary, self, schedule)
    }
}

impl Ple<BitMatrix> {
    pub(crate) fn factor(choice: impl Choices, mut a: BitMatrix, schedule: TableSchedule) -> Self {
        let (m, n) = (a.rows(), a.cols());
        let stride = a.stride_words();
        if stride == 1 {
            let mut rows: Vec<_> = (0..m).collect();
            let mut pivots = Vec::new();
            let data = a.row_words_block_mut(0, m);
            for c in 0..n {
                let rank = pivots.len();
                let bit = 1u64 << c;
                if let Some(offset) = data[rank..].iter().position(|v| v & bit != 0) {
                    rows.swap(rank, rank + offset);
                    data.swap(rank, rank + offset);
                    let tail = data[rank] & ((u64::MAX - 1) << c);
                    for v in &mut data[rank + 1..] {
                        *v ^= tail & 0u64.wrapping_sub((*v >> c) & 1);
                    }
                    pivots.push(c);
                }
            }
            return Self {
                matrix: a,
                rows: Permutation::from_indices(rows),
                pivots,
            };
        }
        let xor_rows = bind_xor_table_rows(choice, stride);
        let xor = bind_xor_inplace(choice, stride);
        let bits = schedule.table_bits.clamp(1, 10);
        let mut rows: Vec<_> = (0..m).collect();
        let mut pivots: Vec<usize> = Vec::with_capacity(m.min(n));
        let mut deltas = Vec::new();
        let mut tables = Vec::new();
        let mut lo = 0;
        while lo < n && pivots.len() < m {
            let word = lo / 64;
            let shift = lo % 64;
            let suffix = stride - word;
            let width = (bits * schedule.tables(suffix)).min(64 - shift).min(n - lo);
            let start = pivots.len();
            deltas.resize(width * suffix, 0u64);
            deltas.fill(0);
            let mut forms: [u64; 64] = std::array::from_fn(|i| 1u64 << i);
            let mut pivot_mask = 0u64;
            for j in 0..width {
                let rank = pivots.len();
                let probe = forms[j] << shift;
                let Some(src) =
                    (rank..m).find(|&r| (a.row_words(r)[word] & probe).count_ones() % 2 == 1)
                else {
                    continue;
                };
                a.swap_rows(rank, src);
                rows.swap(rank, src);
                let row = &mut a.row_words_mut(rank)[word..];
                let window = row[0] >> shift;
                // The dual masks give the coefficients after the preceding
                // pivots, directly from the (still unmodified) input stripe.
                for &col in &pivots[start..] {
                    let i = col - lo;
                    if (forms[i] & window).count_ones() % 2 == 1 {
                        xor(row, &deltas[i * suffix..][..suffix]);
                    }
                }
                let delta = &mut deltas[j * suffix..][..suffix];
                delta.copy_from_slice(row);
                delta[0] &= (u64::MAX - 1) << (j + shift);
                let mut changed = (delta[0] >> shift) & (u64::MAX >> (64 - width));
                while changed != 0 {
                    let i = changed.trailing_zeros() as usize;
                    forms[i] ^= forms[j];
                    changed &= changed - 1;
                }
                pivots.push(lo + j);
                pivot_mask |= 1u64 << j;
                if pivots.len() == m {
                    break;
                }
            }
            if pivot_mask != 0 && pivots.len() < m {
                // Express each stripe update in terms of its input bits.
                // The zero prefix of each delta leaves compact L in place.
                for &col in pivots[start..].iter().rev() {
                    let j = col - lo;
                    let (left, later) = deltas.split_at_mut((j + 1) * suffix);
                    let dst = &mut left[j * suffix..];
                    let mut changed = (dst[0] >> shift) & pivot_mask;
                    while changed != 0 {
                        let i = changed.trailing_zeros() as usize;
                        xor(dst, &later[(i - j - 1) * suffix..][..suffix]);
                        changed &= changed - 1;
                    }
                }
                let groups = width.div_ceil(bits);
                let table_words = (1 << bits) * suffix;
                tables.resize(groups * table_words, 0u64);
                let extend = extend_kernel(choice, suffix);
                for (g, table) in tables.chunks_exact_mut(table_words).enumerate() {
                    table[..suffix].fill(0);
                    for i in 0..bits.min(width - g * bits) {
                        let j = g * bits + i;
                        extend_table(extend, table, i, &deltas[j * suffix..][..suffix]);
                    }
                }
                let rank = pivots.len();
                xor_rows(
                    a.row_words_block_mut(rank, m - rank),
                    stride,
                    lo,
                    word,
                    pivot_mask,
                    &tables,
                    suffix,
                    bits,
                    groups,
                );
            }
            lo += width;
        }
        Self {
            matrix: a,
            rows: Permutation::from_indices(rows),
            pivots,
        }
    }

    /// Unpacks `A = P · L · E` into a row permutation, unit lower-trapezoidal
    /// factor, and echelon factor. Costs `O(m · r + r · ⌈n/64⌉)` for rank `r`.
    pub fn into_factors(self) -> (Permutation, BitMatrix, BitMatrix) {
        let m = self.matrix.rows();
        let n = self.matrix.cols();
        let rank = self.rank();
        let mut l = BitMatrix::zeros(m, rank);
        let mut e = BitMatrix::zeros(rank, n);
        for r in 0..m {
            for (j, &col) in self.pivots.iter().take(r).enumerate() {
                l.set(r, j, self.matrix.get(r, col));
            }
            if r < rank {
                l.set(r, r, true);
                let c = self.pivots[r];
                let out = &mut e.row_words_mut(r)[c / 64..];
                out.copy_from_slice(&self.matrix.row_words(r)[c / 64..]);
                out[0] &= u64::MAX << (c % 64);
            }
        }
        (self.rows.inverse(), l, e)
    }

    /// Returns the determinant in constant time.
    ///
    /// # Panics
    /// Panics if the matrix is not square.
    pub fn det(&self) -> bool {
        assert_eq!(
            self.matrix.rows(),
            self.matrix.cols(),
            "coefficient matrix must be square"
        );
        self.rank() == self.matrix.rows()
    }

    /// Solves `A · x = b` in `O(n · ⌈n/64⌉)` word operations, returning
    /// `None` if singular.
    ///
    /// # Panics
    /// Panics if the matrix is not square or the right-hand side length differs.
    pub fn solve(&self, b: &BitVec) -> Option<BitVec> {
        let n = self.matrix.rows();
        assert_eq!(n, b.len(), "right-hand side length must match matrix order");
        if !self.det() {
            return None;
        }
        let mut y = BitVec::zeros(n);
        for (r, &src) in self.rows.indices().iter().enumerate() {
            let end = r / 64 + 1;
            let bit = BitMatrix::row_dot_parity_scalar(
                &self.matrix.row_words(r)[..end],
                &y.words()[..end],
            );
            y.set(r, b.get(src) ^ bit);
        }
        let mut x = BitVec::zeros(n);
        for r in (0..n).rev() {
            let from = r / 64;
            let bit = BitMatrix::row_dot_parity_scalar(
                &self.matrix.row_words(r)[from..],
                &x.words()[from..],
            );
            x.set(r, y.get(r) ^ bit);
        }
        Some(x)
    }

    /// Solves `A · X = B` for all columns using the held factors. Returns
    /// `None` if singular. Costs `O(n² · ⌈k/64⌉)` for `k` columns.
    ///
    /// # Panics
    /// Panics if the matrix is not square or the right-hand side row count differs.
    pub fn solve_batch(&self, b: &BitMatrix) -> Option<BitMatrix> {
        self.solve_batch_dispatch(Ordinary, b)
    }

    pub(crate) fn solve_batch_dispatch(
        &self,
        choice: impl Choices,
        b: &BitMatrix,
    ) -> Option<BitMatrix> {
        assert_eq!(
            b.rows(),
            self.matrix.rows(),
            "right-hand side rows must match matrix order"
        );
        self.det().then(|| self.solve_columns(choice, Some(b)))
    }

    /// Returns the inverse in `O(n² · ⌈n/64⌉)` word operations, or `None`
    /// if singular.
    ///
    /// # Panics
    /// Panics if the matrix is not square.
    pub fn inv(&self) -> Option<BitMatrix> {
        self.inv_dispatch(Ordinary)
    }

    pub(crate) fn inv_dispatch(&self, choice: impl Choices) -> Option<BitMatrix> {
        self.det().then(|| self.solve_columns(choice, None))
    }

    fn solve_columns(&self, choice: impl Choices, rhs: Option<&BitMatrix>) -> BitMatrix {
        let n = self.matrix.rows();
        let cols = rhs.map_or(n, BitMatrix::cols);
        let words = cols.div_ceil(64);
        if words == 0 || n == 0 {
            return BitMatrix::zeros(n, cols);
        }
        if words == 1 && self.matrix.stride_words() == 1 {
            let mut x = BitMatrix::zeros(n, cols);
            for (r, &src) in self.rows.indices().iter().enumerate() {
                x.row_words_mut(r)[0] = rhs.map_or_else(|| 1u64 << src, |b| b.row_words(src)[0]);
            }
            self.solve_word_rows(&mut x);
            return x;
        }
        let stride = words + 1;
        let schedule = TableSchedule::for_shape(n, cols);
        // Words are reversed so the growing support of L⁻¹Pᵀ is a suffix.
        // Its preceding word holds the update key and the table cancels it.
        let mut x = BitMatrix::zeros(n, stride * 64);

        let bits = schedule.table_bits.clamp(1, 10);
        let update = bind_xor_table_rows(choice, stride);
        let mut tables = Vec::new();
        let mut active = 0;
        if let Some(b) = rhs {
            active = words;
            for (r, &src) in self.rows.indices().iter().enumerate() {
                for (dst, word) in x.row_words_mut(r)[1..]
                    .iter_mut()
                    .rev()
                    .zip(b.row_words(src))
                {
                    *dst = *word;
                }
            }
        }
        for lower in [true, false] {
            let mut boundary = if lower { 0 } else { n };
            while if lower { boundary < n } else { boundary > 0 } {
                let stripe = bits * schedule.tables(if lower { active.max(1) } else { words });
                let (lo, end) = if lower {
                    (boundary, n.min(boundary + stripe))
                } else {
                    (boundary.saturating_sub(stripe), boundary)
                };
                let width = end - lo;
                let mask = u64::MAX >> (64 - width);
                let window = |r| crate::bitvec::packed_window(self.matrix.row_words(r), lo) & mask;
                if lower && rhs.is_none() {
                    for (r, &src) in (lo..end).zip(&self.rows.indices()[lo..end]) {
                        let j = src / 64;
                        x.row_words_mut(r)[words - j] ^= 1u64 << (src % 64);
                        active = active.max(j + 1);
                    }
                }
                let first = words - active;
                let suffix = stride - first;
                let groups = width.div_ceil(bits);
                let table_words = (1 << bits) * suffix;
                tables.resize(groups * table_words, 0);
                let xor = bind_xor_inplace(choice, suffix - 1);
                let extend = extend_kernel(choice, suffix);
                for step in 0..groups {
                    let g = if lower { step } else { groups - 1 - step };
                    let start = g * bits;
                    let group_width = bits.min(width - start);
                    let local = (1u64 << group_width) - 1;
                    for k in 0..group_width {
                        let j = if lower { k } else { group_width - 1 - k };
                        let i = start + j;
                        let key = window(lo + i);
                        let done = if lower { 0..g } else { g + 1..groups };
                        let row = &mut x.row_words_mut(lo + i)[first + 1..];
                        for p in done {
                            let idx = ((key >> (p * bits)) as usize) & ((1 << bits) - 1);
                            xor(
                                row,
                                &tables[(p * (1 << bits) + idx) * suffix + 1..][..suffix - 1],
                            );
                        }
                        let mut sources = (key >> start)
                            & local
                            & if lower {
                                (1u64 << j) - 1
                            } else {
                                (u64::MAX - 1) << j
                            };
                        while sources != 0 {
                            let other = sources.trailing_zeros() as usize;
                            x.row_xor_from(lo + i, lo + start + other, first + 1);
                            sources &= sources - 1;
                        }
                    }
                    let table = &mut tables[g * table_words..][..table_words];
                    table[..suffix].fill(0);
                    for j in 0..group_width {
                        let i = start + j;
                        let row = &mut x.row_words_mut(lo + i)[first..];
                        row[0] = 1u64 << i;
                        extend_table(extend, table, j, row);
                        row[0] = 0;
                    }
                }
                let range = if lower { end..n } else { 0..lo };
                if !range.is_empty() {
                    let data = x.row_words_block_mut(range.start, range.len());
                    let source = self.matrix.row_words_block(range.start, range.len());
                    let c = lo / 64;
                    let shift = lo % 64;
                    if shift + width <= 64 {
                        for (row, key) in data
                            .chunks_exact_mut(stride)
                            .zip(source.chunks_exact(self.matrix.stride_words()))
                        {
                            row[first] = key[c] >> shift & mask;
                        }
                    } else {
                        for (row, key) in data
                            .chunks_exact_mut(stride)
                            .zip(source.chunks_exact(self.matrix.stride_words()))
                        {
                            row[first] = crate::bitvec::packed_window(key, lo) & mask;
                        }
                    }
                    update(
                        data,
                        stride,
                        first * 64,
                        first,
                        mask,
                        &tables,
                        suffix,
                        bits,
                        groups,
                    );
                }
                boundary = if lower { end } else { lo };
            }
        }
        let mut out = BitMatrix::zeros(n, cols);
        for r in 0..n {
            for (dst, src) in out
                .row_words_mut(r)
                .iter_mut()
                .zip(x.row_words(r)[1..].iter().rev())
            {
                *dst = *src;
            }
        }
        out
    }

    // Inlined into each instance of its generic caller.
    #[inline(always)]
    fn solve_word_rows(&self, x: &mut BitMatrix) {
        let n = self.matrix.rows();
        let a = self.matrix.row_words_block(0, n);
        let dst = x.row_words_block_mut(0, n);
        for j in 0..n {
            let p = dst[j];
            for (v, &c) in dst[j + 1..].iter_mut().zip(&a[j + 1..]) {
                *v ^= p & 0u64.wrapping_sub((c >> j) & 1);
            }
        }
        for j in (0..n).rev() {
            let p = dst[j];
            for (v, &c) in dst[..j].iter_mut().zip(&a[..j]) {
                *v ^= p & 0u64.wrapping_sub((c >> j) & 1);
            }
        }
    }
}

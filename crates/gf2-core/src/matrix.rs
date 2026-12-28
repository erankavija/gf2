//! BitMatrix - A row-major, bit-packed boolean matrix for GF(2) operations.

use crate::tuning;
use std::fmt;
use std::ops::{Mul, RangeBounds};

/// Minimum row stride for the automatic SIMD matvec attempt.
#[cfg(any(feature = "simd", feature = "test-support"))]
pub(crate) const MATVEC_SIMD_MIN_WORDS: usize = 8;

/// The selected arm of the [`BitMatrix::matvec`] dispatcher.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MatvecRoute {
    /// Use the scalar row-parity implementation.
    Scalar,
    /// Attempt the SIMD row-parity implementation when it is available.
    Simd,
}

/// Reports the word-count arm of [`BitMatrix::matvec`].
///
/// The threshold is compiled in. Use [`BitMatrix::matvec_with_route`] to choose
/// a lane explicitly. Both entry points fall back to scalar when SIMD is unavailable.
#[must_use]
pub fn matvec_route(stride_words: usize) -> MatvecRoute {
    #[cfg(feature = "simd")]
    {
        if stride_words >= MATVEC_SIMD_MIN_WORDS {
            return MatvecRoute::Simd;
        }
    }

    #[cfg(not(feature = "simd"))]
    let _ = stride_words;
    MatvecRoute::Scalar
}

/// The selected outer-loop strategy of [`BitMatrix::transpose`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TransposeRoute {
    /// Use the direct two-level block loop.
    Simple,
    /// Use the cache-tiled outer loop with the resolved macro-tile extent.
    MacroTiled {
        /// Number of 64×64 blocks in each outer-loop edge.
        macro_tile_blocks: usize,
    },
}

/// Test-only observation of the route completed by [`BitMatrix::transpose`].
///
/// This records executed work after the transpose and its tail masking finish;
/// it does not select a route. The observation belongs to the calling thread.
#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TransposeEffectiveObservation {
    /// No transpose has completed since the observation was reset.
    None,
    /// The direct two-level block loop completed.
    Simple,
    /// The macro-tiled loop completed with this consumed tile extent.
    MacroTiled {
        /// Number of 64×64 blocks consumed along each macro-tile edge.
        macro_tile_blocks: usize,
    },
}

#[cfg(any(test, feature = "test-support"))]
std::thread_local! {
    // Restored by field::matrix::observation_cells.
    pub(crate) static TRANSPOSE_EFFECTIVE_OBSERVATION: std::cell::Cell<TransposeEffectiveObservation> =
        const { std::cell::Cell::new(TransposeEffectiveObservation::None) };
}

#[cfg(any(test, feature = "test-support"))]
fn record_transpose_effective_observation(route: TransposeRoute) {
    let observation = match route {
        TransposeRoute::Simple => TransposeEffectiveObservation::Simple,
        TransposeRoute::MacroTiled { macro_tile_blocks } => {
            TransposeEffectiveObservation::MacroTiled { macro_tile_blocks }
        }
    };
    TRANSPOSE_EFFECTIVE_OBSERVATION.with(|cell| cell.set(observation));
}

/// Resets the test-only completed-transpose observation.
#[cfg(any(test, feature = "test-support"))]
pub fn reset_transpose_effective_observation() {
    TRANSPOSE_EFFECTIVE_OBSERVATION.with(|cell| cell.set(TransposeEffectiveObservation::None));
}

/// Reads the route completed by the calling thread's most recent observed
/// transpose.
///
/// Call this after exactly one public [`BitMatrix::transpose`] following
/// [`reset_transpose_effective_observation`].
#[cfg(any(test, feature = "test-support"))]
#[must_use]
pub fn transpose_effective_observation() -> TransposeEffectiveObservation {
    TRANSPOSE_EFFECTIVE_OBSERVATION.with(std::cell::Cell::get)
}

impl TransposeRoute {
    /// Returns the macro-tile extent consumed by the cache-tiled route.
    ///
    /// The simple route has no macro-tile extent and returns `None`.
    #[must_use]
    pub fn macro_tile_blocks(self) -> Option<usize> {
        match self {
            Self::Simple => None,
            Self::MacroTiled { macro_tile_blocks } => Some(macro_tile_blocks),
        }
    }
}

/// Reports the block-count arm of [`BitMatrix::transpose`] for a matrix of
/// `n_row_blocks` × `n_col_blocks` 64×64 blocks.
///
/// The tile edge $T$ is the active `bit_matrix.transpose_macro_tile_blocks`
/// request or, omitted, $\max(1, \lfloor L_{1d} / (64\,\ell) \rfloor)$
/// for first-level data cache $L_{1d}$ and line size $\ell$ in bytes: one
/// tile row writes $64T$ output rows, one line each, which the cache keeps
/// across the tile's block rows. A 32 KiB L1d with 64-byte lines gives
/// $T = 8$. A block grid within one tile on both axes
/// takes the simple traversal, which is that tile's walk; a larger grid takes
/// the macro-tiled traversal with edge $T$. The transpose dispatcher uses the
/// same resolved selectors.
#[must_use]
pub fn transpose_route(n_row_blocks: usize, n_col_blocks: usize) -> TransposeRoute {
    let tuning = tuning::active();
    transpose_route_for_selectors(tuning.bit_matrix(), n_row_blocks, n_col_blocks)
}

/// The 64×64 block kernel and lane [`BitMatrix::transpose`] resolves: under
/// the `simd` cargo feature the lane `gf2_kernels_simd::transpose::detect`
/// publishes, otherwise the portable kernel.
fn resolved_transpose_block() -> (
    gf2_kernels_simd::transpose::Transpose64x64Fn,
    gf2_kernels_simd::transpose::TransposeLane,
) {
    use gf2_kernels_simd::transpose::{transpose_64x64_scalar, TransposeLane};

    #[cfg(feature = "simd")]
    if let Some(fns) = crate::simd::maybe_transpose() {
        return (fns.transpose_64x64_fn, fns.lane);
    }
    (transpose_64x64_scalar, TransposeLane::Scalar)
}

/// Reports the 64×64 block lane [`BitMatrix::transpose`] runs on this host
/// in this build.
#[must_use]
pub fn transpose_block_lane() -> gf2_kernels_simd::transpose::TransposeLane {
    resolved_transpose_block().1
}

/// Resolves the [`transpose_route`] arm with explicit tuning selectors.
#[must_use]
pub fn transpose_route_for_selectors(
    selectors: &tuning::BitMatrixSelectors,
    n_row_blocks: usize,
    n_col_blocks: usize,
) -> TransposeRoute {
    let macro_tile_blocks = selectors
        .transpose_macro_tile_blocks()
        .unwrap_or_else(|| structural_macro_tile_blocks(tuning::host_caches()));
    if n_row_blocks.max(n_col_blocks) <= macro_tile_blocks {
        TransposeRoute::Simple
    } else {
        TransposeRoute::MacroTiled { macro_tile_blocks }
    }
}

/// The tile edge whose $64T$ output rows, one cache line each, fill L1d.
fn structural_macro_tile_blocks(caches: crate::compute::HostCaches) -> usize {
    (caches.l1d / caches.line.max(1).saturating_mul(64)).max(1)
}

/// A row-major, bit-packed boolean matrix.
///
/// # Storage Layout
///
/// - Bits are stored row-major in a `Vec<u64>`.
/// - Each row occupies `stride_words` full u64 words (padded to word boundary).
/// - Within each word, bits are stored in little-endian order (bit 0 = LSB).
/// - Bit at position `(r, c)` is stored at:
///   - Word index: `r * stride_words + (c / 64)`
///   - Bit offset: `c % 64`
///
/// `Debug` reports the dimensions without formatting matrix entries. Use
/// `Display` (`format!("{matrix}")`) when the full contents are needed.
///
/// [`Self::rref`] returns the reduced matrix and rank. [`Self::rref_with_metadata`]
/// also returns the pivot columns and row permutation. For a square system,
/// [`Self::solve`] and [`Self::inv`] return `None` when the matrix is singular.
///
/// `&a * &b` is the M4RM product, by the selection `CpuBackend::matmul` also
/// makes. With the `parallel` feature it splits the output into row strips on
/// the current Rayon pool, at most one per worker and as many as cover their own
/// table builds, when the work handed over exceeds a modelled cost of using the
/// pool. That cost grows with the pool and is higher for a caller outside it, so
/// a small product runs on the calling thread, as every product does with one
/// worker. [`crate::alg::m4rm::multiply`] always runs on the calling thread.
///
/// # Examples
///
/// Construct a generator for the length-three repetition code from its parity checks.
///
/// ```
/// use gf2_core::{BitMatrix, BitVec};
///
/// let mut h = BitMatrix::zeros(2, 3);
/// for row in 0..2 {
///     h.set(row, row, true);
///     h.set(row, row + 1, true);
/// }
/// let (independent_checks, rank) = h.rref();
/// let generators = independent_checks.nullspace();
/// assert_eq!(generators.len(), h.cols() - rank);
/// assert_eq!(generators[0], BitVec::from_bools(&[true; 3]));
/// assert_eq!(h.matvec(&generators[0]), BitVec::zeros(2));
/// ```
#[derive(Clone, PartialEq, Eq)]
pub struct BitMatrix {
    data: Vec<u64>,
    rows: usize,
    cols: usize,
    stride_words: usize,
}

impl fmt::Debug for BitMatrix {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BitMatrix")
            .field("rows", &self.rows)
            .field("cols", &self.cols)
            .finish()
    }
}

impl BitMatrix {
    /// Multiplies two matrices with the direct row-XOR accumulator: each output
    /// row is the XOR of the rows of `rhs` selected by the set bits of the
    /// corresponding row of `self`. The output rows are split into at most
    /// `strips` tasks, as in [`Self::for_each_row_strip`].
    ///
    /// # Complexity
    ///
    /// O(nnz(`self`) × `rhs.cols().div_ceil(64)`) word operations.
    #[inline(never)]
    pub(crate) fn mul_row_xor_dispatch(
        &self,
        choice: impl crate::reference::Choices,
        rhs: &BitMatrix,
        strips: usize,
    ) -> BitMatrix {
        assert_eq!(
            self.cols,
            rhs.rows(),
            "incompatible dimensions: A is {}×{} but B is {}×{}",
            self.rows,
            self.cols,
            rhs.rows(),
            rhs.cols()
        );

        let mut out = BitMatrix::zeros(self.rows, rhs.cols());

        if self.rows == 0 || self.cols == 0 || rhs.cols() == 0 {
            return out;
        }

        let xor = crate::kernels::ops::bind_xor_inplace(choice, out.stride_words);

        let stride = out.stride_words;
        out.for_each_row_strip(strips, |first, words| {
            for (offset, out_row) in words.chunks_exact_mut(stride).enumerate() {
                let lhs_row = self.row_words(first + offset);

                for (word_idx, &word) in lhs_row.iter().enumerate() {
                    let mut bits = word;
                    while bits != 0 {
                        let bit = bits.trailing_zeros() as usize;
                        let rhs_row = (word_idx << 6) + bit;
                        if rhs_row < self.cols {
                            xor(out_row, rhs.row_words(rhs_row));
                        }
                        bits &= bits - 1;
                    }
                }
            }
        });

        out.mask_padding_bits();
        out
    }

    /// Visits `strips` disjoint strips of whole rows, at most one per row, as
    /// tasks on the current Rayon pool. Their heights differ by at most one row.
    /// A single strip runs on the calling thread.
    pub(crate) fn for_each_row_strip(
        &mut self,
        strips: usize,
        update: impl Fn(usize, &mut [u64]) + Sync,
    ) {
        #[cfg(feature = "parallel")]
        if strips.min(self.rows) > 1 && !self.data.is_empty() {
            use rayon::prelude::*;
            let strips = strips.min(self.rows);
            let (rows, taller) = (self.rows / strips, self.rows % strips);
            let stride = self.stride_words;
            let (tall, short) = self.data.split_at_mut(taller * (rows + 1) * stride);
            crate::field::matrix::exclude_pool_waits(|| {
                tall.par_chunks_mut((rows + 1) * stride)
                    .chain(short.par_chunks_mut(rows * stride))
                    .enumerate()
                    .for_each(|(strip, output)| {
                        update(strip * rows + strip.min(taller), output);
                    });
            });
            #[cfg(any(test, feature = "test-support"))]
            crate::alg::m4rm::M4RM_ROW_STRIPS.set(Some(strips));
            return;
        }
        debug_assert!(strips.min(self.rows) <= 1 || self.data.is_empty());
        update(0, &mut self.data);
        #[cfg(any(test, feature = "test-support"))]
        crate::alg::m4rm::M4RM_ROW_STRIPS.set(Some(1));
    }

    /// Test-support hook for exercising the non-M4RM row-XOR multiplier.
    ///
    /// # Panics
    ///
    /// Panics if `self.cols() != rhs.rows()`.
    #[doc(hidden)]
    #[cfg(any(test, feature = "test-support"))]
    pub fn mul_row_xor_for_test(&self, rhs: &BitMatrix) -> BitMatrix {
        self.mul_row_xor_dispatch(crate::reference::Ordinary, rhs, 1)
    }

    /// Test-support hook for exercising the Strassen-family multiplier.
    ///
    /// # Panics
    ///
    /// Panics unless `self` and `rhs` are square with the same dimension.
    #[doc(hidden)]
    #[cfg(any(test, feature = "test-support"))]
    pub fn strassen_mul_for_test(
        &self,
        rhs: &BitMatrix,
        leaf_n: usize,
        max_depth: usize,
    ) -> BitMatrix {
        crate::alg::strassen::multiply_square_with_config(
            self,
            rhs,
            crate::alg::strassen::StrassenConfig { leaf_n, max_depth },
        )
    }

    /// Creates a new zero-initialized matrix with the given dimensions.
    ///
    /// # Panics
    ///
    /// Panics if the word count `rows * cols.div_ceil(64)` overflows `usize`.
    pub fn zeros(rows: usize, cols: usize) -> Self {
        let stride_words = if cols == 0 { 0 } else { cols.div_ceil(64) };
        let total_words = rows
            .checked_mul(stride_words)
            .expect("BitMatrix::zeros: rows * cols.div_ceil(64) overflows usize");
        Self {
            data: vec![0u64; total_words],
            rows,
            cols,
            stride_words,
        }
    }

    /// Creates an n×n identity matrix.
    ///
    /// # Panics
    ///
    /// As [`zeros`](Self::zeros).
    pub fn identity(n: usize) -> Self {
        let mut m = Self::zeros(n, n);
        for i in 0..n {
            m.set(i, i, true);
        }
        m
    }

    /// Creates a matrix with all bits set to 1.
    ///
    /// # Panics
    ///
    /// Panics if the word count `rows * cols.div_ceil(64)` overflows `usize`.
    pub fn ones(rows: usize, cols: usize) -> Self {
        let stride_words = if cols == 0 { 0 } else { cols.div_ceil(64) };
        let total_words = rows
            .checked_mul(stride_words)
            .expect("BitMatrix::ones: rows * cols.div_ceil(64) overflows usize");

        if total_words == 0 {
            return Self {
                data: vec![],
                rows,
                cols,
                stride_words,
            };
        }

        let mut data = vec![!0u64; total_words];

        if !cols.is_multiple_of(64) {
            let used_bits = cols % 64;
            let mask = (1u64 << used_bits) - 1;
            for row in 0..rows {
                let last_word_idx = row * stride_words + stride_words - 1;
                data[last_word_idx] &= mask;
            }
        }

        Self {
            data,
            rows,
            cols,
            stride_words,
        }
    }

    /// Creates a `BitMatrix` with random bits using the provided RNG.
    ///
    /// Each bit has probability 0.5 of being set. For custom probabilities,
    /// use [`BitMatrix::random_with_probability`].
    ///
    /// # Panics
    ///
    /// As [`zeros`](Self::zeros).
    #[cfg(feature = "rand")]
    pub fn random<R: rand::Rng>(rows: usize, cols: usize, rng: &mut R) -> Self {
        let mut m = Self::zeros(rows, cols);
        if !m.data.is_empty() {
            rng.fill(&mut m.data[..]);
            m.mask_padding_bits();
        }
        m
    }

    /// Creates a `BitMatrix` with random bits from an RNG seeded with `seed`;
    /// equal seeds give equal matrices
    /// (`test_bitmatrix_random_seeded_deterministic`).
    ///
    /// # Panics
    ///
    /// As [`zeros`](Self::zeros).
    #[cfg(feature = "rand")]
    pub fn random_seeded(rows: usize, cols: usize, seed: u64) -> Self {
        use rand::rngs::StdRng;
        use rand::SeedableRng;

        let mut rng = StdRng::seed_from_u64(seed);
        Self::random(rows, cols, &mut rng)
    }

    /// Creates a `BitMatrix` with random bits where each bit is set with probability `p`.
    ///
    /// # Panics
    ///
    /// Panics if `p` is not in the range [0.0, 1.0], and as
    /// [`zeros`](Self::zeros).
    #[cfg(feature = "rand")]
    pub fn random_with_probability<R: rand::Rng>(
        rows: usize,
        cols: usize,
        p: f64,
        rng: &mut R,
    ) -> Self {
        assert!(
            (0.0..=1.0).contains(&p),
            "Probability must be in range [0.0, 1.0], got {}",
            p
        );

        let mut m = Self::zeros(rows, cols);

        if p == 0.0 {
            return m;
        }
        if p == 1.0 {
            m.data.fill(u64::MAX);
            m.mask_padding_bits();
            return m;
        }
        if (p - 0.5).abs() < 1e-10 {
            return Self::random(rows, cols, rng);
        }
        for r in 0..rows {
            for c in 0..cols {
                if rng.gen_bool(p) {
                    m.set(r, c, true);
                }
            }
        }
        m
    }

    /// Fills this `BitMatrix` with random bits using the provided RNG.
    ///
    /// The dimensions of the matrix remain unchanged.
    #[cfg(feature = "rand")]
    pub fn fill_random<R: rand::Rng>(&mut self, rng: &mut R) {
        if !self.data.is_empty() {
            rng.fill(&mut self.data[..]);
            self.mask_padding_bits();
        }
    }

    /// Number of rows.
    #[inline]
    pub fn rows(&self) -> usize {
        self.rows
    }

    /// Number of columns.
    #[inline]
    pub fn cols(&self) -> usize {
        self.cols
    }

    /// Keeps at most `max_rows` leading rows and retains the matrix's allocation.
    ///
    /// Runs in constant time.
    pub fn truncate_rows(&mut self, max_rows: usize) {
        self.rows = self.rows.min(max_rows);
        self.data.truncate(self.rows * self.stride_words);
    }

    /// Number of `u64` words per row.
    #[inline]
    pub fn stride_words(&self) -> usize {
        self.stride_words
    }

    /// Gets the bit value at position (row, col).
    ///
    /// # Panics
    ///
    /// Panics if row >= rows or col >= cols.
    #[inline]
    pub fn get(&self, row: usize, col: usize) -> bool {
        assert!(
            row < self.rows,
            "row index {} out of bounds (rows={})",
            row,
            self.rows
        );
        assert!(
            col < self.cols,
            "col index {} out of bounds (cols={})",
            col,
            self.cols
        );

        let word_idx = row * self.stride_words + (col / 64);
        let bit_offset = col % 64;
        (self.data[word_idx] & (1u64 << bit_offset)) != 0
    }

    /// Sets the bit value at position (row, col).
    ///
    /// # Panics
    ///
    /// Panics if row >= rows or col >= cols.
    #[inline]
    pub fn set(&mut self, row: usize, col: usize, val: bool) {
        assert!(
            row < self.rows,
            "row index {} out of bounds (rows={})",
            row,
            self.rows
        );
        assert!(
            col < self.cols,
            "col index {} out of bounds (cols={})",
            col,
            self.cols
        );

        let word_idx = row * self.stride_words + (col / 64);
        let bit_offset = col % 64;
        let mask = 1u64 << bit_offset;

        if val {
            self.data[word_idx] |= mask;
        } else {
            self.data[word_idx] &= !mask;
        }
    }

    /// Takes ownership of a validated row-major payload and clears row padding.
    pub(crate) fn from_row_words(rows: usize, cols: usize, data: Vec<u64>) -> Self {
        let stride_words = cols.div_ceil(64);
        debug_assert_eq!(rows.checked_mul(stride_words), Some(data.len()));
        let mut matrix = Self {
            data,
            rows,
            cols,
            stride_words,
        };
        matrix.mask_padding_bits();
        matrix
    }

    /// Returns an immutable slice of the u64 words for the given row.
    ///
    /// # Panics
    ///
    /// Panics if row >= rows.
    #[inline]
    pub fn row_words(&self, row: usize) -> &[u64] {
        assert!(
            row < self.rows,
            "row index {} out of bounds (rows={})",
            row,
            self.rows
        );
        let start = row * self.stride_words;
        &self.data[start..start + self.stride_words]
    }

    /// Counts set bits in the given column range of `row`, in time
    /// proportional to the number of words touched.
    ///
    /// # Panics
    ///
    /// Panics if `row` is out of bounds, or the column range is reversed or
    /// extends beyond the number of columns.
    pub fn row_count_ones_range(&self, row: usize, cols: impl RangeBounds<usize>) -> usize {
        crate::BitSlice {
            words: self.row_words(row),
            offset: 0,
            len_bits: self.cols,
        }
        .count_ones_range(cols)
    }

    /// Returns a mutable slice of the u64 words for the given row.
    ///
    /// # Panics
    ///
    /// Panics if row >= rows.
    #[inline]
    pub fn row_words_mut(&mut self, row: usize) -> &mut [u64] {
        assert!(
            row < self.rows,
            "row index {} out of bounds (rows={})",
            row,
            self.rows
        );
        let start = row * self.stride_words;
        &mut self.data[start..start + self.stride_words]
    }

    /// Returns a contiguous immutable slice spanning `row_count` rows from
    /// `row_start`, in row-major (`stride_words`-strided) layout.
    #[inline]
    pub(crate) fn row_words_block(&self, row_start: usize, row_count: usize) -> &[u64] {
        &self.data[self.row_block_words(row_start, row_count)]
    }

    /// Returns the `row_count` rows from `row_start` as one mutable slice in
    /// row-major (`stride_words`-strided) layout.
    #[inline]
    pub(crate) fn row_words_block_mut(&mut self, row_start: usize, row_count: usize) -> &mut [u64] {
        let words = self.row_block_words(row_start, row_count);
        &mut self.data[words]
    }

    /// Word range of `row_count` rows from `row_start`, checked against the
    /// row count so that a zero-word stride still bounds the rows.
    fn row_block_words(&self, row_start: usize, row_count: usize) -> core::ops::Range<usize> {
        assert!(
            row_start <= self.rows && row_count <= self.rows - row_start,
            "row block {}..{} out of bounds (rows={})",
            row_start,
            row_start + row_count,
            self.rows
        );
        row_start * self.stride_words..(row_start + row_count) * self.stride_words
    }

    /// Extracts a row as a BitVec.
    ///
    /// # Panics
    ///
    /// Panics if `row >= self.rows()`
    pub fn row_as_bitvec(&self, row: usize) -> crate::BitVec {
        assert!(
            row < self.rows,
            "Row index {} out of bounds (rows: {})",
            row,
            self.rows
        );

        let mut bits = crate::BitVec::new();
        for col in 0..self.cols {
            bits.push_bit(self.get(row, col));
        }
        bits
    }

    /// Extracts a column as a BitVec.
    ///
    /// # Panics
    ///
    /// Panics if `col >= self.cols()`
    pub fn col_as_bitvec(&self, col: usize) -> crate::BitVec {
        assert!(
            col < self.cols,
            "Column index {} out of bounds (cols: {})",
            col,
            self.cols
        );

        let mut bits = crate::BitVec::new();
        for row in 0..self.rows {
            bits.push_bit(self.get(row, col));
        }
        bits
    }

    /// Returns all columns as u32 bitmasks.
    ///
    /// For each column j, bit i of the returned u32 is set iff `self.get(i, j)`
    /// is true.
    ///
    /// # Panics
    ///
    /// Panics if the matrix has more than 32 rows.
    pub fn cols_as_u32_masks(&self) -> Vec<u32> {
        assert!(
            self.rows <= 32,
            "Matrix has {} rows; column bitmasks require <= 32",
            self.rows
        );
        (0..self.cols)
            .map(|j| {
                let mut mask = 0u32;
                for i in 0..self.rows {
                    if self.get(i, j) {
                        mask |= 1 << i;
                    }
                }
                mask
            })
            .collect()
    }

    /// Swaps two rows in the matrix.
    ///
    /// # Panics
    ///
    /// Panics if r1 >= rows or r2 >= rows.
    pub fn swap_rows(&mut self, r1: usize, r2: usize) {
        assert!(
            r1 < self.rows,
            "row index {} out of bounds (rows={})",
            r1,
            self.rows
        );
        assert!(
            r2 < self.rows,
            "row index {} out of bounds (rows={})",
            r2,
            self.rows
        );

        if r1 == r2 {
            return;
        }

        let start1 = r1 * self.stride_words;
        let start2 = r2 * self.stride_words;

        for i in 0..self.stride_words {
            self.data.swap(start1 + i, start2 + i);
        }
    }

    /// Swaps two columns over the given row range in time proportional to the
    /// number of rows selected.
    ///
    /// # Panics
    ///
    /// Panics if either column is out of bounds, or the row range is reversed
    /// or extends beyond the number of rows.
    pub fn swap_cols(&mut self, col1: usize, col2: usize, rows: impl RangeBounds<usize>) {
        assert!(
            col1 < self.cols && col2 < self.cols,
            "column index out of bounds"
        );
        let rows = crate::bitslice::resolve_range(rows, self.rows);
        if col1 == col2 {
            return;
        }

        let word1 = col1 / 64;
        let word2 = col2 / 64;
        let mask1 = 1u64 << (col1 % 64);
        let mask2 = 1u64 << (col2 % 64);
        let stride = self.stride_words;
        for row in self.data[rows.start * stride..rows.end * stride].chunks_exact_mut(stride) {
            let bit1 = row[word1] & mask1 != 0;
            let bit2 = row[word2] & mask2 != 0;
            let flip = 0u64.wrapping_sub(u64::from(bit1 ^ bit2));
            row[word1] ^= flip & mask1;
            row[word2] ^= flip & mask2;
        }
    }

    /// XOR row `src` into row `dst` (word-level operation).
    ///
    /// # Panics
    ///
    /// Panics if `dst` or `src` is out of bounds.
    pub fn row_xor(&mut self, dst: usize, src: usize) {
        assert!(
            dst < self.rows,
            "dst row index {} out of bounds (rows={})",
            dst,
            self.rows
        );
        assert!(
            src < self.rows,
            "src row index {} out of bounds (rows={})",
            src,
            self.rows
        );

        let xor = crate::kernels::ops::structural_xor(self.stride_words);
        self.row_xor_unchecked(dst, src, xor);
    }

    /// XORs row `src` into row `dst` with a preselected kernel in linear time.
    /// A row XORed with itself is cleared.
    ///
    /// Both indices must be below [`Self::rows`]. The kernel must XOR the
    /// second slice into the first over all [`Self::stride_words`] words,
    /// including any padding in the last word.
    ///
    /// # Panics
    ///
    /// Invalid indices panic in debug builds and may panic in release builds.
    ///
    /// # Examples
    ///
    /// Forward elimination with one kernel selection for all pivots.
    ///
    /// ```
    /// use gf2_core::{BitMatrix, kernels::ops::resolve_xor_inplace};
    ///
    /// let mut a = BitMatrix::identity(3);
    /// a.set(1, 0, true);
    /// a.set(2, 1, true);
    /// let xor = resolve_xor_inplace(a.stride_words());
    /// let mut rank = 0;
    /// for col in 0..a.cols() {
    ///     let Some(pivot) = a.find_pivot_row(col, rank) else { continue };
    ///     a.swap_rows(rank, pivot);
    ///     for row in rank + 1..a.rows() {
    ///         if a.get(row, col) {
    ///             a.row_xor_unchecked(row, rank, xor);
    ///         }
    ///     }
    ///     rank += 1;
    /// }
    /// assert_eq!(a, BitMatrix::identity(3));
    /// ```
    #[inline]
    pub fn row_xor_unchecked(
        &mut self,
        dst: usize,
        src: usize,
        xor: crate::kernels::ops::XorInplaceFn,
    ) {
        debug_assert!(dst < self.rows);
        debug_assert!(src < self.rows);
        let stride = self.stride_words;
        if dst == src {
            self.data[dst * stride..][..stride].fill(0);
        } else {
            let (dst, src) = distinct_rows(&mut self.data, stride, dst, src);
            xor(dst, src);
        }
    }

    /// XORs row `src` into row `dst`, starting at `start_word`.
    ///
    /// Skipping words before the active pivot is valid once earlier pivot
    /// columns are cleared. A no-op when `dst == src`.
    pub(crate) fn row_xor_from(&mut self, dst: usize, src: usize, start_word: usize) {
        debug_assert!(dst < self.rows, "dst row {} out of bounds", dst);
        debug_assert!(src < self.rows, "src row {} out of bounds", src);
        debug_assert!(
            start_word <= self.stride_words,
            "start_word {} out of bounds for stride {}",
            start_word,
            self.stride_words
        );

        if dst == src || start_word == self.stride_words {
            return;
        }

        xor_row_from(&mut self.data, self.stride_words, dst, src, start_word);
    }

    /// Find the first row >= start_row that has a 1 in the given column.
    ///
    /// Returns `None` if no such row exists or an index is out of range.
    ///
    /// # Complexity
    ///
    /// Examines one word per row from `start_row` through the first match
    /// or the end of the matrix. Uses constant extra space.
    ///
    /// # Examples
    ///
    /// Select a pivot below an already reduced first row.
    ///
    /// ```
    /// use gf2_core::BitMatrix;
    ///
    /// let mut a = BitMatrix::zeros(3, 3);
    /// a.set(0, 0, true);
    /// a.set(0, 1, true);
    /// a.set(2, 1, true);
    /// let pivot = a.find_pivot_row(1, 1).unwrap();
    /// a.swap_rows(1, pivot);
    /// a.row_xor(0, 1);
    /// assert_eq!(a.find_pivot_row(1, 0), Some(1));
    /// ```
    pub fn find_pivot_row(&self, col: usize, start_row: usize) -> Option<usize> {
        if col >= self.cols || start_row >= self.rows {
            return None;
        }

        let word_idx = col / 64;
        let bit_mask = 1u64 << (col % 64);

        for r in start_row..self.rows {
            let row_start = r * self.stride_words;
            if self.data[row_start + word_idx] & bit_mask != 0 {
                return Some(r);
            }
        }

        None
    }

    /// Returns the bit at `(row, col)` without the per-axis range checks of
    /// [`Self::get`].
    ///
    /// Out-of-range indices panic in debug builds; in release builds they read
    /// another position of the backing store or panic on its bounds.
    #[inline]
    pub fn get_unchecked(&self, row: usize, col: usize) -> bool {
        debug_assert!(row < self.rows, "row {} out of bounds", row);
        debug_assert!(col < self.cols, "col {} out of bounds", col);

        let word_idx = row * self.stride_words + (col / 64);
        let bit_mask = 1u64 << (col % 64);

        self.data[word_idx] & bit_mask != 0
    }

    /// Returns the transpose of this matrix.
    ///
    /// # Implementation
    ///
    /// The driver tiles the matrix into 64×64 bit-blocks and calls a block
    /// kernel of [`gf2_kernels_simd::transpose`] once per block. Under the
    /// `simd` cargo feature the kernel is the lane
    /// `gf2_kernels_simd::transpose::detect` publishes; without it the scalar
    /// lane is called directly.
    /// [`transpose_with_block_kernel`](Self::transpose_with_block_kernel) runs
    /// the same driver at a caller-chosen lane.
    ///
    /// # Complexity
    ///
    /// O(rows · cols / 64) word operations.
    pub fn transpose(&self) -> Self {
        self.transpose_with_block_kernel(Self::resolved_block_kernel())
    }

    /// The 64×64 block kernel [`Self::transpose`] resolves, which is the
    /// kernel of the lane [`transpose_block_lane`] reports.
    pub(crate) fn resolved_block_kernel() -> gf2_kernels_simd::transpose::Transpose64x64Fn {
        resolved_transpose_block().0
    }

    /// [`Self::transpose`] driven by one caller-chosen 64×64 block kernel.
    ///
    /// Tiling, output allocation, zero padding of a partial input tile and
    /// the output tail mask are those of [`Self::transpose`]; only the block
    /// primitive differs. `gf2_kernels_simd::transpose::lane` names a kernel.
    ///
    /// # Examples
    ///
    /// ```
    /// use gf2_core::matrix::BitMatrix;
    /// use gf2_kernels_simd::transpose::{lane, TransposeLane};
    ///
    /// let mut m = BitMatrix::zeros(2, 3);
    /// m.set(0, 1, true);
    /// let scalar = lane(TransposeLane::Scalar).expect("always available");
    /// assert_eq!(m.transpose_with_block_kernel(scalar), m.transpose());
    /// ```
    pub fn transpose_with_block_kernel(
        &self,
        transpose_64x64: gf2_kernels_simd::transpose::Transpose64x64Fn,
    ) -> Self {
        if self.rows == 0 || self.cols == 0 {
            return Self::zeros(self.cols, self.rows);
        }
        self.transpose_blocked(transpose_64x64, tuning::active().bit_matrix())
    }

    /// Tiled transpose driver: walks 64×64 bit-blocks and dispatches each
    /// to `transpose_64x64`, through the outer loop [`transpose_route`]
    /// selects.
    fn transpose_blocked(
        &self,
        transpose_64x64: fn(&[u64; 64], &mut [u64; 64]),
        selectors: &tuning::BitMatrixSelectors,
    ) -> Self {
        let mut out = Self::zeros(self.cols, self.rows);
        let in_stride = self.stride_words;
        let out_stride = out.stride_words;

        let n_row_blocks = self.rows.div_ceil(64);
        let n_col_blocks = self.cols.div_ceil(64);

        let route = transpose_route_for_selectors(selectors, n_row_blocks, n_col_blocks);
        match route {
            TransposeRoute::Simple => {
                Self::transpose_inner_loop(
                    &self.data,
                    &mut out.data,
                    in_stride,
                    out_stride,
                    self.rows,
                    self.cols,
                    0,
                    n_row_blocks,
                    0,
                    n_col_blocks,
                    transpose_64x64,
                );
            }
            TransposeRoute::MacroTiled { macro_tile_blocks } => {
                let mut br_macro = 0usize;
                while br_macro < n_row_blocks {
                    let br_end = (br_macro + macro_tile_blocks).min(n_row_blocks);
                    let mut bc_macro = 0usize;
                    while bc_macro < n_col_blocks {
                        let bc_end = (bc_macro + macro_tile_blocks).min(n_col_blocks);
                        Self::transpose_inner_loop(
                            &self.data,
                            &mut out.data,
                            in_stride,
                            out_stride,
                            self.rows,
                            self.cols,
                            br_macro,
                            br_end,
                            bc_macro,
                            bc_end,
                            transpose_64x64,
                        );
                        bc_macro = bc_end;
                    }
                    br_macro = br_end;
                }
            }
        }
        out.mask_padding_bits();
        #[cfg(any(test, feature = "test-support"))]
        record_transpose_effective_observation(route);
        out
    }

    /// Inner loop over a (br, bc) range of 64×64 bit-blocks.
    #[allow(clippy::too_many_arguments)]
    fn transpose_inner_loop(
        in_data: &[u64],
        out_data: &mut [u64],
        in_stride: usize,
        out_stride: usize,
        rows: usize,
        cols: usize,
        br_start: usize,
        br_end: usize,
        bc_start: usize,
        bc_end: usize,
        transpose_64x64: fn(&[u64; 64], &mut [u64; 64]),
    ) {
        let mut tile_in = [0u64; 64];
        let mut tile_out = [0u64; 64];

        for br in br_start..br_end {
            let row_start = br * 64;
            let row_end = (row_start + 64).min(rows);
            let block_rows = row_end - row_start;

            for bc in bc_start..bc_end {
                let col_start = bc * 64;
                let col_end = (col_start + 64).min(cols);
                let block_cols = col_end - col_start;

                // Load the input tile: bit (i, j) of the block lives in
                // bit `j` of `data[(row_start + i) * in_stride + bc]`.
                // Rows beyond the matrix end pad to zero.
                for (i, slot) in tile_in.iter_mut().enumerate().take(block_rows) {
                    *slot = in_data[(row_start + i) * in_stride + bc];
                }
                for slot in tile_in.iter_mut().take(64).skip(block_rows) {
                    *slot = 0;
                }

                transpose_64x64(&tile_in, &mut tile_out);

                // Bit (j, i) of the transposed block is bit `i` of
                // `tile_out[j]`: row `col_start + j`, word `br` of the output.
                for (j, &word) in tile_out.iter().enumerate().take(block_cols) {
                    out_data[(col_start + j) * out_stride + br] = word;
                }
            }
        }
    }

    /// Converts this dense matrix to a CSR SpBitMatrix.
    ///
    /// This scans all bits and records set columns per row.
    ///
    /// # Complexity
    ///
    /// See [`SpBitMatrix::from_dense`](crate::SpBitMatrix::from_dense).
    pub fn to_sparse(&self) -> crate::sparse::SpBitMatrix {
        crate::sparse::SpBitMatrix::from_dense(self)
    }

    /// Masks padding bits in each row to zero.
    pub(crate) fn mask_padding_bits(&mut self) {
        if self.cols == 0 || self.stride_words == 0 {
            return;
        }

        let used_bits_in_last_word = self.cols % 64;
        if used_bits_in_last_word == 0 {
            return;
        }

        let mask = (1u64 << used_bits_in_last_word) - 1;
        let last_word_idx = self.stride_words - 1;

        for row in 0..self.rows {
            let offset = row * self.stride_words + last_word_idx;
            self.data[offset] &= mask;
        }
    }

    /// Compute matrix-vector product: y = A × x over GF(2).
    ///
    /// For an m×n matrix A and an n-bit `x`, returns the m-bit vector y.
    ///
    /// # Panics
    ///
    /// Panics if x.len() != self.cols()
    pub fn matvec(&self, x: &crate::BitVec) -> crate::BitVec {
        assert_eq!(x.len(), self.cols, "input BitVec length must equal cols");

        match matvec_route(self.stride_words) {
            MatvecRoute::Simd => self.matvec_simd_lane(x),
            MatvecRoute::Scalar => self.matvec_scalar(x),
        }
    }

    /// [`Self::matvec`] on a caller-chosen lane.
    ///
    /// [`MatvecRoute::Simd`] runs the scalar lane in a build without the
    /// `simd` cargo feature and on a host whose kernel bundle is not
    /// detected, as [`Self::matvec`] does, and for a matrix without columns;
    /// both lanes return the same bits.
    ///
    /// # Panics
    ///
    /// Panics if `x.len() != self.cols()`.
    pub fn matvec_with_route(&self, x: &crate::BitVec, route: MatvecRoute) -> crate::BitVec {
        // Without `simd` both routes are the scalar lane `matvec` runs;
        // delegating keeps that lane's one inlined copy.
        #[cfg(not(feature = "simd"))]
        {
            let _ = route;
            self.matvec(x)
        }
        #[cfg(feature = "simd")]
        {
            assert_eq!(x.len(), self.cols, "input BitVec length must equal cols");

            match route {
                // The kernel lane walks rows by stride, which is zero here.
                MatvecRoute::Simd if self.stride_words > 0 => self.matvec_simd_lane(x),
                _ => self.matvec_scalar(x),
            }
        }
    }

    /// [`Self::matvec`] with each row reduced by the detected bundle's fused
    /// AND-parity kernel, which XOR-folds the row's intersection with `x` and
    /// counts the folded word once.
    ///
    /// A comparator that [`Self::matvec`] does not select. The kernel needs
    /// the `simd` cargo feature and a host whose kernel bundle is detected;
    /// otherwise, and for a matrix without columns, the scalar lane runs.
    /// Every lane returns the same bits.
    ///
    /// # Panics
    ///
    /// Panics if `x.len() != self.cols()`.
    pub fn matvec_parity_kernel(&self, x: &crate::BitVec) -> crate::BitVec {
        assert_eq!(x.len(), self.cols, "input BitVec length must equal cols");

        // The kernel lane walks rows by stride, which is zero without columns.
        #[cfg(feature = "simd")]
        if self.stride_words > 0 {
            if let Some(fns) = crate::simd::maybe_simd() {
                return self.matvec_simd_parity(x, fns);
            }
        }
        self.matvec_scalar(x)
    }

    /// The SIMD lane of both entries: the fused kernel when the bundle is
    /// detected, the scalar lane otherwise.
    #[inline(always)]
    fn matvec_simd_lane(&self, x: &crate::BitVec) -> crate::BitVec {
        #[cfg(feature = "simd")]
        if let Some(fns) = crate::simd::maybe_simd() {
            return self.matvec_simd(x, fns);
        }
        self.matvec_scalar(x)
    }

    #[inline]
    fn matvec_scalar(&self, x: &crate::BitVec) -> crate::BitVec {
        let mut y = crate::BitVec::with_capacity(self.rows);

        for r in 0..self.rows {
            let row_offset = r * self.stride_words;
            let row = &self.data[row_offset..row_offset + self.stride_words];
            let bit = Self::row_dot_parity_scalar(row, x.words());
            y.push_bit(bit);
        }

        y
    }

    /// Nonempty conformable operands. Each output word collects up to 64
    /// columns of the transpose. The SIMD kernel reads them in its grouped
    /// layout. The scalar fold reads them in row order.
    pub(crate) fn mul_batched_parity(
        &self,
        rhs: &Self,
        kernel: Option<gf2_kernels_simd::BatchedParityFn>,
        selectors: &tuning::BitMatrixSelectors,
    ) -> Self {
        let columns = rhs.transpose_blocked(Self::resolved_block_kernel(), selectors);
        let mut out = Self::zeros(self.rows, rhs.cols);
        let depth = self.stride_words;
        let Some(batched) = kernel else {
            for (left, output) in self
                .data
                .chunks_exact(depth)
                .zip(out.data.chunks_exact_mut(out.stride_words))
            {
                for (col, right) in columns.data.chunks_exact(depth).enumerate() {
                    output[col / 64] |=
                        u64::from(Self::row_dot_parity_scalar(left, right)) << (col % 64);
                }
            }
            return out;
        };
        let mut groups = Vec::new();
        let mut words = if out.stride_words > 1 {
            vec![0; self.rows]
        } else {
            Vec::new()
        };
        for word in 0..out.stride_words {
            let start = 64 * word;
            let end = rhs.cols.min(start + 64);
            gf2_kernels_simd::batched_parity_groups(
                &columns.data[start * depth..end * depth],
                depth,
                &mut groups,
            );
            if out.stride_words == 1 {
                batched(&self.data, depth, &groups, &mut out.data);
            } else {
                batched(&self.data, depth, &groups, &mut words);
                for (output, &bits) in out.data.chunks_exact_mut(out.stride_words).zip(&words) {
                    output[word] = bits;
                }
            }
        }
        out
    }

    #[inline]
    pub(crate) fn row_dot_parity_scalar(row: &[u64], x_words: &[u64]) -> bool {
        let mut acc0 = 0u64;
        let mut acc1 = 0u64;
        let mut acc2 = 0u64;
        let mut acc3 = 0u64;

        let (chunks, remainder) = row.as_chunks::<4>();
        let (x_chunks, x_remainder) = x_words.as_chunks::<4>();
        for (r, x) in chunks.iter().zip(x_chunks) {
            acc0 ^= r[0] & x[0];
            acc1 ^= r[1] & x[1];
            acc2 ^= r[2] & x[2];
            acc3 ^= r[3] & x[3];
        }

        let mut acc = acc0 ^ acc1 ^ acc2 ^ acc3;
        for (&r, &x) in remainder.iter().zip(x_remainder) {
            acc ^= r & x;
        }

        acc.count_ones() & 1 == 1
    }

    /// Row parities through the detected bundle's fused AND-population-count
    /// kernel, which counts each row's intersection with `x` without an
    /// intermediate buffer or a second pass.
    #[cfg(feature = "simd")]
    #[inline(never)]
    fn matvec_simd(&self, x: &crate::BitVec, fns: &gf2_kernels_simd::LogicalFns) -> crate::BitVec {
        let x_words = x.words();
        debug_assert_eq!(x_words.len(), self.stride_words);

        let mut y = crate::BitVec::with_capacity(self.rows);

        for row in self.data.chunks_exact(self.stride_words).take(self.rows) {
            y.push_bit((fns.and_popcnt_fn)(row, x_words) & 1 == 1);
        }

        y
    }

    /// Row parities through the detected bundle's fused AND-parity kernel,
    /// with the row loop, the per-row bundle call and the appends of
    /// [`Self::matvec_simd`].
    #[cfg(feature = "simd")]
    #[inline(never)]
    fn matvec_simd_parity(
        &self,
        x: &crate::BitVec,
        fns: &gf2_kernels_simd::LogicalFns,
    ) -> crate::BitVec {
        let x_words = x.words();
        debug_assert_eq!(x_words.len(), self.stride_words);

        let mut y = crate::BitVec::with_capacity(self.rows);

        for row in self.data.chunks_exact(self.stride_words).take(self.rows) {
            y.push_bit((fns.and_parity_fn)(row, x_words));
        }

        y
    }

    /// Compute matrix-vector product with transpose: y = A^T × x over GF(2).
    ///
    /// For an m×n matrix A and an m-bit `x`, returns the n-bit vector y, the
    /// row vector `x` times A. [`Self::matvec_transpose_into`] writes into a
    /// caller buffer.
    ///
    /// # Panics
    ///
    /// Panics if x.len() != self.rows()
    ///
    /// # Complexity
    ///
    /// O(rows/64 + stride_words + weight(x) × stride_words) word operations.
    pub fn matvec_transpose(&self, x: &crate::BitVec) -> crate::BitVec {
        let mut y = crate::BitVec::zeros(self.cols);
        self.matvec_transpose_into(x, &mut y);
        y
    }

    /// Overwrites `y` with A^T × x over GF(2), the row vector `x` times A,
    /// without allocating: the XOR of the rows of A selected by the set bits
    /// of `x`, as when encoding a message with a generator matrix.
    ///
    /// # Panics
    ///
    /// Panics if `x.len() != self.rows()` or `y.len() != self.cols()`.
    ///
    /// # Complexity
    ///
    /// O(rows/64 + stride_words + weight(x) × stride_words) word operations:
    /// one scan of `x`, one clear of `y` and one row XOR per set bit.
    pub fn matvec_transpose_into(&self, x: &crate::BitVec, y: &mut crate::BitVec) {
        assert_eq!(x.len(), self.rows, "input BitVec length must equal rows");
        assert_eq!(y.len(), self.cols, "output BitVec length must equal cols");

        let stride = self.stride_words;
        let out = y.words_mut();
        out.fill(0);
        // Rows of one to four words accumulate in registers, which every
        // supported target holds alongside the loop state. Wider rows XOR
        // into `out`; their independent words overlap the store-to-load
        // latency of each word's chain.
        match stride {
            1 => self.xor_selected_rows_fixed::<1>(x.words(), out),
            2 => self.xor_selected_rows_fixed::<2>(x.words(), out),
            3 => self.xor_selected_rows_fixed::<3>(x.words(), out),
            4 => self.xor_selected_rows_fixed::<4>(x.words(), out),
            _ => {
                for start in Self::selected_row_starts(x.words(), stride) {
                    for (o, &w) in out.iter_mut().zip(&self.data[start..start + stride]) {
                        *o ^= w;
                    }
                }
            }
        }
        // `row_words_mut` lets callers set row padding bits.
        y.mask_tail();
    }

    /// [`Self::matvec_transpose_into`] for rows of `W` words, accumulated in
    /// registers.
    #[inline]
    fn xor_selected_rows_fixed<const W: usize>(&self, x_words: &[u64], out: &mut [u64]) {
        let mut acc = [0u64; W];
        for start in Self::selected_row_starts(x_words, W) {
            let row: &[u64; W] = self.data[start..start + W].try_into().unwrap();
            for (a, &w) in acc.iter_mut().zip(row) {
                *a ^= w;
            }
        }
        out.copy_from_slice(&acc);
    }

    /// Word offsets of the rows selected by the set bits of `x_words`.
    #[inline]
    fn selected_row_starts(x_words: &[u64], stride: usize) -> impl Iterator<Item = usize> + '_ {
        x_words
            .iter()
            .enumerate()
            .flat_map(move |(block, &selected)| {
                let mut bits = selected;
                core::iter::from_fn(move || {
                    (bits != 0).then(|| {
                        let row = 64 * block + bits.trailing_zeros() as usize;
                        bits &= bits - 1;
                        row * stride
                    })
                })
            })
    }
}

impl fmt::Display for BitMatrix {
    /// Formats the BitMatrix in nalgebra-like style.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.rows == 0 || self.cols == 0 {
            return write!(f, "[ ]");
        }

        // Border width: each column takes 2 chars (digit + space), plus 1 for final space
        let border_width = self.cols * 2 + 1;

        writeln!(f, "  ┌{}┐", " ".repeat(border_width))?;
        for r in 0..self.rows {
            write!(f, "  │ ")?;
            for c in 0..self.cols {
                if self.get(r, c) {
                    write!(f, "1")?;
                } else {
                    write!(f, "0")?;
                }
                if c < self.cols - 1 {
                    write!(f, " ")?;
                }
            }
            writeln!(f, " │")?;
        }
        write!(f, "  └{}┘", " ".repeat(border_width))
    }
}

impl crate::matrix_like::MatrixLike<bool> for BitMatrix {
    type Owned = BitMatrix;

    #[inline]
    fn rows(&self) -> usize {
        BitMatrix::rows(self)
    }

    #[inline]
    fn cols(&self) -> usize {
        BitMatrix::cols(self)
    }

    #[inline]
    fn get(&self, row: usize, col: usize) -> bool {
        BitMatrix::get(self, row, col)
    }

    #[inline]
    fn transpose(&self) -> Self {
        BitMatrix::transpose(self)
    }
}

impl crate::matrix_like::MatrixLikeMut<bool> for BitMatrix {
    #[inline]
    fn set(&mut self, row: usize, col: usize, v: bool) {
        BitMatrix::set(self, row, col, v);
    }

    #[inline]
    fn swap_rows(&mut self, r1: usize, r2: usize) {
        BitMatrix::swap_rows(self, r1, r2);
    }
}

impl Mul<BitMatrix> for BitMatrix {
    type Output = BitMatrix;

    /// The M4RM product, on the current Rayon pool when the `parallel`
    /// feature is enabled and the shape admits row strips; see [`BitMatrix`].
    ///
    /// # Panics
    ///
    /// Panics if `self.cols() != rhs.rows()`.
    fn mul(self, rhs: BitMatrix) -> BitMatrix {
        crate::alg::matmul::multiply(crate::reference::Ordinary, &self, &rhs)
    }
}

impl Mul<&BitMatrix> for BitMatrix {
    type Output = BitMatrix;

    /// The M4RM product, on the current Rayon pool when the `parallel`
    /// feature is enabled and the shape admits row strips; see [`BitMatrix`].
    ///
    /// # Panics
    ///
    /// Panics if `self.cols() != rhs.rows()`.
    fn mul(self, rhs: &BitMatrix) -> BitMatrix {
        crate::alg::matmul::multiply(crate::reference::Ordinary, &self, rhs)
    }
}

impl Mul<BitMatrix> for &BitMatrix {
    type Output = BitMatrix;

    /// The M4RM product, on the current Rayon pool when the `parallel`
    /// feature is enabled and the shape admits row strips; see [`BitMatrix`].
    ///
    /// # Panics
    ///
    /// Panics if `self.cols() != rhs.rows()`.
    fn mul(self, rhs: BitMatrix) -> BitMatrix {
        crate::alg::matmul::multiply(crate::reference::Ordinary, self, &rhs)
    }
}

impl Mul<&BitMatrix> for &BitMatrix {
    type Output = BitMatrix;

    /// The M4RM product, on the current Rayon pool when the `parallel`
    /// feature is enabled and the shape admits row strips; see [`BitMatrix`].
    ///
    /// # Panics
    ///
    /// Panics if `self.cols() != rhs.rows()`.
    fn mul(self, rhs: &BitMatrix) -> BitMatrix {
        crate::alg::matmul::multiply(crate::reference::Ordinary, self, rhs)
    }
}

impl Mul<&crate::BitVec> for &BitMatrix {
    type Output = crate::BitVec;

    /// Matrix-vector product `A · x`, evaluated by [`BitMatrix::matvec`].
    ///
    /// # Panics
    ///
    /// Panics if `x.len() != self.cols()`.
    fn mul(self, x: &crate::BitVec) -> crate::BitVec {
        self.matvec(x)
    }
}

#[cfg(feature = "visualization")]
impl BitMatrix {
    /// Saves the matrix as a PNG image, one pixel per bit: unset bits black,
    /// set bits white.
    ///
    /// # Errors
    ///
    /// Returns [`image::ImageError`] if the file cannot be created or PNG
    /// encoding fails.
    pub fn save_image(&self, path: impl AsRef<std::path::Path>) -> Result<(), image::ImageError> {
        use image::{ImageBuffer, Rgb};

        const ZERO_COLOR: [u8; 3] = [0, 0, 0];
        const ONE_COLOR: [u8; 3] = [255, 255, 255];

        let mut img = ImageBuffer::new(self.cols as u32, self.rows as u32);

        for row in 0..self.rows {
            for col in 0..self.cols {
                let bit = self.get(row, col);
                let color = if bit { ONE_COLOR } else { ZERO_COLOR };
                img.put_pixel(col as u32, row as u32, Rgb(color));
            }
        }

        img.save(path)?;
        Ok(())
    }
}

/// XORs words `first..stride` of row `src` into row `dst` of row-major `data`
/// with `stride`-word rows; `dst != src`.
pub(crate) fn xor_row_from(data: &mut [u64], stride: usize, dst: usize, src: usize, first: usize) {
    let (dst, src) = distinct_rows(data, stride, dst, src);
    for (d, &s) in dst[first..].iter_mut().zip(&src[first..]) {
        *d ^= s;
    }
}

#[inline]
fn distinct_rows(data: &mut [u64], stride: usize, dst: usize, src: usize) -> (&mut [u64], &[u64]) {
    let (left, right) = data.split_at_mut(dst.max(src) * stride);
    let low = &mut left[dst.min(src) * stride..][..stride];
    let high = &mut right[..stride];
    if dst < src {
        (low, high)
    } else {
        (high, low)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn structural_tile_output_rows_fill_the_first_level_cache() {
        let tile = |l1d, line| {
            structural_macro_tile_blocks(crate::compute::HostCaches {
                l1d,
                l2: 1 << 20,
                line,
            })
        };
        assert_eq!(tile(32 << 10, 64), 8);
        assert_eq!(tile(48 << 10, 64), 12);
        assert_eq!(tile(128 << 10, 128), 16);
        assert_eq!(tile((32 << 10) - 1, 64), 7);
        assert_eq!(tile(1 << 10, 64), 1);
        assert_eq!(tile(32 << 10, 0), 512);
        assert_eq!(tile(0, 64), 1);
    }

    #[cfg(feature = "parallel")]
    #[test]
    fn library_pool_wait_preserves_transpose_observations() {
        crate::field::matrix::tests::assert_library_wait_preserves(
            || TRANSPOSE_EFFECTIVE_OBSERVATION.set(TransposeEffectiveObservation::Simple),
            || {
                TRANSPOSE_EFFECTIVE_OBSERVATION.set(TransposeEffectiveObservation::MacroTiled {
                    macro_tile_blocks: 8,
                })
            },
            || TRANSPOSE_EFFECTIVE_OBSERVATION.get(),
        );
    }

    #[test]
    #[should_panic(expected = "dst row index")]
    fn row_xor_checks_destination_before_self_clear() {
        BitMatrix::zeros(1, 0).row_xor(1, 1);
    }

    #[test]
    #[should_panic(expected = "src row index")]
    fn row_xor_checks_source_even_for_empty_rows() {
        BitMatrix::zeros(1, 0).row_xor(0, 1);
    }

    #[test]
    fn test_zeros() {
        let m = BitMatrix::zeros(5, 10);
        assert_eq!(m.rows(), 5);
        assert_eq!(m.cols(), 10);
        assert_eq!(m.stride_words(), 1);
    }

    #[test]
    fn test_identity() {
        let m = BitMatrix::identity(3);
        assert!(m.get(0, 0));
        assert!(m.get(1, 1));
        assert!(m.get(2, 2));
        assert!(!m.get(0, 1));
        assert!(!m.get(1, 0));
    }

    #[test]
    fn test_ones() {
        let m = BitMatrix::ones(3, 4);
        assert_eq!(m.rows(), 3);
        assert_eq!(m.cols(), 4);
        for r in 0..3 {
            for c in 0..4 {
                assert!(m.get(r, c), "Bit at ({}, {}) should be 1", r, c);
            }
        }
    }

    #[test]
    fn test_ones_edge_cases() {
        let m = BitMatrix::ones(1, 1);
        assert!(m.get(0, 0));

        // Non-word-aligned columns
        let m = BitMatrix::ones(2, 65);
        assert!(m.get(1, 64));
        let m = BitMatrix::ones(0, 0);
        assert_eq!(m.rows(), 0);
        assert_eq!(m.cols(), 0);
    }

    #[test]
    fn debug_reports_dimensions_without_matrix_contents() {
        const DEBUG_LIMIT: usize = 128;
        let rows = 32;

        for cols in [63, 64, 65] {
            let matrix = BitMatrix::ones(rows, cols);
            let debug = format!("{matrix:?}");

            assert!(debug.len() <= DEBUG_LIMIT, "{debug}");
            assert_eq!(debug, format!("BitMatrix {{ rows: {rows}, cols: {cols} }}"));
            assert!(format!("{matrix}").len() > DEBUG_LIMIT);
        }
    }

    #[test]
    fn test_get_set() {
        let mut m = BitMatrix::zeros(2, 3);
        m.set(0, 1, true);
        assert!(m.get(0, 1));
        assert!(!m.get(0, 0));

        m.set(0, 1, false);
        assert!(!m.get(0, 1));
    }

    #[test]
    fn swap_cols_matches_bitwise_swap() {
        let mut matrix = BitMatrix::zeros(9, 66);
        for row in 0..matrix.rows() {
            for col in 0..matrix.cols() {
                let bit = (col >> (row % 7)) & 1 != 0;
                matrix.set(row, col, bit ^ row.is_multiple_of(2));
            }
        }

        let columns = [0, 1, 63, 64, 65];
        for col1 in columns {
            for col2 in columns {
                for rows in [0..0, 3..4, 1..8, 0..9, 9..9] {
                    let mut expected = matrix.clone();
                    for row in rows.clone() {
                        expected.set(row, col1, matrix.get(row, col2));
                        expected.set(row, col2, matrix.get(row, col1));
                    }
                    let mut swapped = matrix.clone();
                    swapped.swap_cols(col1, col2, rows.clone());
                    assert_eq!(swapped, expected, "columns {col1}, {col2}, rows {rows:?}");
                }
            }
        }

        let mut empty = BitMatrix::zeros(0, matrix.cols());
        empty.swap_cols(0, 65, ..);
        assert_eq!(empty, BitMatrix::zeros(0, matrix.cols()));
    }

    #[test]
    fn count_ones_range_matches_bitwise_count() {
        let ends = [0, 1, 63, 64, 65, 66, 127, 128, 129, 4095, 4096, 4097];
        let len = 4097;
        let patterns = [
            crate::BitVec::ones(len),
            crate::BitVec::from_words(
                (0..len.div_ceil(64))
                    .map(|word| 0xA1B2_C3D4_E5F6_0789u64.rotate_left(word as u32))
                    .collect(),
                len,
            ),
        ];
        for bits in patterns {
            let original_words = bits.words().to_vec();
            let mut matrix = BitMatrix::zeros(2, len);
            matrix.row_words_mut(1).copy_from_slice(bits.words());
            for offset in [0, 1, 63, 64, 65, len] {
                let slice = bits.bit_slice(offset..);
                for start in ends.into_iter().filter(|&start| start <= slice.len()) {
                    for end in ends
                        .into_iter()
                        .filter(|&end| (start..=slice.len()).contains(&end))
                    {
                        let range = offset + start..offset + end;
                        let expected = range.clone().filter(|&bit| bits.get(bit)).count();
                        assert_eq!(bits.count_ones_range(range.clone()), expected);
                        assert_eq!(slice.count_ones_range(start..end), expected);
                        assert_eq!(matrix.row_count_ones_range(1, range), expected);
                    }
                }
            }
            assert_eq!(
                bits.count_ones_range(63..=65),
                (63..66).filter(|&i| bits.get(i)).count()
            );
            assert_eq!(bits.words(), original_words);
            assert_eq!(matrix.row_words(1), original_words);
        }
        assert_eq!(crate::BitVec::new().count_ones_range(..), 0);
        assert_eq!(BitMatrix::zeros(1, 0).row_count_ones_range(0, ..), 0);
    }

    #[test]
    fn tall_rref_returns_compact_storage() {
        use crate::PivotOrder;

        for cols in [0, 1, 63, 64, 65] {
            let input = BitMatrix::random_seeded(257, cols, 91);
            let check = |matrix: &BitMatrix| {
                assert_eq!(matrix.data.len(), input.data.len());
                assert!(matrix.data.capacity() <= input.data.capacity());
            };
            check(&input.rref().0);
            for order in [PivotOrder::LeftToRight, PivotOrder::RightToLeft] {
                check(&input.rref_with_order(order).matrix);
            }
        }
    }

    #[test]
    fn truncate_rows_keeps_the_prefix_and_allocation() {
        for cols in [0, 1, 63, 64, 65] {
            let mut original = BitMatrix::ones(5, cols);
            for row in 0..original.rows().min(cols) {
                original.set(row, row, false);
            }
            let mut matrix = original.clone();
            let ptr = matrix.data.as_ptr();
            let capacity = matrix.data.capacity();

            for limit in [6, 5, 3, 1, 0] {
                let rows = limit.min(original.rows());
                matrix.truncate_rows(limit);
                assert_eq!((matrix.rows(), matrix.cols()), (rows, cols));
                assert_eq!(matrix.stride_words(), original.stride_words());
                assert_eq!(matrix.data, original.data[..rows * matrix.stride_words()]);
                assert_eq!(matrix.data.as_ptr(), ptr);
                assert_eq!(matrix.data.capacity(), capacity);
            }
        }
    }

    #[test]
    fn test_mul_operator_identity() {
        let mut a = BitMatrix::zeros(3, 4);
        a.set(0, 1, true);
        a.set(1, 2, true);
        a.set(2, 3, true);

        let i = BitMatrix::identity(4);
        let c = &a * &i;

        assert_eq!(c.rows(), 3);
        assert_eq!(c.cols(), 4);
        for r in 0..3 {
            for col in 0..4 {
                assert_eq!(c.get(r, col), a.get(r, col));
            }
        }
    }

    #[test]
    fn test_mul_operator_owned() {
        let a = BitMatrix::identity(3);
        let b = BitMatrix::identity(3);
        let c = a * b;

        assert_eq!(c, BitMatrix::identity(3));
    }

    #[test]
    fn test_mul_operator_mixed_refs() {
        let a = BitMatrix::identity(2);
        let b = BitMatrix::identity(2);
        let c1 = a.clone() * &b;
        assert_eq!(c1, BitMatrix::identity(2));
        let c2 = &a * b.clone();
        assert_eq!(c2, BitMatrix::identity(2));
        let c3 = &a * &b;
        assert_eq!(c3, BitMatrix::identity(2));
    }

    #[test]
    fn test_mul_operator_rectangular() {
        let mut a = BitMatrix::zeros(2, 3);
        a.set(0, 0, true);
        a.set(0, 1, true);
        a.set(1, 1, true);
        a.set(1, 2, true);

        let mut b = BitMatrix::zeros(3, 2);
        b.set(0, 0, true);
        b.set(1, 1, true);
        b.set(2, 0, true);

        let c = &a * &b;

        assert_eq!(c.rows(), 2);
        assert_eq!(c.cols(), 2);
        assert!(c.get(0, 0));
        assert!(c.get(0, 1));
        assert!(c.get(1, 0));
        assert!(c.get(1, 1));
    }

    #[test]
    fn test_row_as_bitvec_identity() {
        let m = BitMatrix::identity(4);

        let row0 = m.row_as_bitvec(0);
        assert_eq!(row0.len(), 4);
        assert!(row0.get(0));
        assert!(!row0.get(1));
        assert!(!row0.get(2));
        assert!(!row0.get(3));

        let row2 = m.row_as_bitvec(2);
        assert_eq!(row2.len(), 4);
        assert!(!row2.get(0));
        assert!(!row2.get(1));
        assert!(row2.get(2));
        assert!(!row2.get(3));
    }

    #[test]
    fn test_row_as_bitvec_zeros() {
        let m = BitMatrix::zeros(3, 5);

        let row = m.row_as_bitvec(1);
        assert_eq!(row.len(), 5);
        for i in 0..5 {
            assert!(!row.get(i), "Bit {} should be false", i);
        }
    }

    #[test]
    fn test_row_as_bitvec_custom_pattern() {
        let mut m = BitMatrix::zeros(3, 5);
        m.set(1, 0, true);
        m.set(1, 2, true);
        m.set(1, 4, true);

        let row = m.row_as_bitvec(1);
        assert_eq!(row.len(), 5);
        assert!(row.get(0));
        assert!(!row.get(1));
        assert!(row.get(2));
        assert!(!row.get(3));
        assert!(row.get(4));
    }

    #[test]
    #[should_panic(expected = "out of bounds")]
    fn test_row_as_bitvec_out_of_bounds() {
        let m = BitMatrix::zeros(3, 4);
        let _ = m.row_as_bitvec(3);
    }

    #[test]
    fn test_col_as_bitvec_identity() {
        let m = BitMatrix::identity(4);

        let col0 = m.col_as_bitvec(0);
        assert_eq!(col0.len(), 4);
        assert!(col0.get(0));
        assert!(!col0.get(1));
        assert!(!col0.get(2));
        assert!(!col0.get(3));

        let col2 = m.col_as_bitvec(2);
        assert_eq!(col2.len(), 4);
        assert!(!col2.get(0));
        assert!(!col2.get(1));
        assert!(col2.get(2));
        assert!(!col2.get(3));
    }

    #[test]
    fn test_col_as_bitvec_zeros() {
        let m = BitMatrix::zeros(5, 3);

        let col = m.col_as_bitvec(1);
        assert_eq!(col.len(), 5);
        for i in 0..5 {
            assert!(!col.get(i), "Bit {} should be false", i);
        }
    }

    #[test]
    fn test_col_as_bitvec_custom_pattern() {
        let mut m = BitMatrix::zeros(5, 3);
        m.set(0, 1, true);
        m.set(2, 1, true);
        m.set(4, 1, true);

        let col = m.col_as_bitvec(1);
        assert_eq!(col.len(), 5);
        assert!(col.get(0));
        assert!(!col.get(1));
        assert!(col.get(2));
        assert!(!col.get(3));
        assert!(col.get(4));
    }

    #[test]
    #[should_panic(expected = "out of bounds")]
    fn test_col_as_bitvec_out_of_bounds() {
        let m = BitMatrix::zeros(3, 4);
        let _ = m.col_as_bitvec(4);
    }

    #[test]
    fn test_row_col_extraction_consistency() {
        let mut m = BitMatrix::zeros(4, 4);
        m.set(0, 1, true);
        m.set(1, 0, true);
        m.set(2, 3, true);
        m.set(3, 2, true);

        for r in 0..4 {
            let row = m.row_as_bitvec(r);
            for c in 0..4 {
                assert_eq!(
                    row.get(c),
                    m.get(r, c),
                    "Row extraction mismatch at ({}, {})",
                    r,
                    c
                );
            }
        }

        for c in 0..4 {
            let col = m.col_as_bitvec(c);
            for r in 0..4 {
                assert_eq!(
                    col.get(r),
                    m.get(r, c),
                    "Column extraction mismatch at ({}, {})",
                    r,
                    c
                );
            }
        }
    }

    use proptest::prelude::*;

    fn random_bitvec(len: usize, seed: u64) -> crate::BitVec {
        crate::BitVec::random_seeded(len, seed)
    }

    proptest! {
        #[test]
        fn prop_transpose_double_is_identity(
            rows in 0..130usize,
            cols in 0..130usize,
            seed in any::<u64>()
        ) {
            let m = BitMatrix::random_seeded(rows, cols, seed);
            let transposed_twice = m.transpose().transpose();
            prop_assert_eq!(transposed_twice, m);
        }

        #[test]
        fn prop_transpose_matvec_semantics(
            rows in 0..130usize,
            cols in 0..130usize,
            matrix_seed in any::<u64>(),
            vector_seed in any::<u64>()
        ) {
            let m = BitMatrix::random_seeded(rows, cols, matrix_seed);
            let v = random_bitvec(cols, vector_seed);

            let direct = m.matvec(&v);
            let via_transpose = m.transpose().matvec_transpose(&v);

            prop_assert_eq!(via_transpose, direct);
        }

        #[test]
        fn prop_row_extraction_preserves_values(
            rows in 1..20usize,
            cols in 1..20usize,
            seed in any::<u64>()
        ) {
            let m = BitMatrix::random_seeded(rows, cols, seed);

            for r in 0..rows {
                let row_vec = m.row_as_bitvec(r);
                assert_eq!(row_vec.len(), cols);

                for c in 0..cols {
                    assert_eq!(row_vec.get(c), m.get(r, c),
                        "Mismatch at ({}, {})", r, c);
                }
            }
        }

        #[test]
        fn prop_col_extraction_preserves_values(
            rows in 1..20usize,
            cols in 1..20usize,
            seed in any::<u64>()
        ) {
            let m = BitMatrix::random_seeded(rows, cols, seed);

            for c in 0..cols {
                let col_vec = m.col_as_bitvec(c);
                assert_eq!(col_vec.len(), rows);

                for r in 0..rows {
                    assert_eq!(col_vec.get(r), m.get(r, c),
                        "Mismatch at ({}, {})", r, c);
                }
            }
        }
    }
}

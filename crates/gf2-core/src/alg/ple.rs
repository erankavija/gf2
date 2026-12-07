//! Rank-revealing PLE decomposition of bit-packed GF(2) matrices.

use super::rref::{default_block_size, find_block_pivot_with, SingleTableUpdate};
use crate::field::Permutation;
use crate::BitMatrix;

/// Factors an `m × n` matrix as `P · L · E = A` and returns `(P, L, E, rank)`.
/// Row `i` of `A` is row `P.indices()[i]` of `L · E`. The `m × rank` factor
/// `L` is unit lower-trapezoidal. Each of the `rank` rows of `E` has a
/// leading one strictly to the right of the preceding row's pivot.
///
/// The default block width is the one [`super::rref::rref`] takes for a
/// square matrix of `n` columns within the L2 cache.
///
/// # Complexity
///
/// For fixed block width, at most `O(m + mn + m · rank · ⌈n/64⌉)` word
/// operations. After pivot search, each trailing row needs at most one packed
/// XOR per block.
/// The combination table uses `O(2ᵏ · ⌈n/64⌉)` words for block width `k`.
///
/// # Panics
///
/// Panics if a factor or table exceeds the maximum allocation size.
pub fn ple(matrix: &BitMatrix) -> (Permutation, BitMatrix, BitMatrix, usize) {
    ple_with_block_size(matrix, default_block_size(matrix.cols()))
}

/// Computes [`ple`] with a maximum of `block_size` pivots per combination
/// table, clamped to `1..=10`. Has the same complexity and allocation limits.
pub fn ple_with_block_size(
    matrix: &BitMatrix,
    block_size: usize,
) -> (Permutation, BitMatrix, BitMatrix, usize) {
    let (m, n) = (matrix.rows(), matrix.cols());
    let mut work = matrix.clone();
    let mut lower = BitMatrix::zeros(m, m.min(n));
    let mut rows: Vec<_> = (0..m).collect();
    let block_size = block_size.clamp(1, 10);
    let mut pivots = Vec::with_capacity(block_size);
    let mut update = SingleTableUpdate::new(work.stride_words());
    let mut rank = 0;
    let mut col = 0;
    while rank < m && col < n {
        let start = rank;
        // Keep the entire block of multipliers in one word of each L row.
        let shift = start % 64;
        let width = block_size.min(64 - shift);
        pivots.clear();
        while rank < m && col < n && pivots.len() < width {
            let record = |r, p| lower.set(r, p, true);
            let pivot = find_block_pivot_with::<true>(&mut work, start, rank, col, &pivots, record);
            if let Some(src) = pivot {
                work.swap_rows(rank, src);
                lower.swap_rows(rank, src);
                rows.swap(rank, src);
                lower.set(rank, rank, true);
                pivots.push(col);
                rank += 1;
            }
            col += 1;
        }
        if rank < m && !pivots.is_empty() {
            // Candidate probes may already have recorded earlier pivots.
            let lower_stride = lower.stride_words();
            let lower_rows = lower.row_words_block_mut(rank, m - rank);
            let record = |r, bits| {
                lower_rows[(r - rank) * lower_stride + start / 64] |= (bits as u64) << shift;
            };
            update.eliminate::<true>(&mut work, start, &pivots, pivots[0] / 64, record);
        }
    }

    if lower.cols() != rank {
        let mut compact = BitMatrix::zeros(m, rank);
        let words = compact.stride_words();
        for r in 0..m {
            compact
                .row_words_mut(r)
                .copy_from_slice(&lower.row_words(r)[..words]);
        }
        lower = compact;
    }
    let echelon = if rank == m {
        work
    } else {
        let mut e = BitMatrix::zeros(rank, n);
        for r in 0..rank {
            e.row_words_mut(r).copy_from_slice(work.row_words(r));
        }
        e
    };
    let permutation = Permutation::from_indices(rows).inverse();
    (permutation, lower, echelon, rank)
}

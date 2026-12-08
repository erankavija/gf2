//! Matrix inversion and solving over GF(2) by Gauss–Jordan elimination.
//! [`BitMatrix::inv`] reduces `[A | I]`, and [`invert_route`] reports its
//! elimination route. [`BitMatrix::solve`] reduces `[A | b]`.

use crate::alg::rref::{ascending_elimination, TableSchedule};
use crate::kernels::ops::xor_inplace;
use crate::matrix::BitMatrix;
use crate::{tuning, BitVec};

/// Conservative default for `dense_inverse.m4ri_min_dim()`, consumed by
/// [`crate::tuning::CoreTuning::CONSERVATIVE`]: [`BitMatrix::inv`] takes
/// the scalar path below the active profile value and the blocked path at
/// or above it.
pub const INVERT_M4RI_THRESHOLD: usize = 8;

/// The selected arm of the [`BitMatrix::inv`] dispatcher.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InvertRoute {
    /// Use the scalar Gauss–Jordan path.
    Scalar,
    /// Use the blocked M4RI path.
    M4ri,
}

/// Reports the [`BitMatrix::inv`] arm for a matrix of dimension `n`.
///
/// The comparison uses the active `dense_inverse.m4ri_min_dim()` profile
/// value: matrices with `n` strictly below it take the scalar path, at or
/// above it the blocked M4RI path.
#[must_use]
pub fn invert_route(n: usize) -> InvertRoute {
    invert_route_resolved(tuning::active().dense_inverse().m4ri_min_dim(), n)
}

/// Reports the [`BitMatrix::inv`] arm for a matrix of dimension `n` against an
/// already-resolved `m4ri_min_dim`.
fn invert_route_resolved(m4ri_min_dim: usize, n: usize) -> InvertRoute {
    if n < m4ri_min_dim {
        InvertRoute::Scalar
    } else {
        InvertRoute::M4ri
    }
}

impl BitMatrix {
    /// Inverts a square matrix over GF(2), or returns `None` if it is singular.
    /// [`invert_route`] selects scalar or blocked elimination on `[A | I]`.
    ///
    /// # Panics
    ///
    /// Panics if the matrix is not square.
    pub fn inv(&self) -> Option<BitMatrix> {
        let n = self.rows();
        assert_eq!(n, self.cols(), "coefficient matrix must be square");
        match invert_route(n) {
            InvertRoute::Scalar => scalar_inverse(self),
            InvertRoute::M4ri => self.inv_with_schedule(TableSchedule::for_shape(n, 2 * n)),
        }
    }

    /// Solves the square bit-packed system `A · x = b` over GF(2).
    ///
    /// Reduces `[A | b]` with [`Self::rref`] and returns the unique solution, or `None`
    /// if the matrix is singular.
    ///
    /// # Panics
    /// Panics if the matrix is not square or `b.len() != self.rows()`.
    ///
    /// # Complexity
    /// `O(n² × ⌈(n + 1) / 64⌉)` word operations for a dense system of order `n`,
    /// dominated by the packed RREF of the `n × (n + 1)` augmented matrix.
    pub fn solve(&self, b: &BitVec) -> Option<BitVec> {
        let n = self.rows();
        assert_eq!(n, self.cols(), "coefficient matrix must be square");
        assert_eq!(b.len(), n, "right-hand side length must match matrix order");

        let mut augmented = BitMatrix::zeros(n, n + 1);
        for row in 0..n {
            let coefficients = self.row_words(row);
            let dst = augmented.row_words_mut(row);
            dst[..coefficients.len()].copy_from_slice(coefficients);
            dst[n / 64] |= u64::from(b.get(row)) << (n % 64);
        }

        let result = augmented.rref_with_metadata();
        if result.pivot_cols.iter().copied().eq(0..n) {
            Some(result.matrix.col_as_bitvec(n))
        } else {
            None
        }
    }

    /// Inverts the matrix by blocked elimination on `[A | I]` with the given
    /// schedule. Returns `None` for a singular matrix.
    ///
    /// Costs O(n³ / 64) word operations plus up to `2^table_bits` table-row
    /// XORs per table.
    ///
    /// # Panics
    ///
    /// Panics if the matrix is not square.
    pub fn inv_with_schedule(&self, schedule: TableSchedule) -> Option<BitMatrix> {
        let n = self.rows();
        assert_eq!(n, self.cols(), "coefficient matrix must be square");
        if n == 0 {
            return Some(BitMatrix::zeros(0, 0));
        }

        let aug_cols = 2 * n;
        let mut aug = BitMatrix::zeros(n, aug_cols);
        for r in 0..n {
            let src_words = self.row_words(r);
            let stride_in = self.stride_words();
            let stride_out = aug.stride_words();
            let dst = aug.row_words_mut(r);
            dst[..stride_in].copy_from_slice(src_words);
            let bit = n + r;
            let word = bit / 64;
            let mask = 1u64 << (bit & 63);
            debug_assert!(word < stride_out);
            dst[word] |= mask;
        }

        // An invertible matrix has a pivot in every left-half column.
        if ascending_elimination(&mut aug, n, schedule, |_, _| {}).len() < n {
            return None;
        }

        let mut inv = BitMatrix::zeros(n, n);
        let inv_stride = inv.stride_words();
        let right_half_first_word = n / 64;
        let right_half_bit_offset = n & 63;

        for r in 0..n {
            let src = aug.row_words(r);
            let dst = inv.row_words_mut(r);

            if right_half_bit_offset == 0 {
                dst.copy_from_slice(
                    &src[right_half_first_word..right_half_first_word + inv_stride],
                );
            } else {
                let shift = right_half_bit_offset;
                let inv_shift = 64 - shift;
                for w in 0..inv_stride {
                    let lo = src[right_half_first_word + w] >> shift;
                    let hi_word_idx = right_half_first_word + w + 1;
                    let hi = if hi_word_idx < src.len() {
                        src[hi_word_idx] << inv_shift
                    } else {
                        0
                    };
                    dst[w] = lo | hi;
                }
            }
        }
        let tail_bits = inv.cols() % 64;
        if tail_bits != 0 {
            let mask = (1u64 << tail_bits) - 1;
            let last_word = inv.stride_words() - 1;
            for r in 0..n {
                let words = inv.row_words_mut(r);
                words[last_word] &= mask;
            }
        }

        Some(inv)
    }
}

/// Scalar Gauss–Jordan reference for inversion tests.
#[doc(hidden)]
#[cfg(any(test, feature = "test-support"))]
pub fn invert_scalar(m: &BitMatrix) -> Option<BitMatrix> {
    scalar_inverse(m)
}

fn scalar_inverse(m: &BitMatrix) -> Option<BitMatrix> {
    let n = m.rows();
    if n != m.cols() {
        return None;
    }
    if n == 0 {
        return Some(BitMatrix::zeros(0, 0));
    }

    let mut aug = BitMatrix::zeros(n, 2 * n);
    for r in 0..n {
        for c in 0..n {
            aug.set(r, c, m.get(r, c));
        }
        aug.set(r, n + r, true);
    }

    for col in 0..n {
        let pivot_row = aug.find_pivot_row(col, col)?;
        if pivot_row != col {
            aug.swap_rows(col, pivot_row);
        }

        for r in 0..n {
            if r != col && aug.get(r, col) {
                let pivot: Vec<u64> = aug.row_words(col).to_vec();
                let row_r = aug.row_words_mut(r);
                xor_inplace(row_r, &pivot);
            }
        }
    }

    let mut inv = BitMatrix::zeros(n, n);
    for r in 0..n {
        for c in 0..n {
            inv.set(r, c, aug.get(r, n + c));
        }
    }
    Some(inv)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alg::m4rm::multiply;

    fn random_matrix(n: usize, seed: u64) -> BitMatrix {
        BitMatrix::random_seeded(n, n, seed)
    }

    fn substitute(a: &BitMatrix, x: &BitVec) -> BitVec {
        let mut b = BitVec::with_capacity(a.rows());
        for row in 0..a.rows() {
            let bit = (0..a.cols()).fold(false, |sum, col| sum ^ (a.get(row, col) & x.get(col)));
            b.push_bit(bit);
        }
        b
    }

    #[test]
    fn test_solve_at_word_boundaries() {
        use rand::{rngs::StdRng, Rng, SeedableRng};

        let mut rng = StdRng::seed_from_u64(0x0005_01ce);
        for n in [0, 1, 63, 64, 65] {
            for _ in 0..4 {
                let mut a = BitMatrix::identity(n);
                if n > 1 {
                    for _ in 0..4 * n {
                        let src = rng.gen_range(0..n);
                        let dst = (src + rng.gen_range(1..n)) % n;
                        a.row_xor(dst, src);
                        a.swap_rows(dst, src);
                    }
                }

                let expected = BitVec::random(n, &mut rng);
                let mut b = substitute(&a, &expected);
                let x = a
                    .solve(&b)
                    .expect("elementary row operations preserve invertibility");
                assert_eq!(substitute(&a, &x), b, "n={n}");
                assert_eq!(x, expected, "n={n}");

                if n > 0 {
                    a.row_words_mut(n - 1).fill(0);
                    b.set(n - 1, false);
                    assert_eq!(a.solve(&b), None, "compatible singular system n={n}");
                    b.set(n - 1, true);
                    assert_eq!(a.solve(&b), None, "RHS column pivots at n={n}");
                }
            }
        }
    }

    #[test]
    #[should_panic(expected = "coefficient matrix must be square")]
    fn test_solve_rejects_non_square_matrix() {
        let _ = BitMatrix::zeros(1, 2).solve(&BitVec::zeros(1));
    }

    #[test]
    #[should_panic(expected = "right-hand side length must match matrix order")]
    fn test_solve_rejects_wrong_rhs_length() {
        let _ = BitMatrix::identity(1).solve(&BitVec::zeros(0));
    }

    #[test]
    fn test_blocked_inverse_matches_scalar_identity() {
        for n in [0usize, 1, 7, 8, 9, 63, 64, 65, 127, 128, 129] {
            let id = BitMatrix::identity(n);
            let m4ri = id
                .inv_with_schedule(TableSchedule::for_shape(n, 2 * n))
                .expect("identity should invert");
            let scalar = invert_scalar(&id).expect("identity should invert");
            assert_eq!(m4ri, scalar, "identity n={n} mismatch");
            assert_eq!(m4ri, id, "inverse of identity is identity");
        }
    }

    #[test]
    fn test_blocked_inverse_matches_scalar_random() {
        for &n in &[1usize, 7, 8, 9, 63, 64, 65, 127, 128, 129, 200, 256] {
            let mut matched = false;
            for seed in 0..16u64 {
                let m = random_matrix(n, 0x00a8_47cf_0000 ^ (seed << 8) ^ (n as u64));
                let scalar = match invert_scalar(&m) {
                    Some(inv) => inv,
                    None => continue,
                };
                let m4ri = m
                    .inv_with_schedule(TableSchedule::for_shape(m.rows(), 2 * m.cols()))
                    .expect("matched scalar should also invert");
                assert_eq!(m4ri, scalar, "random n={n} seed={seed} mismatch");
                matched = true;
                break;
            }
            assert!(
                matched,
                "no invertible matrix found at n={n} across 16 seeds"
            );
        }
    }

    #[test]
    fn test_blocked_inverse_round_trips_via_multiply() {
        for &n in &[1usize, 8, 9, 64, 65, 128, 129] {
            for seed in 0..16u64 {
                let m = random_matrix(n, 0x9981 ^ (seed << 11) ^ (n as u64 * 17));
                if let Some(inv) =
                    m.inv_with_schedule(TableSchedule::for_shape(m.rows(), 2 * m.cols()))
                {
                    let product = multiply(&m, &inv);
                    let id = BitMatrix::identity(n);
                    assert_eq!(product, id, "m × m^-1 ≠ I at n={n} seed={seed}");
                    break;
                }
            }
        }
    }

    #[test]
    fn test_blocked_inverse_singular_returns_none() {
        for &n in &[1usize, 8, 64, 128] {
            let z = BitMatrix::zeros(n, n);
            assert!(
                z.inv_with_schedule(TableSchedule::for_shape(n, 2 * n))
                    .is_none(),
                "zero n={n}"
            );
            assert!(invert_scalar(&z).is_none(), "scalar zero n={n}");
        }
        let mut m = BitMatrix::identity(8);
        let row4 = m.row_words(4).to_vec();
        m.row_words_mut(5).copy_from_slice(&row4);
        assert!(
            m.inv_with_schedule(TableSchedule::for_shape(m.rows(), 2 * m.cols()))
                .is_none(),
            "duplicate-row n=8"
        );
        assert!(invert_scalar(&m).is_none(), "scalar duplicate-row n=8");
    }

    #[test]
    fn test_invert_dispatch_matches_explicit_paths() {
        let small = BitMatrix::identity(3);
        let dispatch = small.inv().unwrap();
        let scalar = invert_scalar(&small).unwrap();
        assert_eq!(dispatch, scalar, "dispatch < threshold should match scalar");
        for &n in &[INVERT_M4RI_THRESHOLD, 64, 129] {
            let id = BitMatrix::identity(n);
            let dispatch = id.inv().unwrap();
            let m4ri = id
                .inv_with_schedule(TableSchedule::for_shape(n, 2 * n))
                .unwrap();
            assert_eq!(
                dispatch, m4ri,
                "dispatch ≥ threshold should match m4ri (n={n})"
            );
        }
    }

    #[test]
    fn scalar_inverse_rejects_non_square() {
        assert!(invert_scalar(&BitMatrix::zeros(3, 4)).is_none());
    }
}

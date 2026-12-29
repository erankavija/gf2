//! Matrix inversion and solving over GF(2) by Gauss–Jordan elimination.
//! [`BitMatrix::inv`] reduces `[A | I]`, and [`invert_route`] reports its
//! elimination route. [`BitMatrix::solve`] uses packed PLE.

use crate::alg::rref::{ascending_rank, EliminationRows, TableSchedule};
use crate::kernels::ops::xor_inplace;
use crate::matrix::BitMatrix;
use crate::reference::{BitInverse, Choices, Ordinary};
use crate::{packed_window, BitVec};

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
/// Estimate work on dense full-rank input for a full table of `b` pivots
/// before fusion. Scalar elimination visits each of the `n − b` other rows
/// `b` times. M4RI builds `2^b` entries and visits each target once. Use
/// M4RI when saved visits exceed entries, `(b − 1)(n − b) > 2^b`. Ties
/// favor scalar to avoid table scratch.
///
/// Before cache limits, [`TableSchedule::for_shape`] minimizes `(2^b + n) / b`.
/// Width `b + 1` beats `b` at `n > (b − 1)·2^b`. Through order four the
/// width is at most two and the table cannot pay for itself. The first
/// saving occurs in the next interval, with three pivots per table.
/// [`BitInverse`] forces either path for one call.
#[must_use]
pub fn invert_route(n: usize) -> InvertRoute {
    const BITS: usize = 3;
    const FIRST_BLOCKED: usize = BITS + (1 << BITS) / (BITS - 1) + 1;
    if n < FIRST_BLOCKED {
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
        self.inv_dispatch(Ordinary)
    }

    pub(crate) fn inv_dispatch(&self, choice: impl Choices) -> Option<BitMatrix> {
        let n = self.rows();
        assert_eq!(n, self.cols(), "coefficient matrix must be square");
        let route = match choice.routes().bit_inverse {
            BitInverse::Automatic => invert_route(n),
            BitInverse::Scalar => InvertRoute::Scalar,
            BitInverse::M4ri => InvertRoute::M4ri,
        };
        match route {
            InvertRoute::Scalar => invert_scalar(self),
            InvertRoute::M4ri => {
                self.inv_schedule_dispatch(choice, TableSchedule::for_shape(n, 2 * n))
            }
        }
    }

    /// Solves the square bit-packed system `A · x = b` over GF(2).
    ///
    /// Returns `None` if the matrix is singular. One packed PLE and two
    /// substitutions cost `O(n² · ⌈n/64⌉)` word operations.
    ///
    /// # Panics
    /// Panics if the matrix is not square or the right-hand side length differs.
    pub fn solve(&self, b: &BitVec) -> Option<BitVec> {
        self.clone().ple().solve(b)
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
        self.inv_schedule_dispatch(Ordinary, schedule)
    }

    pub(crate) fn inv_schedule_dispatch(
        &self,
        choice: impl Choices,
        schedule: TableSchedule,
    ) -> Option<BitMatrix> {
        let n = self.rows();
        assert_eq!(n, self.cols(), "coefficient matrix must be square");
        if n == 0 {
            return Some(BitMatrix::zeros(0, 0));
        }

        let aug_cols = 2 * n;
        let mut storage = Vec::new();
        let mut aug = EliminationRows::zeroed(&mut storage, n, aug_cols);
        for r in 0..n {
            let src_words = self.row_words(r);
            let stride_in = self.stride_words();
            let dst = aug.row_words_mut(r);
            dst[..stride_in].copy_from_slice(src_words);
            let bit = n + r;
            let word = bit / 64;
            let mask = 1u64 << (bit & 63);
            dst[word] |= mask;
        }

        // An invertible matrix has a pivot in every left-half column.
        if ascending_rank(choice, &mut aug, n, schedule) < n {
            return None;
        }

        let stride = n.div_ceil(64);
        let mut words = Vec::with_capacity(n * stride);
        for r in 0..n {
            let row = aug.row_words(r);
            if n.is_multiple_of(64) {
                words.extend_from_slice(&row[stride..2 * stride]);
            } else {
                words.extend((0..stride).map(|word| packed_window(row, n + 64 * word)));
            }
        }
        Some(BitMatrix::from_row_words(n, n, words))
    }
}

/// Scalar Gauss–Jordan inversion. Returns `None` for a singular or non-square
/// matrix.
fn invert_scalar(m: &BitMatrix) -> Option<BitMatrix> {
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
    use crate::reference::Routes;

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
        for n in [1, 2, 4, 6, 7, 8, 9, 16, 32, 63, 64, 65, 129] {
            let mut singular = BitMatrix::identity(n);
            singular.set(n - 1, n - 1, false);
            let random = (0..4).map(|seed| random_matrix(n, 0x744 + seed + n as u64));
            for m in random.chain([BitMatrix::identity(n), singular]) {
                let dispatch = m.inv();
                assert_eq!(dispatch, invert_scalar(&m), "scalar n={n}");
                for choice in [BitInverse::Scalar, BitInverse::M4ri] {
                    let forced = Routes::AUTOMATIC.with_bit_inverse(choice).on(&m).inv();
                    assert_eq!(dispatch, forced, "{choice:?} n={n}");
                }
            }
        }
    }

    #[test]
    fn scalar_inverse_rejects_non_square() {
        assert!(invert_scalar(&BitMatrix::zeros(3, 4)).is_none());
    }
}

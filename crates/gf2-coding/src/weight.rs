//! Weight enumeration of binary linear codes and the MacWilliams transform.
//!
//! [`weight_distribution`] counts the codewords of each Hamming weight and
//! [`macwilliams`] maps the distribution of a code to that of its dual.
//! Enumeration is exponential in the dimension, so a code is analysed from
//! whichever of itself and its dual has the smaller dimension.

use crate::error::CodeError;
use gf2_core::alg::rref::rref;
use gf2_core::{BitMatrix, BitVec};

/// Weight distribution of the code spanned by the rows of `generators`:
/// entry `w` counts the codewords of Hamming weight `w`.
///
/// The rows may be dependent or zero. [`gf2_core::alg::rref::rref`] first
/// reduces them to an independent basis of rank `k`, at the cost its rustdoc
/// states. The walk then visits the `2^k` codewords in Gray-code order, so
/// each costs one row XOR and one popcount: `O(2^k · n / 64)` after the
/// reduction. `k` beyond the low 30s is impractical, and the transform of the
/// dual's distribution ([`macwilliams`]) replaces enumeration when `n - k` is
/// the smaller dimension.
///
/// # Panics
///
/// Panics if the rank of `generators` is 64 or more.
///
/// # Examples
///
/// The distribution of BCH(63, 45) from the `2^18` words of its dual:
///
/// ```
/// use gf2_coding::bch::{BinaryBchCode, DesignedDistance};
/// use gf2_coding::traits::block::ParityCheckMatrixAccess;
/// use gf2_coding::weight::{macwilliams, weight_distribution};
///
/// let code = BinaryBchCode::<u64>::primitive_narrow_sense_auto(
///     6,
///     DesignedDistance::try_from(7u64)?,
/// )?;
/// let dual = weight_distribution(&code.parity_check_matrix()?);
/// let primal = macwilliams(&dual)?;
/// assert_eq!(primal.iter().sum::<u128>(), 1 << 45);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn weight_distribution(generators: &BitMatrix) -> Vec<u128> {
    let reduced = rref(generators, false);
    assert!(
        reduced.rank < 64,
        "cannot enumerate a code of dimension {}",
        reduced.rank
    );
    let rows: Vec<BitVec> = (0..reduced.rank)
        .map(|r| reduced.reduced.row_as_bitvec(r))
        .collect();
    let mut counts = vec![0u128; generators.cols() + 1];
    let mut word = BitVec::zeros(generators.cols());
    counts[0] = 1;
    for step in 1u64..1 << rows.len() {
        word.bit_xor_into(&rows[step.trailing_zeros() as usize]);
        counts[word.count_ones()] += 1;
    }
    counts
}

/// Pascal's triangle rows `0..=n` in exact arithmetic.
fn binomials(n: usize) -> Result<Vec<Vec<i128>>, CodeError> {
    let mut rows: Vec<Vec<i128>> = vec![vec![1]];
    for m in 1..=n {
        let prev = &rows[m - 1];
        let row = (0..=m)
            .map(|k| {
                let left = if k > 0 { prev[k - 1] } else { 0 };
                let right = prev.get(k).copied().unwrap_or(0);
                left.checked_add(right).ok_or(CodeError::CountOverflow)
            })
            .collect::<Result<_, _>>()?;
        rows.push(row);
    }
    Ok(rows)
}

/// The distribution of the dual code from the distribution of the code,
/// by the MacWilliams identity
/// $B_w = \frac{1}{|C|} \sum_u A_u K_w(u)$ with the Krawtchouk polynomial
/// $K_w(u) = \sum_i (-1)^i \binom{u}{i}\binom{n-u}{w-i}$.
///
/// The transform is an involution, so it also maps a dual's distribution to
/// the primal's. Arithmetic is exact in 128-bit integers and costs `O(n^3)`
/// integer operations for length `n`.
///
/// # Errors
///
/// - [`CodeError::CountOverflow`] when an intermediate value exceeds the
///   128-bit range, which includes codes of more than `2^126` words.
/// - [`CodeError::NotAWeightDistribution`] when a result is not a
///   non-negative integer, which no code's distribution produces.
pub fn macwilliams(distribution: &[u128]) -> Result<Vec<u128>, CodeError> {
    let Some(n) = distribution.len().checked_sub(1) else {
        return Err(CodeError::NotAWeightDistribution);
    };
    let binomial = binomials(n)?;
    let size = distribution
        .iter()
        .try_fold(0u128, |acc, &a| acc.checked_add(a))
        .and_then(|total| i128::try_from(total).ok())
        .ok_or(CodeError::CountOverflow)?;
    if size == 0 {
        return Err(CodeError::NotAWeightDistribution);
    }
    (0..=n)
        .map(|w| {
            let mut sum = 0i128;
            for u in 0..=n {
                let mut krawtchouk = 0i128;
                for i in 0..=w {
                    let term = if i > u || w - i > n - u {
                        0
                    } else {
                        binomial[u][i]
                            .checked_mul(binomial[n - u][w - i])
                            .ok_or(CodeError::CountOverflow)?
                    };
                    krawtchouk = if i % 2 == 0 {
                        krawtchouk.checked_add(term)
                    } else {
                        krawtchouk.checked_sub(term)
                    }
                    .ok_or(CodeError::CountOverflow)?;
                }
                let a = i128::try_from(distribution[u]).map_err(|_| CodeError::CountOverflow)?;
                sum = a
                    .checked_mul(krawtchouk)
                    .and_then(|term| sum.checked_add(term))
                    .ok_or(CodeError::CountOverflow)?;
            }
            if sum < 0 || sum % size != 0 {
                return Err(CodeError::NotAWeightDistribution);
            }
            Ok((sum / size) as u128)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    /// Basis of the row space of `g` and of its dual (the null space of `g`),
    /// both read off the reduced row echelon form.
    fn basis_and_dual(g: &BitMatrix) -> (BitMatrix, BitMatrix) {
        let n = g.cols();
        let reduced = rref(g, false);
        let mut basis = BitMatrix::zeros(reduced.rank, n);
        for r in 0..reduced.rank {
            for c in (0..n).filter(|&c| reduced.reduced.get(r, c)) {
                basis.set(r, c, true);
            }
        }
        let free: Vec<usize> = (0..n).filter(|c| !reduced.pivot_cols.contains(c)).collect();
        let mut dual = BitMatrix::zeros(free.len(), n);
        for (d, &f) in free.iter().enumerate() {
            dual.set(d, f, true);
            for (r, &p) in reduced.pivot_cols.iter().enumerate() {
                if reduced.reduced.get(r, f) {
                    dual.set(d, p, true);
                }
            }
        }
        (basis, dual)
    }

    /// Direct enumeration of both a code and its dual at the word-boundary
    /// lengths, with dimensions `⌊n/2⌋` and `⌈n/2⌉`.
    #[test]
    #[ignore = "slow: enumerates 2^32-word codes at lengths 63 to 65"]
    fn transform_matches_enumeration_of_both_sides_at_word_boundary_lengths() {
        for (n, seed) in [(63usize, 63u64), (64, 64), (65, 65)] {
            let g = BitMatrix::random_seeded(n / 2, n, seed);
            let (basis, dual) = basis_and_dual(&g);
            assert_eq!(basis.rows(), n / 2, "seeded matrix is full rank");
            assert_eq!(dual.rows(), n - n / 2);
            let a = weight_distribution(&basis);
            let b = weight_distribution(&dual);
            assert_eq!(macwilliams(&a).unwrap(), b, "n = {n}");
            assert_eq!(macwilliams(&b).unwrap(), a, "n = {n}");
        }
    }

    #[test]
    fn distribution_of_repetition_and_even_weight_codes() {
        for n in [1usize, 2, 63, 64, 65] {
            let mut repetition = BitMatrix::zeros(1, n);
            (0..n).for_each(|c| repetition.set(0, c, true));
            let a = weight_distribution(&repetition);
            assert_eq!((a[0], a[n]), (1, 1));
            assert_eq!(a.iter().sum::<u128>(), 2);

            let even = macwilliams(&a).unwrap();
            let mut expected = vec![0u128; n + 1];
            for (w, slot) in expected.iter_mut().enumerate().step_by(2) {
                *slot = binomials(n).unwrap()[n][w] as u128;
            }
            assert_eq!(even, expected);
        }
    }

    #[test]
    fn dependent_and_zero_rows_do_not_change_the_distribution() {
        for n in [1usize, 5, 63, 64, 65] {
            let k = n.min(6);
            let independent = BitMatrix::random_seeded(k, n, n as u64);
            let expected = weight_distribution(&rref(&independent, false).reduced);
            // Rows: the originals, a duplicate, a zero row, and a sum of two.
            let mut padded = BitMatrix::zeros(k + 3, n);
            for r in 0..k {
                for c in (0..n).filter(|&c| independent.get(r, c)) {
                    padded.set(r, c, true);
                    if r == 0 {
                        padded.set(k, c, true);
                    }
                    if r < 2 {
                        let current = padded.get(k + 2, c);
                        padded.set(k + 2, c, !current);
                    }
                }
            }
            assert_eq!(weight_distribution(&padded), expected, "n = {n}");
            assert_eq!(
                expected.iter().sum::<u128>(),
                1 << rref(&independent, false).rank
            );
        }
    }

    #[test]
    fn empty_basis_is_the_zero_code() {
        for n in [0usize, 1, 64, 65] {
            let a = weight_distribution(&BitMatrix::zeros(0, n));
            assert_eq!(a[0], 1);
            assert_eq!(a.iter().sum::<u128>(), 1);
            let dual = macwilliams(&a).unwrap();
            let all: Vec<u128> = binomials(n).unwrap()[n]
                .iter()
                .map(|&c| c as u128)
                .collect();
            assert_eq!(dual, all);
        }
    }

    #[test]
    fn transform_reports_overflow_and_invalid_input() {
        assert_eq!(macwilliams(&[u128::MAX, 1]), Err(CodeError::CountOverflow));
        let mut huge = vec![0u128; 201];
        huge[0] = 1;
        assert_eq!(macwilliams(&huge), Err(CodeError::CountOverflow));
        assert_eq!(
            macwilliams(&[1, 1, 1]),
            Err(CodeError::NotAWeightDistribution)
        );
        assert_eq!(macwilliams(&[0, 0]), Err(CodeError::NotAWeightDistribution));
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(48))]
        /// Both distributions by enumeration agree with the transform.
        #[test]
        fn transform_matches_enumeration_of_the_dual(
            n in prop_oneof![Just(1usize), Just(2), 3usize..=18],
            k in 0usize..=18,
            seed in any::<u64>(),
        ) {
            let g = BitMatrix::random_seeded(k.min(n), n, seed);
            let (basis, dual) = basis_and_dual(&g);
            let a = weight_distribution(&basis);
            let b = weight_distribution(&dual);
            prop_assert_eq!(a.iter().sum::<u128>(), 1u128 << basis.rows());
            prop_assert_eq!(b.iter().sum::<u128>(), 1u128 << dual.rows());
            prop_assert_eq!(macwilliams(&a).unwrap(), b.clone());
            prop_assert_eq!(macwilliams(&b).unwrap(), a);
        }

        /// Fast-tier check at word-boundary lengths, where only the low-dimension
        /// side is enumerated: the transformed distribution is checked against
        /// its sum, the involution, and the weight-1 and weight-2 dual counts
        /// read off the columns of the basis. The full enumeration of both
        /// sides is the ignored test above.
        #[test]
        fn transform_is_consistent_at_word_boundary_lengths(
            n in prop_oneof![Just(63usize), Just(64), Just(65)],
            k in 0usize..=12,
            seed in any::<u64>(),
            copies in 0usize..4,
        ) {
            let mut g = BitMatrix::random_seeded(k, n, seed);
            for c in 0..copies {
                // Make column `n - 1 - c` repeat column `c` or vanish.
                for r in 0..k {
                    g.set(r, n - 1 - c, c % 2 == 0 && g.get(r, c));
                }
            }
            let (basis, _) = basis_and_dual(&g);
            let a = weight_distribution(&basis);
            let b = macwilliams(&a).unwrap();
            prop_assert_eq!(b.iter().sum::<u128>(), 1u128 << (n - basis.rows()));
            prop_assert_eq!(macwilliams(&b).unwrap(), a);

            let columns: Vec<Vec<bool>> = (0..n)
                .map(|c| (0..basis.rows()).map(|r| basis.get(r, c)).collect())
                .collect();
            let zero = columns.iter().filter(|c| c.iter().all(|&x| !x)).count();
            let pairs = (0..n)
                .flat_map(|i| (i + 1..n).map(move |j| (i, j)))
                .filter(|&(i, j)| columns[i] == columns[j])
                .count();
            prop_assert_eq!(b[1], zero as u128);
            prop_assert_eq!(b[2], pairs as u128);
        }
    }
}

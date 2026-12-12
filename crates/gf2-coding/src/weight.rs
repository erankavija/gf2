//! Weight enumeration and the MacWilliams transform for linear codes.
//!
//! [`weight_distribution`] counts packed binary words by Hamming weight.
//! [`weight_distribution_over`] enumerates the row space over any finite field
//! with canonical prime coordinates. Enumeration is exponential in the rank.
//! When the dual is smaller, enumerate it and recover the original distribution
//! with [`macwilliams`] for binary codes or [`macwilliams_over`] for any field.

use crate::error::CodeError;
use gf2_core::field::FieldId;
use gf2_core::{BitMatrix, BitVec};

mod enumerate;
pub use enumerate::weight_distribution_over;

/// Weight distribution of the code spanned by the rows of `generators`:
/// entry `w` counts the codewords of Hamming weight `w`.
///
/// The rows may be dependent or zero. [`BitMatrix::rref`] first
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
    let (reduced, rank) = generators.rref();
    assert!(rank < 64, "cannot enumerate a code of dimension {rank}");
    let rows: Vec<BitVec> = (0..rank).map(|r| reduced.row_as_bitvec(r)).collect();
    let mut counts = vec![0u128; generators.cols() + 1];
    let mut word = BitVec::zeros(generators.cols());
    counts[0] = 1;
    for step in 1u64..1 << rows.len() {
        word.xor_into(&rows[step.trailing_zeros() as usize]);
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

/// Returns the Hamming weight distribution of the dual of a binary linear code.
///
/// # Errors
///
/// See [`macwilliams_over`].
pub fn macwilliams(distribution: &[u128]) -> Result<Vec<u128>, CodeError> {
    transform(distribution, 1)
}

/// Returns the Hamming weight distribution of the Euclidean dual of a linear code.
///
/// Entry `w` counts the words of weight `w`; the slice has `n + 1` entries
/// for code length `n`. For field order $q$ and input counts $A_u$, output
/// entry $w$ is the coefficient of $z^w$ in
/// $\sum_{u=0}^n A_u(1+(q-1)z)^{n-u}(1-z)^u$ divided by $\sum_{u=0}^n A_u$.
/// The same transform recovers the original distribution from the dual's.
///
/// The transform costs `O(n^3)` integer operations and `O(n^2)` space.
/// The order $q$ is represented as `u128`. The number of nonzero symbols
/// $q-1$, input total, and all intermediate values must fit in `i128`,
/// even when the final counts fit in `u128`.
///
/// # Errors
///
/// - [`CodeError::CountOverflow`] when the order, number of nonzero symbols,
///   or checked intermediate exceeds its range.
/// - [`CodeError::NotAWeightDistribution`] for empty or zero-total input or
///   a negative or fractional output coefficient. These checks validate
///   the arithmetic only.
pub fn macwilliams_over(field: &FieldId, distribution: &[u128]) -> Result<Vec<u128>, CodeError> {
    let nonzero_symbols = field
        .order()
        .and_then(|order| i128::try_from(order - 1).ok())
        .ok_or(CodeError::CountOverflow)?;
    transform(distribution, nonzero_symbols)
}

fn transform(distribution: &[u128], nonzero_symbols: i128) -> Result<Vec<u128>, CodeError> {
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
    let mut symbol_powers = vec![1i128; n + 1];
    for exponent in 1..=n {
        symbol_powers[exponent] = symbol_powers[exponent - 1]
            .checked_mul(nonzero_symbols)
            .ok_or(CodeError::CountOverflow)?;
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
                            .and_then(|term| term.checked_mul(symbol_powers[w - i]))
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
    use gf2_core::field::{Basis, ModulusId};
    use proptest::prelude::*;

    /// Basis of the row space of `g` and of its dual (the null space of `g`),
    /// both read off the reduced row echelon form.
    fn basis_and_dual(g: &BitMatrix) -> (BitMatrix, BitMatrix) {
        let n = g.cols();
        let reduced = g.rref_with_metadata();
        let mut basis = BitMatrix::zeros(reduced.rank, n);
        for r in 0..reduced.rank {
            for c in (0..n).filter(|&c| reduced.matrix.get(r, c)) {
                basis.set(r, c, true);
            }
        }
        let free: Vec<usize> = (0..n).filter(|c| !reduced.pivot_cols.contains(c)).collect();
        let mut dual = BitMatrix::zeros(free.len(), n);
        for (d, &f) in free.iter().enumerate() {
            dual.set(d, f, true);
            for (r, &p) in reduced.pivot_cols.iter().enumerate() {
                if reduced.matrix.get(r, f) {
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
            let expected = weight_distribution(&independent.rref().0);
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
            assert_eq!(expected.iter().sum::<u128>(), 1 << independent.rank());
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

    fn quotient_id(characteristic: u64, coefficients: Vec<u64>) -> FieldId {
        let base = FieldId::prime(characteristic).unwrap();
        let modulus = ModulusId::new(&base, coefficients).unwrap();
        FieldId::quotient(base, modulus, Basis::Polynomial).unwrap()
    }

    fn expansion(distribution: &[u128], order: i128) -> Vec<u128> {
        let n = distribution.len() - 1;
        let mut numerator = vec![0i128; n + 1];
        for (u, &count) in distribution.iter().enumerate() {
            let mut term = vec![0i128; n + 1];
            term[0] = count as i128;
            for degree in 0..n {
                let slope = if degree < u { -1 } else { order - 1 };
                for w in (1..=degree + 1).rev() {
                    term[w] += slope * term[w - 1];
                }
            }
            for (sum, coefficient) in numerator.iter_mut().zip(term) {
                *sum += coefficient;
            }
        }
        let size = distribution.iter().sum::<u128>() as i128;
        numerator
            .into_iter()
            .map(|coefficient| {
                assert!(coefficient >= 0 && coefficient % size == 0);
                (coefficient / size) as u128
            })
            .collect()
    }

    #[test]
    fn transform_over_fields_matches_expansion_and_round_trips() {
        let fields = [
            (2, FieldId::prime(2).unwrap()),
            (3, FieldId::prime(3).unwrap()),
            (4, quotient_id(2, vec![1, 1, 1])),
            (5, FieldId::prime(5).unwrap()),
            (9, quotient_id(3, vec![1, 0, 1])),
        ];
        for (order, field) in fields {
            for n in 0..=6 {
                let mut zero = vec![0; n + 1];
                zero[0] = 1;
                let full = expansion(&zero, order);
                let mut repetition = zero.clone();
                if n != 0 {
                    repetition[n] = (order - 1) as u128;
                }
                for distribution in [zero, full, repetition] {
                    let dual = macwilliams_over(&field, &distribution).unwrap();
                    assert_eq!(
                        dual,
                        expansion(&distribution, order),
                        "q = {order}, n = {n}"
                    );
                    assert_eq!(macwilliams_over(&field, &dual).unwrap(), distribution);
                    if order == 2 {
                        assert_eq!(macwilliams(&distribution).unwrap(), dual);
                    }
                }
            }
        }
    }

    #[test]
    fn transform_depends_only_on_order() {
        use gf2_core::field::{BinaryPrimeExt, FieldExtension, FieldIdentity};
        use gf2_core::gf2m::{Gf2mField, Gf2mWide, Gf2mWideConfig};

        struct Gf4Config;
        impl Gf2mWideConfig<1> for Gf4Config {
            const M: usize = 2;
            const MODULUS: [u64; 1] = [0b11];
        }

        let static_id = Gf2mWide::<1, Gf4Config>::field_id_hint().unwrap();
        let runtime = BinaryPrimeExt::new(Gf2mField::new(2, 0b111)).unwrap();
        assert_eq!(
            macwilliams_over(&static_id, &[1, 0, 0, 3]).unwrap(),
            macwilliams_over(runtime.ext_id(), &[1, 0, 0, 3]).unwrap()
        );

        let first = quotient_id(3, vec![1, 0, 1]);
        let second = quotient_id(3, vec![2, 1, 1]);
        assert_ne!(first, second);
        assert_eq!(
            macwilliams_over(&first, &[1, 0, 0, 8]).unwrap(),
            macwilliams_over(&second, &[1, 0, 0, 8]).unwrap()
        );
    }

    #[test]
    fn transform_preserves_binary_range_for_full_code() {
        let n = 85;
        let mut zero = vec![0; n + 1];
        zero[0] = 1;
        let full = expansion(&zero, 2);
        assert_eq!(macwilliams(&full).unwrap(), zero);
        assert_eq!(
            macwilliams_over(&FieldId::prime(2).unwrap(), &full).unwrap(),
            zero
        );
    }

    #[test]
    fn transform_over_fields_checks_input_and_intermediates() {
        let ternary = FieldId::prime(3).unwrap();
        for invalid in [&[][..], &[0, 0], &[0, 1], &[1, 1]] {
            assert_eq!(
                macwilliams_over(&ternary, invalid),
                Err(CodeError::NotAWeightDistribution)
            );
        }
        for overflow in [[u128::MAX, 1], [1u128 << 127, 0]] {
            assert_eq!(
                macwilliams_over(&ternary, &overflow),
                Err(CodeError::CountOverflow)
            );
        }
        let gf9 = quotient_id(3, vec![1, 0, 1]);
        for n in [42, 43] {
            let mut zero = vec![0; n + 1];
            zero[0] = 1;
            assert_eq!(macwilliams_over(&gf9, &zero), Err(CodeError::CountOverflow));
        }

        let mut modulus = vec![0; 129];
        for exponent in [0, 1, 2, 7, 128] {
            modulus[exponent] = 1;
        }
        let wide = quotient_id(2, modulus);
        assert_eq!(wide.order(), None);
        assert_eq!(macwilliams_over(&wide, &[1]), Err(CodeError::CountOverflow));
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

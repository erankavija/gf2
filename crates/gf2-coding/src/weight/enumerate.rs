use crate::error::CodeError;
use gf2_core::field::{matrix::FieldMatrix, FieldIdentity};
use gf2_core::{BitMatrix, BitVec};

/// Weight distribution of the code spanned by the rows of `generators`:
/// entry `w` counts the codewords of Hamming weight `w`.
///
/// The rows may be dependent or zero. [`BitMatrix::rref`] first
/// reduces them to an independent basis of rank `k`, at the cost its rustdoc
/// states. The walk then visits the `2^k` codewords in Gray-code order, so
/// each costs one row XOR and one popcount: `O(2^k · n / 64)` after the
/// reduction. `k` beyond the low 30s is impractical, and the transform of the
/// dual's distribution ([`super::macwilliams`]) replaces enumeration when `n - k` is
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

/// Counts the distinct words of each Hamming weight in the row space of
/// `generators`. Entry `w` counts words with `w` nonzero symbols. Rank zero,
/// including either empty dimension, gives just the zero word.
///
/// For rank `r`, length `n` and field order `q = p^d`, the walk after
/// [row reduction](FieldMatrix::echelon_form) takes `O(n · q^r)` field
/// operations and stores `O(n · r · d)` field elements. For packed binary
/// generators use [`super::weight_distribution`].
///
/// # Errors
///
/// Returns [`CodeError::CountOverflow`] before traversal if `q^r` exceeds
/// `u128::MAX`, or [`CodeError::UnsupportedSize`] if the histogram cannot
/// be represented as a vector.
///
/// # Panics
///
/// Field arithmetic may panic if entries come from different runtime fields.
pub fn weight_distribution_over<F: FieldIdentity>(
    generators: &FieldMatrix<F>,
) -> Result<Vec<u128>, CodeError> {
    let n = generators.cols();
    let size = n as u128 + 1;
    if size > (isize::MAX as usize / size_of::<u128>()) as u128 {
        return Err(CodeError::UnsupportedSize { size });
    }
    let mut counts = vec![0; n + 1];
    counts[0] = 1;
    let (basis, rank) = generators.echelon_form();
    if rank == 0 {
        return Ok(counts);
    }

    let witness = &basis.row(0)[0];
    let field = witness.field_id();
    let words = field
        .order()
        .and_then(|q| q.checked_pow(u32::try_from(rank).ok()?))
        .ok_or(CodeError::CountOverflow)?;

    // Scale each independent row by every prime-coordinate unit vector.
    // These r·d rows form a basis of the same code over the prime field.
    let mut increments = Vec::with_capacity(rank * field.degree());
    let mut coords = vec![0; field.degree()];
    for j in 0..coords.len() {
        coords[j] = 1;
        let scalar = witness
            .from_prime_coords(&coords)
            .expect("canonical basis vector");
        coords[j] = 0;
        for i in 0..rank {
            increments.push(
                basis
                    .row(i)
                    .iter()
                    .map(|x| x.clone() * &scalar)
                    .collect::<Vec<_>>(),
            );
        }
    }

    // Base-p counter digits a_i encode coefficients a_i - a_{i+1} mod p
    // (zero above the top digit). This is invertible, and a carry increments
    // only the coefficient at the last changed digit.
    let p = field.characteristic();
    let mut digits = vec![0u64; increments.len()];
    let mut word = vec![witness.zero_like(); n];
    for _ in 1..words {
        let mut i = 0;
        while digits[i] == p - 1 {
            digits[i] = 0;
            i += 1;
        }
        digits[i] += 1;
        let mut weight = 0;
        for (x, delta) in word.iter_mut().zip(&increments[i]) {
            *x += delta;
            weight += usize::from(!x.is_zero());
        }
        counts[weight] += 1;
    }
    Ok(counts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::weight::weight_distribution;
    use gf2_core::{gf2m::Gf2mField, gfp::Fp, BitMatrix};
    use std::collections::HashSet;

    #[test]
    fn ternary_dependencies_match_deduplicated_combinations() {
        let rows = [
            [1, 0, 2, 1],
            [0, 1, 1, 1],
            [0, 0, 0, 0],
            [1, 0, 2, 1],
            [2, 1, 2, 0],
        ];
        let g = FieldMatrix::from_row_major(
            rows.len(),
            4,
            rows.into_iter().flatten().map(Fp::<3>::new).collect(),
        );
        let mut words = HashSet::new();
        for mut index in 0..3u64.pow(rows.len() as u32) {
            let mut word = [0; 4];
            for row in rows {
                for (x, y) in word.iter_mut().zip(row) {
                    *x = (*x + (index % 3) * y) % 3;
                }
                index /= 3;
            }
            words.insert(word);
        }
        let mut expected = [0u128; 5];
        for word in words {
            expected[word.iter().filter(|&&x| x != 0).count()] += 1;
        }
        assert_eq!(expected.iter().sum::<u128>(), 9);
        assert_eq!(weight_distribution_over(&g).unwrap(), expected);
    }

    #[test]
    fn runtime_extension_visits_coefficients_outside_the_prime_subfield() {
        let field = Gf2mField::new(2, 0b111);
        let g = FieldMatrix::from_row_major(
            2,
            4,
            [1, 0, 1, 1, 0, 1, 1, 2]
                .map(|x| field.element(x))
                .into_iter()
                .collect(),
        );
        // Each coordinate vanishes on a different line in GF(4)^2.
        assert_eq!(weight_distribution_over(&g).unwrap(), [1, 0, 0, 12, 3]);
    }

    #[test]
    fn runtime_zero_code_including_empty_shapes() {
        let field = Gf2mField::new(2, 0b111);
        for (m, n) in [(0, 0), (0, 3), (2, 0), (2, 3)] {
            let g = FieldMatrix::new(m, n, field.element(0));
            let mut expected = vec![0; n + 1];
            expected[0] = 1;
            assert_eq!(weight_distribution_over(&g).unwrap(), expected);
        }
    }

    #[test]
    fn empty_matrix_with_unrepresentable_histogram_size() {
        let g = FieldMatrix::<Fp<3>>::zeros(0, usize::MAX);
        assert_eq!(
            weight_distribution_over(&g),
            Err(CodeError::UnsupportedSize {
                size: usize::MAX as u128 + 1
            })
        );
    }

    #[test]
    fn overflow_depends_on_rank_instead_of_row_count() {
        assert_eq!(
            weight_distribution_over(&FieldMatrix::<Fp<2>>::identity(128)),
            Err(CodeError::CountOverflow)
        );
        assert_eq!(
            weight_distribution_over(&FieldMatrix::<Fp<2>>::ones(128, 1)).unwrap(),
            [1, 1]
        );
    }

    #[test]
    fn agrees_with_packed_binary_at_word_boundaries() {
        for n in [0, 1, 63, 64, 65] {
            let packed = BitMatrix::random_seeded(6, n, n as u64);
            let mut g = FieldMatrix::<Fp<2>>::zeros(packed.rows(), n);
            for r in 0..packed.rows() {
                for c in 0..n {
                    g.set(r, c, Fp::new(packed.get(r, c).into()));
                }
            }
            assert_eq!(
                weight_distribution_over(&g).unwrap(),
                weight_distribution(&packed)
            );
        }
    }
}

use crate::error::CodeError;
use gf2_core::field::{matrix::FieldMatrix, FieldIdentity};
use gf2_core::BitMatrix;

mod binary;
mod packed;

/// Counts distinct binary words of each Hamming weight in the row space of
/// `generators`. Entry `w` counts the words of weight `w`.
///
/// Single-word rows with distinct leading bits already form a basis.
/// Otherwise [row reduction](BitMatrix::rref) finds one. At rank `k`, Gray
/// traversal takes `O(2^k · ⌈n/64⌉)` word operations. For `n ≤ 64` it groups words in
/// cosets (see [`WeightEnumerationOptions`]). The `parallel` feature partitions
/// the walk over the active Rayon pool. For `n - k < k`, enumerating the dual and applying
/// [the MacWilliams transform](super::macwilliams) reduces the exponent.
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
    WeightEnumerationOptions::default().weight_distribution(generators)
}

/// Counts the distinct words of each Hamming weight in the row space of
/// `generators`. Entry `w` counts words with `w` nonzero symbols. Rank zero,
/// including either empty dimension, gives just the zero word.
///
/// After [row reduction](FieldMatrix::echelon_form) to rank `r`, the walk
/// counts one representative per line of the code. For length `n` and
/// order `q = p^d`, it takes `O(n · (r · d + (q^r - 1)/(q - 1)))` field
/// operations and stores `O(n · r · d)` field elements. For packed binary
/// generators use [`weight_distribution`]. See [`WeightEnumerationOptions`]
/// to adjust grouping and lookup size.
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
    WeightEnumerationOptions::default().weight_distribution_over(generators)
}

/// Controls grouping and lookup size for single-word weight enumeration.
/// The free functions use the defaults. Tuning changes the traversal, while
/// each word still contributes once to the histogram.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WeightEnumerationOptions {
    binary_low_rows: usize,
    packed_lookup_words: usize,
}

impl Default for WeightEnumerationOptions {
    fn default() -> Self {
        Self {
            binary_low_rows: binary::default_low_rows(),
            packed_lookup_words: packed::DEFAULT_LOOKUP_WORDS,
        }
    }
}

impl WeightEnumerationOptions {
    /// Groups binary words into cosets of size `2^min(rows, rank)`.
    /// The default fits up to 16 masks in one cache line. Zero visits
    /// one word at a time. Both binary matrix representations use this setting.
    ///
    /// # Panics
    ///
    /// Panics if `rows` exceeds four.
    #[must_use]
    pub fn with_binary_low_rows(mut self, rows: usize) -> Self {
        assert!(rows <= binary::MAX_LOW_ROWS, "at most four binary low rows");
        self.binary_low_rows = rows;
        self
    }

    /// Limits precomputation to `words` entries per bit plane for
    /// nonbinary fields of order at most 64. The default allows one entry
    /// per bit of a packed word. A limit of one disables precomputation.
    ///
    /// # Panics
    ///
    /// Panics if `words` is outside `1..=64`.
    #[must_use]
    pub fn with_packed_lookup_words(mut self, words: usize) -> Self {
        assert!(
            (1..=packed::DEFAULT_LOOKUP_WORDS).contains(&words),
            "expected 1 to 64 lookup words"
        );
        self.packed_lookup_words = words;
        self
    }

    /// Counts binary words with the configured grouping. See
    /// [`weight_distribution`] for the histogram and complexity.
    ///
    /// # Panics
    ///
    /// Panics if the rank is 64 or more.
    pub fn weight_distribution(self, generators: &BitMatrix) -> Vec<u128> {
        if generators.stride_words() == 1 && generators.rows() < u64::BITS as usize {
            let mut rows = [0; u64::BITS as usize];
            let rows = &mut rows[..generators.rows()];
            let mut pivots = 0u64;
            for (i, row) in rows.iter_mut().enumerate() {
                *row = generators.row_words(i)[0];
                pivots |= *row & row.wrapping_neg();
            }
            if pivots.count_ones() as usize == rows.len() {
                return binary::single_word(rows, generators.cols(), self.binary_low_rows);
            }
        }
        let (reduced, rank) = generators.rref();
        assert!(rank < 64, "cannot enumerate a code of dimension {rank}");
        if generators.cols() <= u64::BITS as usize {
            let rows: Vec<_> = (0..rank).map(|r| reduced.row_words(r)[0]).collect();
            return binary::single_word(&rows, generators.cols(), self.binary_low_rows);
        }
        let mut counts = vec![0u128; generators.cols() + 1];
        let mut word = vec![0u64; generators.cols().div_ceil(64)];
        counts[0] = 1;
        for step in 1u64..1 << rank {
            let row = reduced.row_words(step.trailing_zeros() as usize);
            let mut weight = 0;
            for (x, y) in word.iter_mut().zip(row) {
                *x ^= y;
                weight += x.count_ones() as usize;
            }
            counts[weight] += 1;
        }
        counts
    }

    /// Counts distinct row-space words with the configured traversal.
    /// See [`weight_distribution_over`] for the histogram and complexity.
    ///
    /// # Errors
    ///
    /// Returns the same count and size errors as [`weight_distribution_over`].
    ///
    /// # Panics
    ///
    /// Field arithmetic may panic if entries come from different runtime fields.
    pub fn weight_distribution_over<F: FieldIdentity>(
        self,
        generators: &FieldMatrix<F>,
    ) -> Result<Vec<u128>, CodeError> {
        let n = generators.cols();
        let size = n as u128 + 1;
        if size > (isize::MAX as usize / size_of::<u128>()) as u128 {
            return Err(CodeError::UnsupportedSize { size });
        }
        let (basis, rank) = generators.echelon_form();
        let mut counts = vec![0; n + 1];
        counts[0] = 1;
        if rank == 0 {
            return Ok(counts);
        }

        let witness = &basis.row(0)[0];
        let field = witness.field_id();
        let q = field.order().ok_or(CodeError::CountOverflow)?;
        let words = q
            .checked_pow(u32::try_from(rank).map_err(|_| CodeError::CountOverflow)?)
            .ok_or(CodeError::CountOverflow)?;

        if rank == 1 {
            counts[basis.row(0).iter().filter(|x| !x.is_zero()).count()] = q - 1;
            return Ok(counts);
        }
        let single_word = n <= u64::BITS as usize && words <= u128::from(u64::MAX);
        if q == 2 && single_word {
            let rows: Vec<_> = (0..rank)
                .map(|r| {
                    basis
                        .row(r)
                        .iter()
                        .enumerate()
                        .fold(0, |row, (i, x)| row | (u64::from(!x.is_zero()) << i))
                })
                .collect();
            return Ok(binary::single_word(&rows, n, self.binary_low_rows));
        }

        // Scale each basis row by every prime-coordinate unit vector. The
        // resulting rows form a basis over the prime field.
        let d = field.degree();
        let mut coords = vec![0; d];
        let mut units = Vec::with_capacity(d);
        for j in 0..d {
            coords[j] = 1;
            units.push(
                witness
                    .from_prime_coords(&coords)
                    .expect("canonical basis vector"),
            );
            coords[j] = 0;
        }
        let mut increments = Vec::with_capacity(rank * d);
        for i in 0..rank {
            for scalar in &units {
                increments.push(
                    basis
                        .row(i)
                        .iter()
                        .map(|x| x.clone() * scalar)
                        .collect::<Vec<_>>(),
                );
            }
        }

        if single_word && q <= u128::from(u64::BITS) {
            packed::count(
                &increments,
                &field,
                q as usize,
                &mut counts,
                self.packed_lookup_words,
            );
            return Ok(counts);
        }

        projective(
            &increments,
            d,
            field.characteristic(),
            q,
            |word, delta| {
                for (x, y) in word.iter_mut().zip(delta) {
                    *x += y;
                }
            },
            |word| counts[word.iter().filter(|x| !x.is_zero()).count()] += q - 1,
        );
        Ok(counts)
    }
}

// Fix the last nonzero coefficient at the first prime-coordinate unit.
// Every nonzero word is a unique nonzero multiple of one such representative.
fn projective<T: Clone>(
    increments: &[T],
    degree: usize,
    p: u64,
    q: u128,
    mut add: impl FnMut(&mut T, &T),
    mut visit: impl FnMut(&T),
) {
    let mut size = 1;
    let mut digits = vec![0u64; increments.len()];
    for pivot in increments.chunks_exact(degree) {
        let mut word = pivot[0].clone();
        visit(&word);
        digits.fill(0);
        for _ in 1..size {
            // Base-p digits a_i encode coefficients a_i - a_{i+1} mod p
            // (zero above the top digit). This is invertible, and a carry
            // increments only the coefficient at the last changed digit.
            let mut i = 0;
            while digits[i] == p - 1 {
                digits[i] = 0;
                i += 1;
            }
            digits[i] += 1;
            add(&mut word, &increments[i]);
            visit(&word);
        }
        size *= q;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gf2_core::{gf2m::Gf2mField, gfp::Fp};
    use std::collections::HashSet;
    #[cfg(feature = "parallel")]
    use std::num::NonZeroUsize;

    #[test]
    #[should_panic(expected = "at most four binary low rows")]
    fn rejects_unsupported_grouping() {
        let _ = WeightEnumerationOptions::default().with_binary_low_rows(5);
    }

    #[test]
    fn rejects_invalid_table_limits() {
        for words in [0, 65] {
            assert!(std::panic::catch_unwind(|| {
                WeightEnumerationOptions::default().with_packed_lookup_words(words)
            })
            .is_err());
        }
    }

    #[test]
    fn caller_grouping_preserves_binary_histograms() {
        use crate::weight::WeightEnumerationOptions;
        for n in [0, 1, 63, 64, 65] {
            let g = BitMatrix::random_seeded(12, n, 17);
            let expected = weight_distribution(&g);
            for low in 0..=4 {
                let opts = WeightEnumerationOptions::default().with_binary_low_rows(low);
                assert_eq!(opts.weight_distribution(&g), expected);
            }
        }
    }

    #[test]
    fn large_prime_line_counts_all_multiples() {
        type F = Fp<2305843009213693951>;
        let g = FieldMatrix::from_row_major(1, 3, [0, 7, 42].map(F::new).into_iter().collect());
        assert_eq!(
            weight_distribution_over(&g).unwrap(),
            [1, 0, 2305843009213693950, 0]
        );
    }

    #[test]
    fn permuted_binary_pivots_include_the_high_bit() {
        let mut rows = BitMatrix::zeros(4, 64);
        for (i, pivot) in [63, 5, 0, 42].into_iter().enumerate() {
            rows.set(i, pivot, true);
            rows.set(i, 63, true);
        }
        assert_eq!(&weight_distribution(&rows)[..5], &[1, 4, 6, 4, 1]);
        rows.set(0, 0, true);
        // Two identical rows collapse to a basis of dimension three.
        assert_eq!(&weight_distribution(&rows)[..5], &[1, 0, 6, 0, 1]);
    }

    #[test]
    fn repeated_columns_scale_weights_across_word_boundaries() {
        for n in [1, 63, 64, 65] {
            let g = BitMatrix::random_seeded(12, n, n as u64);
            let mut doubled = BitMatrix::zeros(g.rows(), n * 2);
            for row in 0..g.rows() {
                for col in 0..n {
                    doubled.set(row, col, g.get(row, col));
                    doubled.set(row, col + n, g.get(row, col));
                }
            }
            let mut expected = vec![0; n * 2 + 1];
            for (w, c) in weight_distribution(&g).into_iter().enumerate() {
                expected[w * 2] = c;
            }
            assert_eq!(weight_distribution(&doubled), expected);
        }
    }

    #[cfg(feature = "parallel")]
    #[test]
    fn binary_cosets_agree_inside_and_outside_the_pool() {
        use gf2_core::compute::field::run_in_dedicated_parallel_pool;
        let g = BitMatrix::random_seeded(14, 64, 42);
        let run = || weight_distribution(&g);
        let serial = run_in_dedicated_parallel_pool(NonZeroUsize::new(1), run);
        assert_eq!(run(), serial);
        assert_eq!(
            run_in_dedicated_parallel_pool(NonZeroUsize::new(3), run),
            serial
        );
    }

    fn check_zero_column<F: FieldIdentity>(alphabet: &[F]) {
        let q = alphabet.len();
        let zero = alphabet[0].clone();
        for n in [63, 64] {
            let mut short = FieldMatrix::new(3, n, zero.clone());
            let mut long = FieldMatrix::new(3, 65, zero.clone());
            for i in 0..3 {
                for j in 0..n {
                    let index = if j < 3 {
                        usize::from(i == j)
                    } else {
                        (j * (2 * i + 1) + i) % q
                    };
                    short.set(i, j, alphabet[index].clone());
                    long.set(i, j, alphabet[index].clone());
                }
            }
            let mut counts = weight_distribution_over(&short).unwrap();
            assert_eq!(counts.iter().sum::<u128>(), (q as u128).pow(3));
            for limit in [1, 2, 9, 64] {
                let opts = crate::weight::WeightEnumerationOptions::default()
                    .with_packed_lookup_words(limit)
                    .with_binary_low_rows(1);
                assert_eq!(opts.weight_distribution_over(&short).unwrap(), counts);
            }
            counts.resize(66, 0);
            assert_eq!(counts, weight_distribution_over(&long).unwrap());
        }
    }

    #[test]
    fn bit_planes_agree_with_scalar_walk_after_zero_padding() {
        fn prime<const P: u64>() {
            check_zero_column(&(0..P).map(Fp::<P>::new).collect::<Vec<_>>());
        }
        prime::<2>();
        prime::<3>();
        prime::<5>();
        prime::<11>();
        prime::<17>();
        prime::<61>();
        let field = Gf2mField::new(6, 0b1000011);
        check_zero_column(&(0..64).map(|x| field.element(x)).collect::<Vec<_>>());

        use gf2_core::{field::FieldPoly, gfpn::QuotientField};
        let m = FieldPoly::new([1, 0, 1].map(Fp::<3>::new).into());
        let gf9 = QuotientField::new(Fp::<3>::new(0), m).unwrap();
        let alphabet = (0..9)
            .map(|x| gf9.element(vec![Fp::new(x % 3), Fp::new(x / 3)]).unwrap())
            .collect::<Vec<_>>();
        check_zero_column(&alphabet);
    }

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

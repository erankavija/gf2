//! `permanent_bipedal7` — Gray-code Ryser permanent over `F_7`, compiled only
//! when the `f7` Cargo feature is enabled.

use gf2_core::gfp::Fp;

use crate::gray::gray_code_iter;
use crate::packed::packed7::{Packed7, Packed7Matrix, LANES};
use crate::packed::PackedField;

/// Compute the permanent of an `n × n` matrix over `F_7` using the
/// single-[`Packed7`]-word fast path.
///
/// The permanent of an `n × n` matrix `A` over `F_7` is:
///
/// ```text
/// perm(A) = Σ_{σ ∈ S_n} ∏_{i=0}^{n-1} A[i, σ(i)]
/// ```
///
/// # Panics
///
/// Panics if `mat.rows() != mat.cols()` (matrix must be square).
///
/// Panics if `mat.cols() > LANES` (`LANES = 16`, the lane count of the
/// single-word accumulator).
///
/// # Complexity
///
/// `O(n · 2^n)` field operations over `Fp<7>`:
/// - Matrix prep: `O(n^2)` lane-by-lane column extraction.
/// - Gray walk: `2^n - 1` steps, each with 1 lane-wise `Packed7` add
///   or sub (8 LUT lookups) plus 1 `Packed7::fold_mul_first_n` (≤ 16
///   scalar mul ops).
/// - Space: `O(n)` extra (the `columns` Vec plus one `Packed7` word).
pub fn permanent_bipedal7(mat: &Packed7Matrix) -> Fp<7> {
    let n = mat.cols();
    assert_eq!(
        mat.rows(),
        n,
        "permanent_bipedal7: matrix must be square (rows={}, cols={})",
        mat.rows(),
        n
    );
    assert!(
        n <= LANES,
        "permanent_bipedal7: single-word path requires n <= {LANES}; got n = {n}"
    );
    permanent_bipedal7_singleword(mat)
}

/// Single-word implementation behind [`permanent_bipedal7`], with the same
/// shape contract.
///
/// # Panics
///
/// Panics if `mat.rows() != mat.cols()` or `mat.cols() > LANES`.
///
/// # Complexity
///
/// `O(n · 2^n)` — see [`permanent_bipedal7`] for detailed breakdown.
pub fn permanent_bipedal7_singleword(mat: &Packed7Matrix) -> Fp<7> {
    let n = mat.cols();
    assert_eq!(
        mat.rows(),
        n,
        "permanent_bipedal7_singleword: matrix must be square (rows={}, cols={})",
        mat.rows(),
        n
    );
    assert!(
        n <= LANES,
        "permanent_bipedal7_singleword: single-word path requires n <= {LANES}; got n = {n}"
    );

    // The 0×0 matrix has one permutation (the empty one), with product 1.
    if n == 0 {
        return Fp::<7>::new(1);
    }

    // Lane i of columns[j] holds A[i,j] for i in 0..n; lanes n..15 are 0.
    let mut columns: Vec<Packed7> = Vec::with_capacity(n);
    for j in 0..n {
        let col_vec = mat.column(j);
        let mut col = Packed7::zero();
        for i in 0..n {
            col = col.with_lane(i, col_vec.get(i));
        }
        columns.push(col);
    }

    // Lane i of col_sum holds Σ_{j ∈ S} A[i,j] mod 7; lanes n..15 stay 0.
    let mut col_sum = Packed7::zero();

    let mut total = Fp::<7>::new(0);
    let mut subset_size: usize = 0;

    // flip is the column that entered (parity +1) or left (parity -1) S.
    for (flip, parity) in gray_code_iter(n) {
        if parity == 1 {
            subset_size += 1;
            col_sum = col_sum.add(columns[flip]);
        } else {
            subset_size -= 1;
            col_sum = col_sum.sub(columns[flip]);
        }

        let term = col_sum.fold_mul_first_n(n);

        // Ryser sign: (-1)^|S|.
        if subset_size % 2 == 1 {
            total = total - term;
        } else {
            total += term;
        }
    }

    // Outer (-1)^n factor of Ryser's formula.
    if n % 2 == 1 {
        -total
    } else {
        total
    }
}

/// Computes the same permanent as [`permanent_bipedal7`] using Rayon Gray-code
/// blocks of the configured [`super::parallel_bipedal3::permanent_chunk_len`].
///
/// The conservative chunk length is larger than the entire supported F7
/// walk. Use [`permanent_bipedal7_parallel_with_chunk`] to choose smaller
/// chunks without changing process tuning.
///
/// # Panics
/// Panics if the matrix is not square or its order exceeds [`LANES`].
/// # Complexity
/// `O(n^2)` preparation and `O(n · 2^n)` total work, with independent
/// chunks distributed across the workers.
#[cfg(feature = "parallel")]
pub fn permanent_bipedal7_parallel(mat: &Packed7Matrix) -> Fp<7> {
    permanent_bipedal7_parallel_with_chunk(mat, super::parallel_bipedal3::permanent_chunk_len())
}

/// Computes the parallel permanent using at most `chunk_subsets` consecutive
/// Gray-code subsets per block. Each block starts by reconstructing its
/// initial subset. Results are identical across chunk sizes and worker counts.
/// # Panics
/// Panics if the matrix is not square, its order exceeds [`LANES`], or the chunk
/// length is zero.
/// # Complexity
/// As [`permanent_bipedal7_parallel`], with `O(n)` setup per block.
#[cfg(feature = "parallel")]
pub fn permanent_bipedal7_parallel_with_chunk(mat: &Packed7Matrix, chunk_subsets: usize) -> Fp<7> {
    let n = mat.cols();
    assert_eq!(mat.rows(), n, "matrix must be square");
    assert!(
        n <= LANES,
        "single-word path requires n <= {LANES}; got n = {n}"
    );
    assert!(chunk_subsets >= 1, "chunk_subsets must be >= 1");
    crate::parallel::permanent_blocks(
        n,
        chunk_subsets,
        |j| mat.column(j),
        Packed7::fold_mul_first_n,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packed::Packed7Matrix;
    use crate::permanent::ryser::permanent_ryser;
    use crate::testutil::random_matrix;
    use gf2_core::gfp::Fp;

    fn to_packed7_matrix(row_major: &[Fp<7>], n: usize) -> Packed7Matrix {
        Packed7Matrix::from_row_major(row_major, n, n)
    }

    /// `permanent_bipedal7` of the 0×0 matrix is `Fp::<7>::new(1)` (vacuous product).
    #[test]
    fn test_permanent_bipedal7_empty_matrix() {
        let m = Packed7Matrix::from_row_major(&[], 0, 0);
        assert_eq!(
            permanent_bipedal7(&m),
            Fp::<7>::new(1),
            "0×0 permanent must be 1"
        );
    }

    /// A 1×1 matrix `[v]` has permanent = `v`.
    #[test]
    fn test_permanent_bipedal7_1x1() {
        for v in 0u64..7 {
            let row = vec![Fp::<7>::new(v)];
            let m = Packed7Matrix::from_row_major(&row, 1, 1);
            assert_eq!(
                permanent_bipedal7(&m),
                Fp::<7>::new(v),
                "1×1 permanent of [{v}] must be {v}"
            );
        }
    }

    /// `I_n` has permanent = 1 for `n ∈ {1, 2, 3, 4}`.
    #[test]
    fn test_permanent_bipedal7_identity_n() {
        for n in 1..=4usize {
            let mut id = vec![Fp::<7>::new(0); n * n];
            for i in 0..n {
                id[i * n + i] = Fp::<7>::new(1);
            }
            let m = Packed7Matrix::from_row_major(&id, n, n);
            assert_eq!(
                permanent_bipedal7(&m),
                Fp::<7>::new(1),
                "identity permanent must be 1 for n={n}"
            );
        }
    }

    /// All-ones `n×n` matrix: permanent = `n! mod 7`.
    #[test]
    fn test_permanent_bipedal7_all_ones_n() {
        // n! mod 7: 1, 2, 6, 3, 1, 6, 0
        let expected = [1u64, 2, 6, 3, 1, 6, 0];
        for n in 1..=7usize {
            let ones = vec![Fp::<7>::new(1); n * n];
            let m = Packed7Matrix::from_row_major(&ones, n, n);
            assert_eq!(
                permanent_bipedal7(&m),
                Fp::<7>::new(expected[n - 1]),
                "all-ones permanent for n={n} must be {} (= n! mod 7)",
                expected[n - 1]
            );
        }
    }

    #[test]
    #[should_panic(expected = "matrix must be square")]
    fn test_permanent_bipedal7_panics_on_non_square() {
        let data = vec![Fp::<7>::new(0); 3 * 5];
        let m = Packed7Matrix::from_row_major(&data, 3, 5);
        let _ = permanent_bipedal7(&m);
    }

    #[test]
    #[should_panic(expected = "single-word path requires n <=")]
    fn test_permanent_bipedal7_panics_on_n_exceeding_lanes() {
        let n = LANES + 1;
        let data = vec![Fp::<7>::new(0); n * n];
        let m = Packed7Matrix::from_row_major(&data, n, n);
        let _ = permanent_bipedal7(&m);
    }

    #[test]
    #[should_panic(expected = "permanent_bipedal7_singleword: matrix must be square")]
    fn test_permanent_bipedal7_singleword_panics_on_non_square() {
        let data = vec![Fp::<7>::new(0); 3 * 5];
        let m = Packed7Matrix::from_row_major(&data, 3, 5);
        let _ = permanent_bipedal7_singleword(&m);
    }

    #[test]
    #[should_panic(expected = "permanent_bipedal7_singleword: single-word path requires n <=")]
    fn test_permanent_bipedal7_singleword_panics_above_word_capacity() {
        let n = LANES + 1;
        let data = vec![Fp::<7>::new(0); n * n];
        let m = Packed7Matrix::from_row_major(&data, n, n);
        let _ = permanent_bipedal7_singleword(&m);
    }

    macro_rules! cross_check_n {
        ($name:ident, $n:expr) => {
            #[test]
            fn $name() {
                let n = $n;
                let seed_base: u64 = 0xf7b1_9d3e_0000_0000_u64.wrapping_add(n as u64);
                for trial in 0u64..1000 {
                    let seed = seed_base.wrapping_add(trial.wrapping_mul(1_000_003));
                    let row_major = random_matrix::<7>(n, seed);
                    let mat = to_packed7_matrix(&row_major, n);
                    let expected = permanent_ryser::<Fp<7>>(&row_major, n);
                    let actual = permanent_bipedal7(&mat);
                    assert_eq!(
                        actual, expected,
                        "permanent mismatch: n={n}, trial={trial}, seed={seed:#018x}"
                    );
                }
            }
        };
    }

    cross_check_n!(test_cross_check_n1, 1);
    cross_check_n!(test_cross_check_n2, 2);
    cross_check_n!(test_cross_check_n3, 3);
    cross_check_n!(test_cross_check_n4, 4);
    cross_check_n!(test_cross_check_n5, 5);
    cross_check_n!(test_cross_check_n6, 6);
    cross_check_n!(test_cross_check_n7, 7);
    cross_check_n!(test_cross_check_n8, 8);
    cross_check_n!(test_cross_check_n9, 9);
    cross_check_n!(test_cross_check_n10, 10);
    cross_check_n!(test_cross_check_n11, 11);
    cross_check_n!(test_cross_check_n12, 12);
    cross_check_n!(test_cross_check_n13, 13);
    cross_check_n!(test_cross_check_n14, 14);
}

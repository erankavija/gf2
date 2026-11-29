//! Shared Rayon Gray-code-block schedule for parallel permanents.

use gf2_core::gfp::Fp;
use rayon::prelude::*;

use crate::gray::gray_code_index_to_subset;
use crate::packed::{PackedField, PackedFieldVec};

// Callers validate the matrix shape, packed capacity, and positive chunk length.
pub(crate) fn permanent_blocks<'a, const P: u64, V>(
    n: usize,
    chunk_subsets: usize,
    column: impl Fn(usize) -> &'a V,
    fold: impl Fn(V::Element, usize) -> Fp<P> + Sync,
) -> Fp<P>
where
    V: PackedFieldVec<Fp<P>> + 'a,
    V::Element: Sync,
{
    // The empty matrix has one permutation with product 1.
    if n == 0 {
        return Fp::new(1);
    }

    // Lane i of columns[j] holds A[i,j]. Unused lanes are zero.
    let columns: Vec<_> = (0..n)
        .map(|j| {
            let col = column(j);
            (0..n).fold(V::Element::zero(), |word, i| word.with_lane(i, col.get(i)))
        })
        .collect();

    let total_subsets = (1u64 << n) - 1;
    let partial_total = (1..=total_subsets)
        .step_by(chunk_subsets)
        .par_bridge()
        .map(|start| {
            let end = start
                .saturating_add(chunk_subsets as u64)
                .min(total_subsets + 1);
            process_chunk(&columns, start, end, &fold)
        })
        // Prime-field addition is independent of the order of reduction.
        .reduce(|| Fp::new(0), |a, b| a + b);

    if n % 2 == 1 {
        -partial_total
    } else {
        partial_total
    }
}

// Sum the signed Ryser terms of the Gray-code indices [start, end).
fn process_chunk<const P: u64, W: PackedField<Fp<P>>>(
    columns: &[W],
    start: u64,
    end: u64,
    fold: impl Fn(W, usize) -> Fp<P>,
) -> Fp<P> {
    let n = columns.len();
    let start_mask = gray_code_index_to_subset(start);
    let mut col_sum = W::zero();
    for (j, &col) in columns.iter().enumerate() {
        if (start_mask >> j) & 1 == 1 {
            col_sum = col_sum.add(col);
        }
    }

    let mut subset_size = start_mask.count_ones();
    let term = fold(col_sum, n);
    let mut partial = if subset_size % 2 == 1 { -term } else { term };

    for k in (start + 1)..end {
        let flip = k.trailing_zeros() as usize;
        if (gray_code_index_to_subset(k) >> flip) & 1 == 1 {
            subset_size += 1;
            col_sum = col_sum.add(columns[flip]);
        } else {
            subset_size -= 1;
            col_sum = col_sum.sub(columns[flip]);
        }

        let term = fold(col_sum, n);
        if subset_size % 2 == 1 {
            partial = partial - term;
        } else {
            partial += term;
        }
    }

    partial
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::random_matrix;

    fn check_workers<const P: u64, M: Sync>(
        maximum_n: usize,
        from_row_major: fn(&[Fp<P>], usize, usize) -> M,
        serial: fn(&M) -> Fp<P>,
        parallel: fn(&M) -> Fp<P>,
        with_chunk: fn(&M, usize) -> Fp<P>,
    ) {
        let cases: Vec<_> = (0..=maximum_n)
            .map(|n| {
                let matrix = from_row_major(&random_matrix(n, 0x2c10_9c8d + n as u64), n, n);
                let expected = serial(&matrix);
                (matrix, expected)
            })
            .collect();
        for workers in [1, 2, 4] {
            let pool = rayon::ThreadPoolBuilder::new()
                .num_threads(workers)
                .build()
                .unwrap();
            pool.install(|| {
                for (n, (matrix, expected)) in cases.iter().enumerate() {
                    assert_eq!(
                        parallel(matrix),
                        *expected,
                        "F_{P}, n={n}, workers={workers}"
                    );
                    let lengths: &[usize] = if n <= 6 {
                        &[1, 3, usize::MAX]
                    } else {
                        &[31, 257]
                    };
                    for &length in lengths {
                        assert_eq!(
                            with_chunk(matrix, length),
                            *expected,
                            "F_{P}, n={n}, workers={workers}, chunk={length}"
                        );
                    }
                }
            });
        }
    }

    #[test]
    fn f3_gray_blocks_agree_across_worker_counts() {
        use crate::packed::Bipedal3Matrix;
        use crate::permanent::parallel_bipedal3::{
            permanent_bipedal3_parallel, permanent_bipedal3_parallel_with_chunk,
        };
        use crate::permanent::permanent_bipedal3;
        check_workers(
            16,
            Bipedal3Matrix::from_row_major,
            permanent_bipedal3,
            permanent_bipedal3_parallel,
            permanent_bipedal3_parallel_with_chunk,
        );
    }

    #[cfg(feature = "f5")]
    #[test]
    fn f5_gray_blocks_agree_across_worker_counts() {
        use crate::packed::Packed5Matrix;
        use crate::permanent::{
            permanent_bipedal5, permanent_bipedal5_parallel, permanent_bipedal5_parallel_with_chunk,
        };
        check_workers(
            17,
            Packed5Matrix::from_row_major,
            permanent_bipedal5,
            permanent_bipedal5_parallel,
            permanent_bipedal5_parallel_with_chunk,
        );
    }

    #[cfg(feature = "f7")]
    #[test]
    fn f7_gray_blocks_agree_across_worker_counts() {
        use crate::packed::packed7::{Packed7Matrix, LANES};
        use crate::permanent::{
            permanent_bipedal7, permanent_bipedal7_parallel, permanent_bipedal7_parallel_with_chunk,
        };
        check_workers(
            LANES,
            Packed7Matrix::from_row_major,
            permanent_bipedal7,
            permanent_bipedal7_parallel,
            permanent_bipedal7_parallel_with_chunk,
        );
    }

    #[cfg(feature = "f5")]
    #[test]
    fn f5_final_block_at_order_63_uses_the_highest_column() {
        use crate::packed::Packed5;
        let mut columns = [Packed5::zero(); 63];
        columns[62] = Packed5::one();
        // The final Gray subset contains only column 62, giving a negative unit term.
        assert_eq!(
            process_chunk(
                &columns,
                (1u64 << 63) - 1,
                1u64 << 63,
                Packed5::fold_mul_first_n
            ),
            Fp::new(4)
        );
    }
}

//! Sparse bit matrix operations.

use std::num::NonZeroUsize;

use gf2_core::reference::{BlockCsrPrefetch, Routes};
use gf2_core::sparse::{block_csr_from_csr, SpBitMatrix, SpBitMatrixDual};
use gf2_core::{matrix::BitMatrix, BitVec};

fn prefetching(distance: usize) -> Routes {
    Routes::AUTOMATIC.with_block_csr_prefetch(
        NonZeroUsize::new(distance)
            .map_or(BlockCsrPrefetch::Automatic, BlockCsrPrefetch::Lookahead),
    )
}

#[test]
fn test_sparse_zeros_and_identity() {
    let s0 = SpBitMatrix::zeros(3, 4);
    assert_eq!(s0.rows(), 3);
    assert_eq!(s0.cols(), 4);
    assert_eq!(s0.nnz(), 0);

    let si = SpBitMatrix::identity(4);
    assert_eq!(si.rows(), 4);
    assert_eq!(si.cols(), 4);
    assert_eq!(si.nnz(), 4);

    let d = si.to_dense();
    for i in 0..4 {
        assert!(d.get(i, i));
    }
}

#[test]
fn shape_and_get_match_the_dense_matrix_at_word_boundaries() {
    for cols in [0, 1, 63, 64, 65] {
        let entries: Vec<_> = [0, 1, 62, 63, 64]
            .into_iter()
            .filter(|&c| c < cols)
            .flat_map(|c| [(0, c), (2, cols - 1 - c)])
            .collect();
        let sparse = SpBitMatrix::from_coo_deduplicated(3, cols, &entries);
        let dense = sparse.to_dense();
        assert_eq!(sparse.shape(), (3, cols));
        for r in 0..3 {
            for c in 0..cols {
                assert_eq!(sparse.get(r, c), entries.contains(&(r, c)), "({r}, {c})");
                assert_eq!(sparse.get(r, c), dense.get(r, c), "({r}, {c})");
            }
        }
    }
    assert_eq!(SpBitMatrix::zeros(0, 65).shape(), (0, 65));
}

#[test]
#[should_panic(expected = "SpBitMatrix::get: row 2 out of bounds (rows=2)")]
fn get_rejects_a_row_out_of_bounds() {
    SpBitMatrix::zeros(2, 64).get(2, 0);
}

#[test]
#[should_panic(expected = "SpBitMatrix::get: col 64 out of bounds (cols=64)")]
fn get_rejects_a_column_out_of_bounds() {
    SpBitMatrix::zeros(2, 64).get(0, 64);
}

#[test]
fn test_sparse_from_coo_dedup_xor() {
    // Two entries at same (r,c) cancel under XOR
    let coo = vec![(0, 1), (0, 1), (1, 2)];
    let s = SpBitMatrix::from_coo(3, 4, &coo);
    assert_eq!(s.nnz(), 1);
    let d = s.to_dense();
    assert!(!d.get(0, 1));
    assert!(d.get(1, 2));
}

#[test]
fn test_sparse_from_dense_roundtrip() {
    let mut m = BitMatrix::zeros(2, 3);
    m.set(0, 0, true);
    m.set(0, 2, true);
    m.set(1, 1, true);

    let s = SpBitMatrix::from_dense(&m);
    assert_eq!(s.nnz(), 3);
    let d = s.to_dense();
    assert_eq!(d, m);
}

#[test]
fn test_sparse_matvec() {
    let mut m = BitMatrix::zeros(3, 5);
    m.set(0, 1, true);
    m.set(0, 3, true);
    m.set(1, 0, true);
    m.set(1, 4, true);
    m.set(2, 2, true);
    let s = SpBitMatrix::from_dense(&m);

    let mut x = BitVec::with_capacity(5);
    for b in [false, true, true, false, true] {
        x.push_bit(b);
    }

    let y = s.matvec(&x);
    assert_eq!(y.len(), 3);
    assert!(y.get(0));
    assert!(y.get(1));
    assert!(y.get(2));
}

#[test]
fn test_block_csr_matvec_matches_csr_word_boundaries() {
    let cols_cases = [0usize, 1, 63, 64, 65, 127, 128, 129];
    let block_cases = [1usize, 2, 3, 8];

    for &cols in &cols_cases {
        let rows = 7;
        let mut entries = Vec::new();
        for r in 0..rows {
            for &c in &[0usize, 1, 62, 63, 64, 65, 126, 127, 128] {
                if c < cols && (r + c).count_ones() % 2 == 0 {
                    entries.push((r, c));
                }
            }
        }

        let csr = SpBitMatrix::from_coo(rows, cols, &entries);
        let mut x = BitVec::with_capacity(cols);
        for i in 0..cols {
            x.push_bit((i % 3) == 1 || i == 63 || i == 64 || i == 128);
        }

        let expected = csr.matvec(&x);
        for &block_rows in &block_cases {
            let blocked = block_csr_from_csr(&csr, block_rows);
            assert_eq!(blocked.rows(), csr.rows());
            assert_eq!(blocked.cols(), csr.cols());
            assert_eq!(blocked.nnz(), csr.nnz());
            assert_eq!(
                blocked.matvec(&x),
                expected,
                "cols={cols} block_rows={block_rows}"
            );
            assert_eq!(
                Routes::AUTOMATIC
                    .with_block_csr_prefetch(BlockCsrPrefetch::Lookahead(NonZeroUsize::MIN))
                    .on(&blocked)
                    .matvec(&x),
                expected,
                "prefetch cols={cols} block_rows={block_rows}"
            );
        }
    }
}

#[test]
fn block_csr_prefetch_stays_within_each_row() {
    for rows in [0, 1, 63, 64, 65] {
        let entries: Vec<_> = (0..rows)
            .filter(|r| r % 8 == 0)
            .flat_map(|r| [0, 1, 63, 64].map(|c| (r, c)))
            .collect();
        let csr = SpBitMatrix::from_coo(rows, 65, &entries);
        let blocked = csr.to_block_csr(4);
        let mut x = BitVec::ones(65);
        x.set(1, false);
        let expected = csr.matvec(&x);
        assert_eq!(blocked.matvec(&x), expected);
        for distance in [0, 1, 3, 4, usize::MAX - 1, usize::MAX] {
            let actual = prefetching(distance).on(&blocked).matvec(&x);
            assert_eq!(actual.len(), rows);
            assert_eq!(
                actual.words(),
                expected.words(),
                "rows={rows}, d={distance}"
            );
        }
    }
}

#[test]
fn test_block_csr_transformer_handles_empty_rows_and_tail_block() {
    let csr = SpBitMatrix::from_coo(6, 130, &[(0, 0), (0, 64), (3, 129), (5, 63)]);
    let blocked = csr.to_block_csr(4);
    let mut x = BitVec::with_capacity(130);
    for i in 0..130 {
        x.push_bit(matches!(i, 0 | 63 | 64 | 129));
    }

    assert_eq!(blocked.block_rows(), 4);
    assert_eq!(blocked.matvec(&x), csr.matvec(&x));
}

#[test]
fn test_sparse_from_coo_deduplicated_basic() {
    let edges = vec![(0, 0), (0, 1), (0, 1), (1, 2)];
    let matrix = SpBitMatrix::from_coo_deduplicated(2, 3, &edges);

    let d = matrix.to_dense();
    assert!(d.get(0, 0));
    assert!(d.get(0, 1));
    assert!(d.get(1, 2));

    assert_eq!(matrix.nnz(), 3);
}

#[test]
fn test_sparse_from_coo_deduplicated_vs_xor() {
    let edges = vec![(0, 1), (0, 1), (1, 2)];

    let xor_matrix = SpBitMatrix::from_coo(2, 3, &edges);
    let xor_dense = xor_matrix.to_dense();
    assert!(!xor_dense.get(0, 1));
    assert_eq!(xor_matrix.nnz(), 1);

    let dedup_matrix = SpBitMatrix::from_coo_deduplicated(2, 3, &edges);
    let dedup_dense = dedup_matrix.to_dense();
    assert!(dedup_dense.get(0, 1));
    assert_eq!(dedup_matrix.nnz(), 2);
}

#[test]
fn test_sparse_from_coo_deduplicated_empty() {
    let edges: Vec<(usize, usize)> = vec![];
    let matrix = SpBitMatrix::from_coo_deduplicated(3, 4, &edges);

    assert_eq!(matrix.rows(), 3);
    assert_eq!(matrix.cols(), 4);
    assert_eq!(matrix.nnz(), 0);
}

#[test]
fn test_sparse_from_coo_deduplicated_all_duplicates() {
    let edges = vec![(0, 0), (0, 0), (0, 0), (0, 0)];
    let matrix = SpBitMatrix::from_coo_deduplicated(2, 2, &edges);

    let d = matrix.to_dense();
    assert!(d.get(0, 0));
    assert_eq!(matrix.nnz(), 1);
}

#[test]
fn test_sparse_from_coo_deduplicated_mixed() {
    let edges = vec![
        (0, 0),
        (0, 1),
        (0, 1),
        (0, 1),
        (1, 0),
        (1, 1),
        (2, 2),
        (2, 2),
    ];
    let matrix = SpBitMatrix::from_coo_deduplicated(3, 3, &edges);

    let d = matrix.to_dense();
    assert!(d.get(0, 0));
    assert!(d.get(0, 1));
    assert!(d.get(1, 0));
    assert!(d.get(1, 1));
    assert!(d.get(2, 2));
    assert_eq!(matrix.nnz(), 5);
}

#[test]
fn test_sparse_from_coo_deduplicated_unsorted_input() {
    let edges = vec![(1, 2), (0, 1), (0, 1), (0, 0), (1, 2)];
    let matrix = SpBitMatrix::from_coo_deduplicated(2, 3, &edges);

    let d = matrix.to_dense();
    assert!(d.get(0, 0));
    assert!(d.get(0, 1));
    assert!(d.get(1, 2));
    assert_eq!(matrix.nnz(), 3);
}

#[test]
fn test_sparse_from_coo_deduplicated_roundtrip_dense() {
    let mut dense = BitMatrix::zeros(3, 4);
    dense.set(0, 1, true);
    dense.set(0, 3, true);
    dense.set(1, 1, true);
    dense.set(2, 0, true);

    let edges = vec![(0, 1), (0, 1), (0, 3), (1, 1), (1, 1), (1, 1), (2, 0)];

    let from_coo = SpBitMatrix::from_coo_deduplicated(3, 4, &edges);
    let from_dense = SpBitMatrix::from_dense(&dense);

    assert_eq!(from_coo.to_dense(), from_dense.to_dense());
}

#[global_allocator]
static ALLOCATOR: thread_allocations::CountingAllocator = thread_allocations::CountingAllocator;

#[test]
fn sparse_products_overwrite_without_allocating() {
    fn check(
        matrix: &BitMatrix,
        product: impl Fn(&BitVec) -> BitVec,
        write: impl Fn(&BitVec, &mut BitVec),
        is_zero: impl Fn(&BitVec) -> bool,
    ) {
        let mut out = BitVec::ones(matrix.rows());
        let mut last = BitVec::zeros(matrix.cols());
        if !last.is_empty() {
            last.set(last.len() - 1, true);
        }
        for x in [
            last,
            BitVec::ones(matrix.cols()),
            BitVec::zeros(matrix.cols()),
        ] {
            let expected = product(&x);
            assert_eq!(expected, matrix.matvec(&x));
            let (zero, counts) = thread_allocations::count(|| {
                write(&x, &mut out);
                is_zero(&x)
            });
            assert!(counts.is_zero(), "{counts:?}");
            assert_eq!(out, expected);
            assert_eq!(out.words(), expected.words());
            assert_eq!(zero, expected.count_ones() == 0);
        }
    }

    let sizes = [0, 1, 63, 64, 65];
    for rows in sizes {
        for cols in sizes {
            let mut matrix = BitMatrix::zeros(rows, cols);
            if rows > 0 && cols > 0 {
                matrix.set(0, 0, true);
                matrix.set(rows - 1, cols - 1, true);
                if cols > 2 {
                    matrix.set(0, 1, true);
                }
            }
            let csr = SpBitMatrix::from_dense(&matrix);
            let dual = SpBitMatrixDual::from_dense(&matrix);
            check(
                &matrix,
                |x| csr.matvec(x),
                |x, y| csr.matvec_into(x, y),
                |x| csr.matvec_is_zero(x),
            );
            check(
                &matrix,
                |x| dual.matvec(x),
                |x, y| dual.matvec_into(x, y),
                |x| dual.matvec_is_zero(x),
            );
        }
    }
}

#[test]
#[should_panic(expected = "input BitVec length")]
fn empty_product_still_checks_input_length() {
    SpBitMatrix::zeros(0, 1).matvec_is_zero(&BitVec::zeros(0));
}

#[test]
#[should_panic(expected = "output BitVec length")]
fn empty_product_still_checks_output_length() {
    SpBitMatrixDual::from_dense(&BitMatrix::zeros(0, 1))
        .matvec_into(&BitVec::zeros(1), &mut BitVec::zeros(1));
}

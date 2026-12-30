//! Agreement of the automatic `BitMatrix` product with serial M4RM.

use gf2_core::alg::m4rm::multiply as m4rm_multiply;
use gf2_core::matrix::BitMatrix;

fn patterned_square(n: usize, salt: usize) -> BitMatrix {
    let mut matrix = BitMatrix::zeros(n, n);
    for row in 0..n {
        for col in 0..n {
            matrix.set(row, col, ((row * 17 + col * 31 + salt * 13) & 7) <= 2);
        }
    }
    matrix
}

fn assert_tail_masked(matrix: &BitMatrix) {
    let used = matrix.cols() % 64;
    if used == 0 || matrix.cols() == 0 {
        return;
    }

    let mask = (1u64 << used) - 1;
    for row in 0..matrix.rows() {
        let last = matrix.row_words(row).last().copied().unwrap_or(0);
        assert_eq!(last & !mask, 0, "row {row} has unmasked tail bits");
    }
}

#[test]
fn auto_matmul_matches_m4rm_on_required_edge_sizes() {
    for n in [0usize, 1, 63, 64, 65, 127, 128, 129, 256, 512] {
        let lhs = patterned_square(n, 1);
        let rhs = patterned_square(n, 2);
        let actual = &lhs * &rhs;
        let expected = m4rm_multiply(&lhs, &rhs);

        assert_eq!(actual, expected, "auto multiply diverged at n={n}");
        assert_tail_masked(&actual);
    }
}

#[test]
fn rectangular_shapes_preserve_m4rm_fallback_semantics() {
    let lhs = {
        let mut matrix = BitMatrix::zeros(129, 257);
        for row in 0..matrix.rows() {
            for col in 0..matrix.cols() {
                matrix.set(row, col, ((row * 5 + col * 7) & 15) <= 4);
            }
        }
        matrix
    };
    let rhs = {
        let mut matrix = BitMatrix::zeros(257, 65);
        for row in 0..matrix.rows() {
            for col in 0..matrix.cols() {
                matrix.set(row, col, ((row * 11 + col * 3) & 15) <= 6);
            }
        }
        matrix
    };

    assert_eq!(&lhs * &rhs, m4rm_multiply(&lhs, &rhs));
}

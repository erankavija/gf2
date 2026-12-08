//! `BitMatrix` matrix-vector products.

use gf2_core::{BitMatrix, BitVec};

/// Bit-serial oracle: bit j of x·A is the parity of x_i·A_ij over i.
fn naive_transpose_product(m: &BitMatrix, x: &BitVec) -> BitVec {
    let mut y = BitVec::zeros(m.cols());
    for j in 0..m.cols() {
        let bit = (0..m.rows()).fold(false, |acc, i| acc ^ (x.get(i) & m.get(i, j)));
        y.set(j, bit);
    }
    y
}

#[cfg(test)]
mod matvec_tests {
    use super::*;

    #[test]
    fn test_matvec_empty() {
        let m = BitMatrix::zeros(0, 0);
        let x = BitVec::new();
        let y = m.matvec(&x);
        assert_eq!(y.len(), 0);
    }

    #[test]
    fn test_matvec_zero_matrix() {
        let m = BitMatrix::zeros(3, 4);
        let mut x = BitVec::new();
        for _ in 0..4 {
            x.push_bit(true);
        }
        let y = m.matvec(&x);
        assert_eq!(y.len(), 3);
        for i in 0..3 {
            assert!(!y.get(i), "All outputs should be zero");
        }
    }

    #[test]
    fn test_matvec_identity() {
        let m = BitMatrix::identity(4);
        let mut x = BitVec::new();
        x.push_bit(true);
        x.push_bit(false);
        x.push_bit(true);
        x.push_bit(false);

        let y = m.matvec(&x);
        assert_eq!(y.len(), 4);
        assert!(y.get(0));
        assert!(!y.get(1));
        assert!(y.get(2));
        assert!(!y.get(3));
    }

    #[test]
    fn test_matvec_simple() {
        // Matrix:
        // [1 0 1]
        // [0 1 1]
        let mut m = BitMatrix::zeros(2, 3);
        m.set(0, 0, true);
        m.set(0, 2, true);
        m.set(1, 1, true);
        m.set(1, 2, true);

        let mut x = BitVec::new();
        x.push_bit(true);
        x.push_bit(true);
        x.push_bit(false);

        let y = m.matvec(&x);
        assert_eq!(y.len(), 2);
        assert!(y.get(0));
        assert!(y.get(1));
    }

    #[test]
    fn test_matvec_xor_cancellation() {
        // Matrix: [1 1 1]
        let mut m = BitMatrix::zeros(1, 3);
        m.set(0, 0, true);
        m.set(0, 1, true);
        m.set(0, 2, true);

        let mut x = BitVec::new();
        x.push_bit(true);
        x.push_bit(true);
        x.push_bit(false);

        let y = m.matvec(&x);
        assert!(!y.get(0));

        let mut x2 = BitVec::new();
        x2.push_bit(true);
        x2.push_bit(true);
        x2.push_bit(true);

        let y2 = m.matvec(&x2);
        assert!(y2.get(0));
    }

    #[test]
    fn test_matvec_word_boundary_64() {
        let m = BitMatrix::identity(64);
        let mut x = BitVec::with_capacity(64);
        for i in 0..64 {
            x.push_bit(i % 2 == 0);
        }

        let y = m.matvec(&x);
        assert_eq!(y.len(), 64);
        for i in 0..64 {
            assert_eq!(y.get(i), i % 2 == 0);
        }
    }

    #[test]
    fn test_matvec_word_boundary_65() {
        let m = BitMatrix::identity(65);
        let mut x = BitVec::with_capacity(65);
        for i in 0..65 {
            x.push_bit(i % 3 == 0);
        }

        let y = m.matvec(&x);
        assert_eq!(y.len(), 65);
        for i in 0..65 {
            assert_eq!(y.get(i), i % 3 == 0);
        }
    }

    #[test]
    #[should_panic(expected = "input BitVec length must equal cols")]
    fn test_matvec_wrong_size() {
        let m = BitMatrix::zeros(3, 4);
        let x = BitVec::new(); // length 0, should be 4
        let _ = m.matvec(&x);
    }

    #[test]
    fn test_matvec_matches_sparse() {
        use gf2_core::sparse::SpBitMatrix;

        let mut m = BitMatrix::zeros(5, 7);
        m.set(0, 1, true);
        m.set(0, 3, true);
        m.set(1, 2, true);
        m.set(2, 0, true);
        m.set(2, 6, true);
        m.set(3, 4, true);
        m.set(4, 1, true);
        m.set(4, 5, true);

        let s = SpBitMatrix::from_dense(&m);

        let mut x = BitVec::new();
        for i in 0..7 {
            x.push_bit(i % 2 == 1);
        }

        let y_dense = m.matvec(&x);
        let y_sparse = s.matvec(&x);

        assert_eq!(y_dense.len(), y_sparse.len());
        for i in 0..y_dense.len() {
            assert_eq!(y_dense.get(i), y_sparse.get(i), "Mismatch at row {}", i);
        }
    }
}

#[cfg(test)]
mod matvec_transpose_tests {
    use super::*;

    #[test]
    fn test_matvec_transpose_empty() {
        let m = BitMatrix::zeros(0, 0);
        let x = BitVec::new();
        let y = m.matvec_transpose(&x);
        assert_eq!(y.len(), 0);
    }

    #[test]
    fn test_matvec_transpose_zero_matrix() {
        let m = BitMatrix::zeros(3, 4);
        let mut x = BitVec::new();
        for _ in 0..3 {
            x.push_bit(true);
        }
        let y = m.matvec_transpose(&x);
        assert_eq!(y.len(), 4);
        for i in 0..4 {
            assert!(!y.get(i), "All outputs should be zero");
        }
    }

    #[test]
    fn test_matvec_transpose_identity() {
        let m = BitMatrix::identity(4);
        let mut x = BitVec::new();
        x.push_bit(true);
        x.push_bit(false);
        x.push_bit(true);
        x.push_bit(false);

        let y = m.matvec_transpose(&x);
        assert_eq!(y.len(), 4);
        assert!(y.get(0));
        assert!(!y.get(1));
        assert!(y.get(2));
        assert!(!y.get(3));
    }

    #[test]
    fn test_matvec_transpose_simple() {
        // Matrix A:
        // [1 0 1]
        // [0 1 1]
        let mut m = BitMatrix::zeros(2, 3);
        m.set(0, 0, true);
        m.set(0, 2, true);
        m.set(1, 1, true);
        m.set(1, 2, true);

        let mut x = BitVec::new();
        x.push_bit(true);
        x.push_bit(false);

        let y = m.matvec_transpose(&x);
        assert_eq!(y.len(), 3);
        assert!(y.get(0));
        assert!(!y.get(1));
        assert!(y.get(2));
    }

    #[test]
    fn test_matvec_transpose_xor() {
        // Matrix:
        // [1]
        // [1]
        // [1]
        let mut m = BitMatrix::zeros(3, 1);
        m.set(0, 0, true);
        m.set(1, 0, true);
        m.set(2, 0, true);

        let mut x = BitVec::new();
        x.push_bit(true);
        x.push_bit(true);
        x.push_bit(false);

        let y = m.matvec_transpose(&x);
        assert_eq!(y.len(), 1);
        assert!(!y.get(0));
    }

    #[test]
    fn test_matvec_transpose_word_boundary_64() {
        let m = BitMatrix::identity(64);
        let mut x = BitVec::with_capacity(64);
        for i in 0..64 {
            x.push_bit(i % 2 == 0);
        }

        let y = m.matvec_transpose(&x);
        assert_eq!(y.len(), 64);
        for i in 0..64 {
            assert_eq!(y.get(i), i % 2 == 0);
        }
    }

    #[test]
    fn test_matvec_transpose_word_boundary_65() {
        let m = BitMatrix::identity(65);
        let mut x = BitVec::with_capacity(65);
        for i in 0..65 {
            x.push_bit(i % 3 == 0);
        }

        let y = m.matvec_transpose(&x);
        assert_eq!(y.len(), 65);
        for i in 0..65 {
            assert_eq!(y.get(i), i % 3 == 0);
        }
    }

    #[test]
    #[should_panic(expected = "input BitVec length must equal rows")]
    fn test_matvec_transpose_wrong_size() {
        let m = BitMatrix::zeros(3, 4);
        let x = BitVec::new(); // length 0, should be 3
        let _ = m.matvec_transpose(&x);
    }

    #[test]
    fn test_matvec_transpose_matches_sparse() {
        use gf2_core::sparse::SpBitMatrixDual;

        let mut m = BitMatrix::zeros(5, 7);
        m.set(0, 1, true);
        m.set(0, 3, true);
        m.set(1, 2, true);
        m.set(2, 0, true);
        m.set(2, 6, true);
        m.set(3, 4, true);
        m.set(4, 1, true);
        m.set(4, 5, true);

        let s = SpBitMatrixDual::from_dense(&m);

        let mut x = BitVec::new();
        for i in 0..5 {
            x.push_bit(i % 2 == 1);
        }

        let y_dense = m.matvec_transpose(&x);
        let y_sparse = s.matvec_transpose(&x);

        assert_eq!(y_dense.len(), y_sparse.len());
        for i in 0..y_dense.len() {
            assert_eq!(y_dense.get(i), y_sparse.get(i), "Mismatch at col {}", i);
        }
    }

    #[test]
    fn test_matvec_transpose_relationship() {
        let mut m = BitMatrix::zeros(3, 5);
        m.set(0, 1, true);
        m.set(0, 4, true);
        m.set(1, 0, true);
        m.set(1, 3, true);
        m.set(2, 2, true);

        let mut x1 = BitVec::new();
        for i in 0..5 {
            x1.push_bit(i == 2);
        }
        let y1 = m.matvec(&x1);

        let mut x2 = BitVec::new();
        for i in 0..3 {
            x2.push_bit(i == 2);
        }
        let y2 = m.matvec_transpose(&x2);

        assert_eq!(y1.len(), 3);
        assert_eq!(y2.len(), 5);
    }

    /// Deterministic bit pattern: zero, all-one, alternating, or hashed.
    fn pattern_bit(pattern: u64, i: usize, j: usize) -> bool {
        match pattern {
            0 => false,
            1 => true,
            2 => (i + j) % 2 == 1,
            _ => {
                let mut h =
                    (i as u64) << 32 ^ j as u64 ^ pattern.wrapping_mul(0x9e37_79b9_7f4a_7c15);
                h = (h ^ (h >> 31)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
                (h ^ (h >> 29)) & 1 == 1
            }
        }
    }

    #[test]
    fn test_matvec_transpose_into_matches_bit_serial_at_word_boundaries() {
        // Columns past 65 give rows of three, four, five and eight or nine
        // words.
        let sizes = [0usize, 1, 63, 64, 65];
        let col_sizes = [0usize, 1, 63, 64, 65, 129, 256, 257, 511, 512, 513];
        for &rows in &sizes {
            for &cols in &col_sizes {
                for m_pattern in 0..5u64 {
                    let mut m = BitMatrix::zeros(rows, cols);
                    for i in 0..rows {
                        for j in 0..cols {
                            m.set(i, j, pattern_bit(m_pattern, i, j));
                        }
                    }
                    for x_pattern in 0..5u64 {
                        let mut x = BitVec::zeros(rows);
                        for i in 0..rows {
                            x.set(i, pattern_bit(x_pattern, i, 1));
                        }
                        let expected = naive_transpose_product(&m, &x);

                        let allocated = m.matvec_transpose(&x);
                        assert_eq!(allocated.words(), expected.words());

                        let mut y = BitVec::ones(cols);
                        if cols > 0 {
                            let _ = y.rank(cols - 1);
                        }
                        m.matvec_transpose_into(&x, &mut y);
                        assert_eq!(y.len(), cols);
                        assert_eq!(
                            y.words(),
                            expected.words(),
                            "{rows}x{cols} m{m_pattern} x{x_pattern}"
                        );
                        if cols > 0 {
                            assert_eq!(y.rank(cols - 1), expected.count_ones());
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn test_matvec_transpose_masks_dirty_row_padding() {
        // One-word (register) and multiword rows, padding set through the
        // public row access.
        for (rows, cols) in [(1usize, 1usize), (3, 65), (5, 129), (2, 257)] {
            let mut m = BitMatrix::zeros(rows, cols);
            for r in 0..rows {
                m.row_words_mut(r).fill(u64::MAX);
            }
            let x = BitVec::ones(rows);
            let expected = naive_transpose_product(&m, &x);

            let allocated = m.matvec_transpose(&x);
            assert_eq!(allocated.words(), expected.words(), "{rows}x{cols}");
            assert_eq!(allocated.count_ones(), expected.count_ones());

            let mut y = BitVec::zeros(cols);
            m.matvec_transpose_into(&x, &mut y);
            assert_eq!(y.words(), expected.words(), "{rows}x{cols}");
            assert_eq!(y.count_ones(), expected.count_ones());
        }
    }

    #[test]
    #[should_panic(expected = "output BitVec length must equal cols")]
    fn test_matvec_transpose_into_wrong_output_size() {
        let m = BitMatrix::zeros(3, 4);
        let mut y = BitVec::zeros(5);
        m.matvec_transpose_into(&BitVec::zeros(3), &mut y);
    }

    #[test]
    #[should_panic(expected = "input BitVec length must equal rows")]
    fn test_matvec_transpose_into_wrong_input_size() {
        let m = BitMatrix::zeros(3, 4);
        let mut y = BitVec::zeros(4);
        m.matvec_transpose_into(&BitVec::zeros(2), &mut y);
    }
}

#[cfg(all(test, feature = "rand"))]
mod property_tests {
    use super::*;
    use proptest::prelude::*;
    use rand::rngs::StdRng;
    use rand::{Rng, SeedableRng};

    proptest! {
        #[test]
        fn matvec_identity_preserves_vector(seed in any::<u64>(), size in 1usize..100) {
            let mut rng = StdRng::seed_from_u64(seed);
            let id = BitMatrix::identity(size);
            let mut x = BitVec::with_capacity(size);
            for _ in 0..size {
                x.push_bit(rng.gen_bool(0.5));
            }

            let y = id.matvec(&x);

            prop_assert_eq!(x.len(), y.len());
            for i in 0..size {
                prop_assert_eq!(x.get(i), y.get(i));
            }
        }

        #[test]
        fn matvec_zero_produces_zero(
            rows in 1usize..50,
            cols in 1usize..50,
            seed in any::<u64>()
        ) {
            let m = BitMatrix::zeros(rows, cols);
            let mut rng = StdRng::seed_from_u64(seed);
            let mut x = BitVec::with_capacity(cols);
            for _ in 0..cols {
                x.push_bit(rng.gen_bool(0.5));
            }

            let y = m.matvec(&x);

            prop_assert_eq!(y.len(), rows);
            for i in 0..rows {
                prop_assert!(!y.get(i));
            }
        }

        #[test]
        fn matvec_transpose_identity_preserves_vector(
            seed in any::<u64>(),
            size in 1usize..100
        ) {
            let mut rng = StdRng::seed_from_u64(seed);
            let id = BitMatrix::identity(size);
            let mut x = BitVec::with_capacity(size);
            for _ in 0..size {
                x.push_bit(rng.gen_bool(0.5));
            }

            let y = id.matvec_transpose(&x);

            prop_assert_eq!(x.len(), y.len());
            for i in 0..size {
                prop_assert_eq!(x.get(i), y.get(i));
            }
        }

        #[test]
        fn matvec_matches_sparse_random(
            rows in 1usize..30,
            cols in 1usize..30,
            seed in any::<u64>()
        ) {
            use gf2_core::sparse::SpBitMatrix;

            let mut rng = StdRng::seed_from_u64(seed);
            let m = BitMatrix::random_with_probability(rows, cols, 0.3, &mut rng);
            let s = SpBitMatrix::from_dense(&m);

            let mut x = BitVec::with_capacity(cols);
            for _ in 0..cols {
                x.push_bit(rng.gen_bool(0.5));
            }

            let y_dense = m.matvec(&x);
            let y_sparse = s.matvec(&x);

            prop_assert_eq!(y_dense.len(), y_sparse.len());
            for i in 0..y_dense.len() {
                prop_assert_eq!(y_dense.get(i), y_sparse.get(i));
            }
        }

        #[test]
        fn matvec_transpose_into_matches_bit_serial_random(
            rows in prop::sample::select(vec![0usize, 1, 63, 64, 65, 130]),
            cols in prop::sample::select(vec![0usize, 1, 63, 64, 65, 129, 256, 257, 511, 512, 513]),
            seed in any::<u64>()
        ) {
            let mut rng = StdRng::seed_from_u64(seed);
            let m = BitMatrix::random(rows, cols, &mut rng);
            let x = BitVec::random_seeded(rows, rng.gen());
            let expected = naive_transpose_product(&m, &x);
            let mut y = BitVec::ones(cols);
            m.matvec_transpose_into(&x, &mut y);
            prop_assert_eq!(y.words(), expected.words());
        }

        #[test]
        fn matvec_transpose_matches_sparse_random(
            rows in 1usize..30,
            cols in 1usize..30,
            seed in any::<u64>()
        ) {
            use gf2_core::sparse::SpBitMatrixDual;

            let mut rng = StdRng::seed_from_u64(seed);
            let m = BitMatrix::random_with_probability(rows, cols, 0.3, &mut rng);
            let s = SpBitMatrixDual::from_dense(&m);

            let mut x = BitVec::with_capacity(rows);
            for _ in 0..rows {
                x.push_bit(rng.gen_bool(0.5));
            }

            let y_dense = m.matvec_transpose(&x);
            let y_sparse = s.matvec_transpose(&x);

            prop_assert_eq!(y_dense.len(), y_sparse.len());
            for i in 0..y_dense.len() {
                prop_assert_eq!(y_dense.get(i), y_sparse.get(i));
            }
        }
    }
}

mod mul_operator_tests {
    use super::*;

    const LENGTHS: [usize; 5] = [0, 1, 63, 64, 65];

    #[test]
    fn mul_operator_equals_matvec_at_word_boundaries() {
        for rows in LENGTHS {
            for cols in LENGTHS {
                let mut a = BitMatrix::zeros(rows, cols);
                for r in 0..rows {
                    for c in 0..cols {
                        a.set(r, c, (r * 5 + c * 3) % 7 < 3);
                    }
                }
                let mut x = BitVec::zeros(cols);
                for c in 0..cols {
                    x.set(c, c % 3 != 1);
                }

                let y = &a * &x;
                assert_eq!(y, a.matvec(&x), "{rows}×{cols}");
                assert_eq!(y.words().len(), rows.div_ceil(64));
                if !rows.is_multiple_of(64) {
                    assert_eq!(y.words().last().unwrap() >> (rows % 64), 0);
                }
            }
        }
    }

    #[test]
    #[should_panic(expected = "input BitVec length must equal cols")]
    fn mul_operator_panics_on_length_mismatch() {
        let _ = &BitMatrix::zeros(3, 64) * &BitVec::zeros(65);
    }
}

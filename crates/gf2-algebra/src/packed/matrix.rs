//! The column-major matrix over any [`PackedFieldVec`].

use gf2_core::gfp::Fp;

use super::PackedFieldVec;

/// Rectangular `rows × cols` matrix over `Fp<P>`, stored column-major as one
/// packed vector of length `rows` per column, so the column-iterating
/// permanent kernels borrow a column without copying.
///
/// Equality compares both dimensions and the ordered columns. This
/// distinguishes matrices with different row counts even when both have
/// zero columns. Debug output shows the dimensions and each stored column
/// using the vector type's formatter.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct PackedMatrix<const P: u64, V> {
    /// One vector per column, each of length `rows`.
    columns: Vec<V>,
    rows: usize,
    cols: usize,
}

impl<const P: u64, V: PackedFieldVec<Fp<P>>> PackedMatrix<P, V> {
    /// Construct a matrix from a row-major slice.
    ///
    /// The entry at row `i`, column `j` is `data[i * cols + j]`. `rows == 0`
    /// or `cols == 0` is allowed.
    ///
    /// # Panics
    ///
    /// Panics if `data.len() != rows * cols` or `rows * cols` overflows `usize`.
    pub fn from_row_major(rows: usize, cols: usize, data: &[Fp<P>]) -> Self {
        assert_eq!(
            Some(data.len()),
            rows.checked_mul(cols),
            "PackedMatrix::from_row_major: data.len() ({}) != rows ({rows}) * cols ({cols})",
            data.len()
        );
        let columns = (0..cols)
            .map(|j| {
                let column: Vec<_> = (0..rows).map(|i| data[i * cols + j]).collect();
                V::from_field_slice(&column)
            })
            .collect();
        Self {
            columns,
            rows,
            cols,
        }
    }

    /// Decode the matrix to a row-major vector of length `rows * cols`.
    pub fn to_row_major(&self) -> Vec<Fp<P>> {
        let mut data = Vec::with_capacity(self.rows * self.cols);
        for i in 0..self.rows {
            data.extend(self.columns.iter().map(|column| column.get(i)));
        }
        data
    }

    /// Number of rows.
    #[inline]
    pub fn rows(&self) -> usize {
        self.rows
    }

    /// Number of columns.
    #[inline]
    pub fn cols(&self) -> usize {
        self.cols
    }

    /// Borrow the `j`-th column, a vector of length `rows`.
    ///
    /// # Panics
    ///
    /// Panics if `j >= self.cols()`.
    #[inline]
    pub fn col(&self, j: usize) -> &V {
        assert!(
            j < self.cols,
            "PackedMatrix: column index {j} out of range (cols = {})",
            self.cols
        );
        &self.columns[j]
    }

    /// Reconstruct the `i`-th row as an owned vector of length `cols`, in
    /// `O(cols)` time.
    ///
    /// # Panics
    ///
    /// Panics if `i >= self.rows()`.
    pub fn row(&self, i: usize) -> V {
        assert!(
            i < self.rows,
            "PackedMatrix: row index {i} out of range (rows = {})",
            self.rows
        );
        let row: Vec<_> = self.columns.iter().map(|column| column.get(i)).collect();
        V::from_field_slice(&row)
    }

    /// Decode the entry at row `i`, column `j`.
    ///
    /// # Panics
    ///
    /// Panics if `i >= self.rows()` or `j >= self.cols()`.
    pub fn get(&self, i: usize, j: usize) -> Fp<P> {
        self.col(j).get(i)
    }

    /// Return a `cols × rows` matrix with `transposed.get(j, i) == self.get(i, j)`.
    pub fn transpose(&self) -> Self {
        Self {
            columns: (0..self.rows).map(|i| self.row(i)).collect(),
            rows: self.cols,
            cols: self.rows,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packed::Bipedal3Matrix;
    use proptest::prelude::*;

    fn det_data(rows: usize, cols: usize) -> Vec<Fp<3>> {
        (0..rows)
            .flat_map(|i| (0..cols).map(move |j| Fp::<3>::new(((i * 7 + j * 11 + 5) as u64) % 3)))
            .collect()
    }

    macro_rules! test_roundtrip {
        ($name:ident, $rows:expr, $cols:expr) => {
            #[test]
            fn $name() {
                let data = det_data($rows, $cols);
                let m = Bipedal3Matrix::from_row_major($rows, $cols, &data);
                assert_eq!(m.rows(), $rows);
                assert_eq!(m.cols(), $cols);
                let out = m.to_row_major();
                assert_eq!(out, data, "roundtrip mismatch for {}x{}", $rows, $cols);
            }
        };
    }

    #[test]
    fn test_from_row_major_to_row_major_roundtrip_0x0() {
        let m = Bipedal3Matrix::from_row_major(0, 0, &[]);
        assert_eq!(m.rows(), 0);
        assert_eq!(m.cols(), 0);
        assert!(m.to_row_major().is_empty());
    }

    #[test]
    fn test_from_row_major_to_row_major_roundtrip_0x5() {
        let m = Bipedal3Matrix::from_row_major(0, 5, &[]);
        assert_eq!(m.rows(), 0);
        assert_eq!(m.cols(), 5);
        assert!(m.to_row_major().is_empty());
    }

    #[test]
    fn test_from_row_major_to_row_major_roundtrip_5x0() {
        let m = Bipedal3Matrix::from_row_major(5, 0, &[]);
        assert_eq!(m.rows(), 5);
        assert_eq!(m.cols(), 0);
        assert!(m.to_row_major().is_empty());
    }

    test_roundtrip!(test_from_row_major_to_row_major_roundtrip_1x1, 1, 1);
    test_roundtrip!(test_from_row_major_to_row_major_roundtrip_1x64, 1, 64);
    test_roundtrip!(test_from_row_major_to_row_major_roundtrip_64x1, 64, 1);
    test_roundtrip!(test_from_row_major_to_row_major_roundtrip_63x63, 63, 63);
    test_roundtrip!(test_from_row_major_to_row_major_roundtrip_63x64, 63, 64);
    test_roundtrip!(test_from_row_major_to_row_major_roundtrip_64x63, 64, 63);
    test_roundtrip!(test_from_row_major_to_row_major_roundtrip_64x64, 64, 64);
    test_roundtrip!(test_from_row_major_to_row_major_roundtrip_64x65, 64, 65);
    test_roundtrip!(test_from_row_major_to_row_major_roundtrip_65x64, 65, 64);
    test_roundtrip!(test_from_row_major_to_row_major_roundtrip_65x65, 65, 65);

    macro_rules! test_get {
        ($name:ident, $rows:expr, $cols:expr) => {
            #[test]
            fn $name() {
                let data = det_data($rows, $cols);
                let m = Bipedal3Matrix::from_row_major($rows, $cols, &data);
                for i in 0..$rows {
                    for j in 0..$cols {
                        assert_eq!(
                            m.get(i, j),
                            data[i * $cols + j],
                            "get({},{}) mismatch for {}x{}",
                            i,
                            j,
                            $rows,
                            $cols
                        );
                    }
                }
            }
        };
    }

    test_get!(test_get_1x1, 1, 1);
    test_get!(test_get_1x64, 1, 64);
    test_get!(test_get_64x1, 64, 1);
    test_get!(test_get_63x63, 63, 63);
    test_get!(test_get_63x64, 63, 64);
    test_get!(test_get_64x63, 64, 63);
    test_get!(test_get_64x64, 64, 64);
    test_get!(test_get_65x65, 65, 65);

    #[test]
    fn test_col_returns_correct_vec() {
        let data = det_data(5, 3);
        let m = Bipedal3Matrix::from_row_major(5, 3, &data);
        for j in 0..3 {
            for i in 0..5 {
                assert_eq!(
                    m.col(j).get(i),
                    m.get(i, j),
                    "col({}).get({}) != get({}, {})",
                    j,
                    i,
                    i,
                    j
                );
            }
        }
    }

    #[test]
    fn test_row_returns_correct_vec() {
        let data = det_data(5, 3);
        let m = Bipedal3Matrix::from_row_major(5, 3, &data);
        for i in 0..5 {
            let row_vec = m.row(i);
            for j in 0..3 {
                assert_eq!(
                    row_vec.get(j),
                    m.get(i, j),
                    "row({}).get({}) != get({}, {})",
                    i,
                    j,
                    i,
                    j
                );
            }
        }
    }

    #[test]
    #[should_panic(expected = "out of range")]
    fn test_get_panics_out_of_range_row() {
        let m = Bipedal3Matrix::from_row_major(3, 4, &det_data(3, 4));
        let _ = m.get(3, 0);
    }

    #[test]
    #[should_panic(expected = "out of range")]
    fn test_get_panics_out_of_range_col() {
        let m = Bipedal3Matrix::from_row_major(3, 4, &det_data(3, 4));
        let _ = m.get(0, 4);
    }

    #[test]
    #[should_panic(expected = "out of range")]
    fn test_col_panics_out_of_range() {
        let m = Bipedal3Matrix::from_row_major(3, 4, &det_data(3, 4));
        let _ = m.col(4);
    }

    #[test]
    #[should_panic(expected = "out of range")]
    fn test_row_panics_out_of_range() {
        let m = Bipedal3Matrix::from_row_major(3, 4, &det_data(3, 4));
        let _ = m.row(3);
    }

    #[test]
    #[should_panic(expected = "data.len()")]
    fn test_from_row_major_panics_on_length_mismatch() {
        let data: Vec<Fp<3>> = (0..5u64).map(|v| Fp::<3>::new(v % 3)).collect();
        let _ = Bipedal3Matrix::from_row_major(2, 3, &data);
    }

    #[test]
    #[should_panic(expected = "data.len()")]
    fn test_from_row_major_panics_on_a_shape_past_usize() {
        let _ = Bipedal3Matrix::from_row_major(1 << (usize::BITS - 1), 2, &[]);
    }

    #[test]
    fn test_debug_lists_the_shape_and_the_lanes() {
        let m = Bipedal3Matrix::from_row_major(1, 2, &[1, 2].map(Fp::new));
        assert_eq!(
            format!("{m:?}"),
            "PackedMatrix { columns: [Bipedal3Vec { lanes: [1] }, \
             Bipedal3Vec { lanes: [2] }], rows: 1, cols: 2 }"
        );
    }

    macro_rules! test_transpose_roundtrip {
        ($name:ident, $rows:expr, $cols:expr) => {
            #[test]
            fn $name() {
                let data = det_data($rows, $cols);
                let m = Bipedal3Matrix::from_row_major($rows, $cols, &data);
                let tt = m.transpose().transpose();
                assert_eq!(
                    m, tt,
                    "transpose().transpose() != self for {}x{}",
                    $rows, $cols
                );
            }
        };
    }

    test_transpose_roundtrip!(test_transpose_roundtrip_1x1, 1, 1);
    test_transpose_roundtrip!(test_transpose_roundtrip_5x7, 5, 7);
    test_transpose_roundtrip!(test_transpose_roundtrip_63x65, 63, 65);
    test_transpose_roundtrip!(test_transpose_roundtrip_64x64, 64, 64);
    test_transpose_roundtrip!(test_transpose_roundtrip_64x100, 64, 100);
    test_transpose_roundtrip!(test_transpose_roundtrip_130x17, 130, 17);

    #[test]
    fn test_transpose_value_check_5x3() {
        let data = det_data(5, 3);
        let m = Bipedal3Matrix::from_row_major(5, 3, &data);
        let t = m.transpose();
        assert_eq!(t.rows(), 3);
        assert_eq!(t.cols(), 5);
        for i in 0..5 {
            for j in 0..3 {
                assert_eq!(
                    t.get(j, i),
                    m.get(i, j),
                    "transpose value mismatch at (i={}, j={}): t.get({},{})={:?}, m.get({},{})={:?}",
                    i, j, j, i, t.get(j, i), i, j, m.get(i, j)
                );
            }
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig { cases: 100, .. ProptestConfig::default() })]

        #[test]
        fn test_proptest_transpose_roundtrip_random_shapes(
            rows in 0usize..130,
            cols in 0usize..130,
            seed in 0u64..u64::MAX,
        ) {
            let n = rows * cols;
            let mut rng = gf2_core::rng::Lcg::new(seed);
            let data: Vec<Fp<3>> = (0..n).map(|_| Fp::<3>::new(rng.next_u64() % 3)).collect();
            let m = Bipedal3Matrix::from_row_major(rows, cols, &data);
            let tt = m.transpose().transpose();
            prop_assert_eq!(m, tt, "transpose roundtrip failed for {}x{}", rows, cols);
        }
    }
}

use gf2_core::gfp::Fp;
#[cfg(any(feature = "f5", feature = "f7"))]
use proptest::prelude::*;
#[cfg(any(feature = "f5", feature = "f7"))]
use proptest::test_runner::{TestCaseError, TestRunner};

use super::PackedField;

#[cfg(any(feature = "f5", feature = "f7"))]
pub(super) fn check_arithmetic<const P: u64, T: PackedField<Fp<P>>>(pack: impl Fn(&[Fp<P>]) -> T) {
    // Rotate the residue pattern so every lane sees every residue, including
    // zero and one, even when the random cases change.
    for offset in 0..P {
        let residues = |offset| {
            (0..T::LANES)
                .map(|lane| (lane as u64 + offset) % P)
                .collect::<Vec<_>>()
        };
        check_case(
            &residues(offset),
            &residues(offset + 1),
            &residues(offset + 2),
            &pack,
        )
        .expect("packed arithmetic on rotating residues");
    }

    let operands = || prop::collection::vec(0..P, T::LANES);
    let mut runner = TestRunner::new(ProptestConfig {
        failure_persistence: None,
        ..ProptestConfig::with_cases(1000)
    });
    runner
        .run(&(operands(), operands(), operands()), |(a, b, c)| {
            check_case(&a, &b, &c, &pack)
        })
        .expect("packed arithmetic on generated residues");
}

#[cfg(any(feature = "f5", feature = "f7"))]
fn check_case<const P: u64, T: PackedField<Fp<P>>>(
    a_values: &[u64],
    b_values: &[u64],
    c_values: &[u64],
    pack: &impl Fn(&[Fp<P>]) -> T,
) -> Result<(), TestCaseError> {
    let encode = |values: &[u64]| pack(&values.iter().copied().map(Fp::new).collect::<Vec<_>>());
    let (a, b, c) = (encode(a_values), encode(b_values), encode(c_values));

    let sum = a.add(b);
    let product = a.mul(b);
    let negated = a.neg();
    prop_assert_eq!(sum, b.add(a), "additive commutativity");
    prop_assert_eq!(product, b.mul(a), "multiplicative commutativity");
    prop_assert_eq!(a.mul(b.add(c)), product.add(a.mul(c)), "distributivity");
    prop_assert_eq!(negated.neg(), a, "negation involution");

    // Compare with the generated residues so encoding and decoding errors
    // cannot change the input to the scalar oracle.
    let difference = a.sub(b);
    for (i, (&x, &y)) in a_values.iter().zip(b_values).enumerate() {
        prop_assert_eq!(sum.lane(i).value(), (x + y) % P, "add lane {}", i);
        prop_assert_eq!(
            difference.lane(i).value(),
            (x + P - y) % P,
            "sub lane {}",
            i
        );
        prop_assert_eq!(product.lane(i).value(), (x * y) % P, "mul lane {}", i);
        prop_assert_eq!(negated.lane(i).value(), (P - x) % P, "neg lane {}", i);
    }
    Ok(())
}

/// `fold(word, n)` is the product of lanes `0..n` for every `n`, whichever lane
/// holds a zero. Permanents of an order out of reach of a `2^n` walk rest on
/// this check of the high lanes.
pub(super) fn check_fold<const P: u64, T: PackedField<Fp<P>>>(fold: fn(T, usize) -> Fp<P>) {
    // Consecutive nonzero residues: the prefix products change at each lane
    // whose residue is not one.
    let lane = |i: usize| Fp::new(1 + i as u64 % (P - 1));
    let units = (0..T::LANES).fold(T::zero(), |word, i| word.with_lane(i, lane(i)));
    for n in 1..=T::LANES {
        let product = (0..n).fold(Fp::new(1), |acc, i| acc * lane(i));
        assert_eq!(fold(units, n), product, "F_{P}, n={n}");
        for zero in 0..T::LANES {
            let expected = if zero < n { Fp::new(0) } else { product };
            let word = units.with_lane(zero, Fp::new(0));
            assert_eq!(fold(word, n), expected, "F_{P}, n={n}, zero lane {zero}");
        }
    }
}

#[cfg(any(feature = "f5", feature = "f7"))]
macro_rules! matrix_layout_tests {
    ($module:ident, $matrix:ident, $packed:ident, $prime:literal) => {
        mod $module {
            use super::super::{$matrix, $packed, PackedField, PackedFieldVec};
            use gf2_core::gfp::Fp;

            #[test]
            fn test_matrix_layout() {
                let lanes = <$packed as PackedField<Fp<$prime>>>::LANES;
                for (rows, cols) in [
                    (0, 0),
                    (0, 3),
                    (3, 0),
                    (1, 1),
                    (3, 1),
                    (3, lanes - 1),
                    (3, lanes),
                    (3, lanes + 1),
                    (lanes + 1, lanes - 1),
                ] {
                    let data: Vec<_> = (0..rows)
                        .flat_map(|i| {
                            (0..cols)
                                .map(move |j| Fp::<$prime>::new((2 * i + j + 1) as u64 % $prime))
                        })
                        .collect();
                    let matrix = $matrix::from_row_major(&data, rows, cols);
                    assert_eq!(matrix.to_row_major(), data, "round trip for {rows}x{cols}");

                    for i in 0..rows {
                        let row = matrix.row(i);
                        assert_eq!(row.len(), cols);
                        for j in 0..cols {
                            assert_eq!(row.get(j), data[i * cols + j], "row({i}).get({j})");
                        }
                    }

                    let mut transposed_data = vec![Fp::<$prime>::new(0); data.len()];
                    for i in 0..rows {
                        for j in 0..cols {
                            transposed_data[j * rows + i] = data[i * cols + j];
                        }
                    }
                    let expected = $matrix::from_row_major(&transposed_data, cols, rows);
                    let transposed = matrix.transpose();
                    assert_eq!(transposed, expected, "transpose for {rows}x{cols}");
                    assert_eq!(
                        transposed.transpose(),
                        matrix,
                        "involution for {rows}x{cols}"
                    );
                }
            }

            #[test]
            #[should_panic(expected = "out of range")]
            fn test_row_panics_out_of_range() {
                let matrix = $matrix::from_row_major(&[], 3, 0);
                let _ = matrix.row(3);
            }
        }
    };
}

#[cfg(feature = "f5")]
matrix_layout_tests!(packed5_matrix, Packed5Matrix, Packed5, 5);
#[cfg(feature = "f7")]
matrix_layout_tests!(packed7_matrix, Packed7Matrix, Packed7, 7);

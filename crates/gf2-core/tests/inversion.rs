//! `BitMatrix` inversion over GF(2).

use gf2_core::alg::m4rm::multiply;
use gf2_core::alg::rref::TableSchedule;
use gf2_core::matrix::BitMatrix;
use gf2_core::reference::{BitInverse, Routes};
use proptest::prelude::*;

const SCALAR: Routes = Routes::AUTOMATIC.with_bit_inverse(BitInverse::Scalar);

#[test]
fn test_invert_identity() {
    let id = BitMatrix::identity(3);
    let inv = id.inv().expect("identity should be invertible");

    assert_eq!(inv.rows(), 3);
    assert_eq!(inv.cols(), 3);

    for r in 0..3 {
        for c in 0..3 {
            assert_eq!(
                inv.get(r, c),
                r == c,
                "inv at ({}, {}) should be {}",
                r,
                c,
                r == c
            );
        }
    }
}

#[test]
fn test_invert_singular_zero() {
    let m = BitMatrix::zeros(3, 3);
    let inv = m.inv();

    assert!(inv.is_none(), "zero matrix should not be invertible");
}

#[test]
fn test_invert_singular_duplicate_rows() {
    let mut m = BitMatrix::zeros(3, 3);
    m.set(0, 0, true);
    m.set(0, 1, true);
    m.set(1, 0, true);
    m.set(1, 1, true);
    m.set(2, 2, true);

    let inv = m.inv();

    assert!(
        inv.is_none(),
        "matrix with duplicate rows should not be invertible"
    );
}

#[test]
fn test_invert_simple_2x2() {
    // [[1, 1], [1, 0]]
    let mut m = BitMatrix::zeros(2, 2);
    m.set(0, 0, true);
    m.set(0, 1, true);
    m.set(1, 0, true);

    let inv = m.inv().expect("should be invertible");

    let product = multiply(&m, &inv);

    for r in 0..2 {
        for c in 0..2 {
            let expected = r == c;
            assert_eq!(
                product.get(r, c),
                expected,
                "m × inv at ({}, {}) should be {}",
                r,
                c,
                expected
            );
        }
    }
}

#[test]
fn test_invert_and_verify_3x3() {
    // [[1,1,1], [1,0,1], [1,1,0]]
    let mut m = BitMatrix::zeros(3, 3);
    m.set(0, 0, true);
    m.set(0, 1, true);
    m.set(0, 2, true);
    m.set(1, 0, true);
    m.set(1, 2, true);
    m.set(2, 0, true);
    m.set(2, 1, true);

    let inv = m.inv().expect("should be invertible");

    let product = multiply(&m, &inv);

    for r in 0..3 {
        for c in 0..3 {
            assert_eq!(product.get(r, c), r == c);
        }
    }
}

#[test]
fn test_invert_random_4x4() {
    use rand::rngs::StdRng;
    use rand::{Rng, SeedableRng};

    let mut rng = StdRng::seed_from_u64(42);

    for _attempt in 0..10 {
        let mut m = BitMatrix::identity(4);

        for _ in 0..6 {
            let r = rng.gen_range(0..4);
            let c = rng.gen_range(0..4);
            m.set(r, c, !m.get(r, c));
        }

        if let Some(inv) = m.inv() {
            let product = multiply(&m, &inv);

            for r in 0..4 {
                for c in 0..4 {
                    assert_eq!(product.get(r, c), r == c, "failed at ({}, {})", r, c);
                }
            }
            return;
        }
    }

    panic!("couldn't generate invertible matrix in 10 attempts");
}

#[test]
fn test_invert_random_8x8() {
    use rand::rngs::StdRng;
    use rand::{Rng, SeedableRng};

    let mut rng = StdRng::seed_from_u64(123);

    for _attempt in 0..20 {
        let mut m = BitMatrix::identity(8);

        for _ in 0..20 {
            let r = rng.gen_range(0..8);
            let c = rng.gen_range(0..8);
            m.set(r, c, !m.get(r, c));
        }

        if let Some(inv) = m.inv() {
            let product = multiply(&m, &inv);

            for r in 0..8 {
                for c in 0..8 {
                    assert_eq!(product.get(r, c), r == c);
                }
            }
            return;
        }
    }

    panic!("couldn't generate invertible matrix in 20 attempts");
}

#[test]
fn test_invert_various_sizes() {
    let mut m1 = BitMatrix::identity(1);
    m1.set(0, 0, true);
    let inv1 = m1.inv().expect("1x1 [1] should be invertible");
    assert!(inv1.get(0, 0));

    let m5 = BitMatrix::identity(5);
    let inv5 = m5.inv().expect("5x5 identity should be invertible");

    for r in 0..5 {
        for c in 0..5 {
            assert_eq!(inv5.get(r, c), r == c);
        }
    }
}

#[test]
#[should_panic(expected = "coefficient matrix must be square")]
fn test_invert_non_square() {
    let _ = BitMatrix::zeros(3, 4).inv();
}

#[test]
#[should_panic(expected = "coefficient matrix must be square")]
fn test_invert_with_schedule_non_square() {
    let _ = BitMatrix::zeros(3, 4).inv_with_schedule(TableSchedule::for_shape(3, 8));
}

#[test]
fn test_invert_property_double_inverse() {
    // [[1,1,1], [1,0,1], [1,1,0]]
    let mut m = BitMatrix::zeros(3, 3);
    m.set(0, 0, true);
    m.set(0, 1, true);
    m.set(0, 2, true);
    m.set(1, 0, true);
    m.set(1, 2, true);
    m.set(2, 0, true);
    m.set(2, 1, true);

    let inv = m.inv().expect("should be invertible");
    let inv_inv = inv.inv().expect("inverse should also be invertible");

    for r in 0..3 {
        for c in 0..3 {
            assert_eq!(inv_inv.get(r, c), m.get(r, c));
        }
    }
}

fn boundary_sizes() -> Vec<usize> {
    vec![0, 1, 7, 8, 9, 63, 64, 65, 127, 128, 129]
}

#[test]
fn test_blocked_inverse_bit_exact_with_scalar_on_boundaries() {
    // Identity is invertible at every boundary, so this exercises every size
    // without needing seed-driven random search.
    for n in boundary_sizes() {
        let id = BitMatrix::identity(n);
        let scalar = SCALAR.on(&id).inv();
        let m4ri = id.inv_with_schedule(TableSchedule::for_shape(n, 2 * n));
        assert_eq!(scalar, m4ri, "identity at n={n}: scalar vs m4ri");
        assert_eq!(
            id.inv(),
            scalar,
            "dispatch at n={n}: must equal scalar (== m4ri)"
        );
    }
}

/// Fixed budgets plus the two the schedule rule derives for `[A | I]` rows:
/// twice the table bytes (rows within L2) and an L2-sized budget.
fn schedule_budgets(n: usize, table_bits: usize) -> [usize; 6] {
    let row_bytes = 8 * (2 * n).div_ceil(64);
    [
        0,
        1 << 10,
        1 << 16,
        usize::MAX,
        2 * (row_bytes << table_bits),
        1 << 20,
    ]
}

/// Orders 257 and 300 give `[A | I]` rows that reach the SIMD table update.
#[test]
fn table_schedules_invert_like_scalar() {
    for n in boundary_sizes().into_iter().chain([200, 257, 300]) {
        for seed in 0..4 {
            let m = BitMatrix::random_seeded(n, n, seed);
            let scalar = SCALAR.on(&m).inv();
            for table_bits in 1..=10 {
                for table_bytes in schedule_budgets(n, table_bits) {
                    let schedule = TableSchedule::new(table_bits, table_bytes);
                    assert_eq!(
                        m.inv_with_schedule(schedule),
                        scalar,
                        "n={n} seed={seed} {schedule:?}"
                    );
                }
            }
        }
    }
}

/// A row that sums two others leaves a dependent left-half column for every
/// stripe schedule to detect.
#[test]
fn table_schedules_reject_singular_like_scalar() {
    for n in [3, 63, 64, 65, 129, 257, 300] {
        let mut m = BitMatrix::random_seeded(n, n, n as u64);
        let dependent = n / 2;
        for c in 0..n {
            m.set(dependent, c, m.get(0, c) ^ m.get(n - 1, c));
        }
        assert_eq!(SCALAR.on(&m).inv(), None, "n={n}");
        for table_bits in 1..=10 {
            for table_bytes in schedule_budgets(n, table_bits) {
                let schedule = TableSchedule::new(table_bits, table_bytes);
                assert_eq!(m.inv_with_schedule(schedule), None, "n={n} {schedule:?}");
            }
        }
    }
}

/// A left-half column copying its predecessor at a stripe or word boundary is
/// dependent under every schedule, and the matrix before the copy inverts
/// like scalar.
#[test]
fn table_schedules_reject_dependent_boundary_columns() {
    for n in [65, 129, 257] {
        for copy in [1, 24, 56, 63, 64, 65, 112, 128] {
            if copy >= n {
                continue;
            }
            let m = BitMatrix::random_seeded(n, n, (n * copy) as u64);
            let scalar = SCALAR.on(&m).inv();
            let mut singular = m.clone();
            for r in 0..n {
                singular.set(r, copy, m.get(r, copy - 1));
            }
            for table_bits in [1, 3, 7, 8, 10] {
                for table_bytes in [0, usize::MAX] {
                    let schedule = TableSchedule::new(table_bits, table_bytes);
                    assert_eq!(
                        m.inv_with_schedule(schedule),
                        scalar,
                        "n={n} copy={copy} {schedule:?}"
                    );
                    assert_eq!(
                        singular.inv_with_schedule(schedule),
                        None,
                        "n={n} copy={copy} {schedule:?}"
                    );
                }
            }
        }
    }
}

proptest! {
    #[test]
    fn prop_blocked_inverse_equals_gauss(
        n in prop_oneof![
            Just(1usize), Just(7), Just(8), Just(9), Just(15), Just(16),
            Just(31), Just(32), Just(63), Just(64), Just(65), Just(127),
            Just(128), Just(129),
        ],
        seed in any::<u64>(),
    ) {
        let m = BitMatrix::random_seeded(n, n, seed);
        let scalar = SCALAR.on(&m).inv();
        let m4ri = m.inv_with_schedule(TableSchedule::for_shape(n, 2 * n));
        prop_assert_eq!(scalar.clone(), m4ri.clone(),
            "scalar vs m4ri mismatch at n={}, seed={}", n, seed);
        if let Some(inv) = m4ri {
            let product = multiply(&m, &inv);
            let id = BitMatrix::identity(n);
            prop_assert_eq!(product, id,
                "m × m^-1 ≠ I at n={}, seed={}", n, seed);
        } else {
            prop_assert!(scalar.is_none());
        }
    }
}

#[test]
fn test_invert_permutation_matrix() {
    let mut m = BitMatrix::zeros(3, 3);
    m.set(0, 2, true);
    m.set(1, 1, true);
    m.set(2, 0, true);

    let inv = m.inv().expect("permutation matrix should be invertible");

    let product = multiply(&m, &inv);
    for r in 0..3 {
        for c in 0..3 {
            assert_eq!(product.get(r, c), r == c);
        }
    }
}

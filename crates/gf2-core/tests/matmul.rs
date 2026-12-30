//! `BitMatrix` multiplication over GF(2).

use gf2_core::alg::m4rm::multiply;
use gf2_core::compute::{ComputeBackend, CpuBackend};
use gf2_core::matrix::BitMatrix;
#[cfg(feature = "parallel")]
use std::num::NonZeroUsize;

fn naive_multiply(a: &BitMatrix, b: &BitMatrix) -> BitMatrix {
    assert_eq!(
        a.cols(),
        b.rows(),
        "incompatible dimensions for multiplication"
    );

    let m = a.rows();
    let n = b.cols();
    let k = a.cols();

    let mut c = BitMatrix::zeros(m, n);

    for i in 0..m {
        for j in 0..n {
            let mut sum = false;
            for p in 0..k {
                sum ^= a.get(i, p) & b.get(p, j);
            }
            c.set(i, j, sum);
        }
    }

    c
}

#[test]
fn test_multiply_small_square() {
    let mut a = BitMatrix::zeros(2, 2);
    a.set(0, 0, true);
    a.set(0, 1, true);
    a.set(1, 1, true);

    let mut b = BitMatrix::zeros(2, 2);
    b.set(0, 0, true);
    b.set(1, 0, true);
    b.set(1, 1, true);

    let c = multiply(&a, &b);
    let expected = naive_multiply(&a, &b);

    assert_eq!(c.rows(), 2);
    assert_eq!(c.cols(), 2);

    for r in 0..2 {
        for col in 0..2 {
            assert_eq!(
                c.get(r, col),
                expected.get(r, col),
                "mismatch at ({}, {})",
                r,
                col
            );
        }
    }
}

#[test]
fn test_multiply_identity_left() {
    let mut a = BitMatrix::zeros(3, 4);
    a.set(0, 1, true);
    a.set(1, 2, true);
    a.set(2, 3, true);

    let i = BitMatrix::identity(3);
    let c = multiply(&i, &a);

    for r in 0..3 {
        for col in 0..4 {
            assert_eq!(c.get(r, col), a.get(r, col), "I×A != A at ({}, {})", r, col);
        }
    }
}

#[test]
fn test_multiply_identity_right() {
    let mut a = BitMatrix::zeros(3, 4);
    a.set(0, 1, true);
    a.set(1, 2, true);
    a.set(2, 3, true);

    let i = BitMatrix::identity(4);
    let c = multiply(&a, &i);

    for r in 0..3 {
        for col in 0..4 {
            assert_eq!(c.get(r, col), a.get(r, col), "A×I != A at ({}, {})", r, col);
        }
    }
}

#[test]
fn test_multiply_zero() {
    let a = BitMatrix::zeros(3, 4);
    let b = BitMatrix::zeros(4, 5);

    let c = multiply(&a, &b);

    assert_eq!(c.rows(), 3);
    assert_eq!(c.cols(), 5);

    for r in 0..3 {
        for col in 0..5 {
            assert!(!c.get(r, col));
        }
    }
}

#[test]
fn test_multiply_rectangular() {
    let mut a = BitMatrix::zeros(2, 3);
    a.set(0, 0, true);
    a.set(0, 1, true);
    a.set(1, 1, true);
    a.set(1, 2, true);

    let mut b = BitMatrix::zeros(3, 2);
    b.set(0, 0, true);
    b.set(1, 1, true);
    b.set(2, 0, true);

    let c = multiply(&a, &b);
    let expected = naive_multiply(&a, &b);

    assert_eq!(c.rows(), 2);
    assert_eq!(c.cols(), 2);

    for r in 0..2 {
        for col in 0..2 {
            assert_eq!(c.get(r, col), expected.get(r, col));
        }
    }
}

#[test]
fn test_multiply_vs_naive_4x4() {
    use rand::rngs::StdRng;
    use rand::{Rng, SeedableRng};

    let mut rng = StdRng::seed_from_u64(42);

    let mut a = BitMatrix::zeros(4, 4);
    let mut b = BitMatrix::zeros(4, 4);

    for i in 0..4 {
        for j in 0..4 {
            a.set(i, j, rng.gen_bool(0.5));
            b.set(i, j, rng.gen_bool(0.5));
        }
    }

    let c = multiply(&a, &b);
    let expected = naive_multiply(&a, &b);

    for r in 0..4 {
        for col in 0..4 {
            assert_eq!(c.get(r, col), expected.get(r, col));
        }
    }
}

#[test]
fn test_multiply_vs_naive_8x8() {
    use rand::rngs::StdRng;
    use rand::{Rng, SeedableRng};

    let mut rng = StdRng::seed_from_u64(123);

    let mut a = BitMatrix::zeros(8, 8);
    let mut b = BitMatrix::zeros(8, 8);

    for i in 0..8 {
        for j in 0..8 {
            a.set(i, j, rng.gen_bool(0.5));
            b.set(i, j, rng.gen_bool(0.5));
        }
    }

    let c = multiply(&a, &b);
    let expected = naive_multiply(&a, &b);

    for r in 0..8 {
        for col in 0..8 {
            assert_eq!(c.get(r, col), expected.get(r, col));
        }
    }
}

#[test]
fn test_multiply_vs_naive_rectangular_various() {
    use rand::rngs::StdRng;
    use rand::{Rng, SeedableRng};

    let test_cases = [(5, 7, 3), (10, 15, 8), (16, 16, 16), (20, 10, 15)];

    for (idx, (m, k, n)) in test_cases.iter().enumerate() {
        let mut rng = StdRng::seed_from_u64(1000 + idx as u64);

        let mut a = BitMatrix::zeros(*m, *k);
        let mut b = BitMatrix::zeros(*k, *n);

        for i in 0..*m {
            for j in 0..*k {
                a.set(i, j, rng.gen_bool(0.5));
            }
        }

        for i in 0..*k {
            for j in 0..*n {
                b.set(i, j, rng.gen_bool(0.5));
            }
        }

        let c = multiply(&a, &b);
        let expected = naive_multiply(&a, &b);

        assert_eq!(c.rows(), *m);
        assert_eq!(c.cols(), *n);

        for r in 0..*m {
            for col in 0..*n {
                assert_eq!(
                    c.get(r, col),
                    expected.get(r, col),
                    "mismatch at ({}, {}) for test case {}x{}x{}",
                    r,
                    col,
                    m,
                    k,
                    n
                );
            }
        }
    }
}

#[test]
fn test_multiply_large_64x64() {
    use rand::rngs::StdRng;
    use rand::{Rng, SeedableRng};

    let mut rng = StdRng::seed_from_u64(9999);

    let mut a = BitMatrix::zeros(64, 64);
    let mut b = BitMatrix::zeros(64, 64);

    for i in 0..64 {
        for j in 0..64 {
            a.set(i, j, rng.gen_bool(0.5));
            b.set(i, j, rng.gen_bool(0.5));
        }
    }

    let c = multiply(&a, &b);
    let expected = naive_multiply(&a, &b);

    for r in 0..64 {
        for col in 0..64 {
            assert_eq!(c.get(r, col), expected.get(r, col));
        }
    }
}

#[test]
fn test_multiply_with_word_boundaries() {
    use rand::rngs::StdRng;
    use rand::{Rng, SeedableRng};

    let mut rng = StdRng::seed_from_u64(2024);

    let mut a = BitMatrix::zeros(10, 65);
    let mut b = BitMatrix::zeros(65, 10);

    for i in 0..10 {
        for j in 0..65 {
            a.set(i, j, rng.gen_bool(0.5));
        }
    }

    for i in 0..65 {
        for j in 0..10 {
            b.set(i, j, rng.gen_bool(0.5));
        }
    }

    let c = multiply(&a, &b);
    let expected = naive_multiply(&a, &b);

    for r in 0..10 {
        for col in 0..10 {
            assert_eq!(c.get(r, col), expected.get(r, col));
        }
    }
}

#[test]
#[should_panic(expected = "incompatible")]
fn test_multiply_incompatible_dimensions() {
    let a = BitMatrix::zeros(3, 4);
    let b = BitMatrix::zeros(5, 6); // 4 != 5

    let _ = multiply(&a, &b);
}

#[test]
fn matmul_routes_match_bitwise_on_rectangular_boundaries() {
    let boundaries = [0, 1, 63, 64, 65];
    let mut shapes = Vec::new();
    for m in boundaries {
        for k in boundaries {
            for n in boundaries {
                shapes.push((m, k, n));
            }
        }
    }
    // Cross word boundaries with a partial table, group and output block.
    shapes.extend([
        (8, 65, 256),
        (65, 65, 257),
        (65, 1, 257),
        (17, 131, 513),
        (9, 127, 1024),
        (7, 129, 2048),
        (9, 113, 4096),
    ]);
    let cases = shapes
        .into_iter()
        .map(|(m, k, n)| {
            let a = BitMatrix::random_seeded(m, k, 0x378);
            let b = BitMatrix::random_seeded(k, n, 0xD23);
            let expected = naive_multiply(&a, &b);
            (a, b, expected)
        })
        .collect::<Vec<_>>();

    for (a, b, expected) in &cases {
        assert_eq!(a * b, *expected);
        for (width, count, block) in [
            (1, 8, 1),
            (3, 1, 7),
            (5, 3, 11),
            (7, 8, 16),
            (8, 8, usize::MAX),
        ] {
            use gf2_core::reference::{Extent, M4rmShape, Routes, SkinnyOutput};
            let exact = |n: usize| Extent::Exactly(n.try_into().unwrap());
            let shape = M4rmShape::AUTOMATIC
                .with_table_width(exact(width))
                .with_table_count(exact(count))
                .with_row_block(exact(block));
            let routes = Routes::AUTOMATIC
                .with_m4rm(shape)
                .with_skinny_output(SkinnyOutput::Baseline);
            assert_eq!(
                gf2_core::reference::m4rm_multiply_serial(routes, a, b),
                *expected,
                "{} × {} × {} with {shape:?}",
                a.rows(),
                a.cols(),
                b.cols()
            );
        }
    }

    let backend = CpuBackend::new();
    let check_routes = |workers| {
        for (a, b, expected) in &cases {
            let (m, k, n) = (a.rows(), a.cols(), b.cols());
            assert_eq!(multiply(a, b), *expected, "serial {m} × {k} × {n}");
            assert_eq!(
                backend.matmul(a, b),
                *expected,
                "automatic {m} × {k} × {n} with {workers} workers"
            );
            #[cfg(feature = "parallel")]
            assert_eq!(
                gf2_core::reference::m4rm_multiply_parallel(
                    gf2_core::reference::Routes::AUTOMATIC,
                    a,
                    b
                ),
                *expected,
                "forced rayon {m} × {k} × {n} with {workers} workers"
            );
        }
    };

    #[cfg(feature = "parallel")]
    for workers in [1, 2, 4] {
        gf2_core::compute::field::run_in_dedicated_parallel_pool(
            NonZeroUsize::new(workers),
            || check_routes(workers),
        );
    }
    #[cfg(not(feature = "parallel"))]
    check_routes(1);
}

#[test]
fn product_ignores_padding_in_a_partial_group() {
    let mut lhs = BitMatrix::zeros(2, 65);
    let mut rhs = BitMatrix::zeros(65, 257);
    lhs.row_words_mut(0)[1] = 2;
    lhs.set(1, 64, true);
    for r in 0..64 {
        rhs.set(r, 0, true);
    }
    rhs.set(64, 256, true);
    rhs.row_words_mut(64)[4] = u64::MAX;
    let mut expected = BitMatrix::zeros(2, 257);
    expected.set(1, 256, true);
    assert_eq!(&lhs * &rhs, expected);
}

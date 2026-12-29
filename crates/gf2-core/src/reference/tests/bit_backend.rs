//! Kernels that forced bit backends bind, with the ordinary results.

use super::*;
use crate::gf2m::{take_small_degree_gemm_route, SmallDegreeGemmRoute};
use crate::kernels::ops::{SCALAR_BINDINGS, SIMD_BINDINGS};

const LENGTHS: [usize; 9] = [0, 1, 3, 4, 5, 8, 63, 64, 65];

fn routes(backend: BitBackend) -> Routes {
    Routes::AUTOMATIC.with_bit_backend(backend)
}

/// The result of `run` and its scalar and SIMD bindings.
fn bindings<T>(run: impl FnOnce() -> T) -> (T, [usize; 2]) {
    SCALAR_BINDINGS.set(0);
    SIMD_BINDINGS.set(0);
    let result = run();
    (result, [SCALAR_BINDINGS.get(), SIMD_BINDINGS.get()])
}

fn detected() -> bool {
    cfg!(feature = "simd") && gf2_kernels_simd::detect().is_some()
}

/// Each forced backend reaches every binding of `run` and keeps its result.
pub(super) fn check<T: std::fmt::Debug + PartialEq>(
    expected: &T,
    case: &str,
    run: impl Fn(Routes) -> T,
) {
    // The order returns to each backend after the other.
    for backend in [
        BitBackend::Scalar,
        BitBackend::SimdFrom(0),
        BitBackend::Scalar,
        BitBackend::SimdFrom(usize::MAX),
        BitBackend::SimdFrom(0),
    ] {
        let (result, [scalar, simd]) = bindings(|| run(routes(backend)));
        assert_eq!(&result, expected, "{case} {backend:?}");
        let vector = backend == BitBackend::SimdFrom(0) && detected();
        let (taken, other) = if vector {
            (simd, scalar)
        } else {
            (scalar, simd)
        };
        assert!(
            taken > 0 && other == 0,
            "{case} {backend:?} scalar={scalar} simd={simd}"
        );
    }
    assert_eq!(&run(Routes::AUTOMATIC), expected, "{case}");
}

fn check_word_operations() {
    for words in LENGTHS {
        let lhs: Vec<u64> = (1..=words as u64)
            .map(|i| i.wrapping_mul(0x9e37_79b9_7f4a_7c15))
            .collect();
        let rhs: Vec<u64> = lhs.iter().map(|word| word.rotate_left(23)).collect();
        let case = format!("{words} words");
        let sum: Vec<u64> = lhs.iter().zip(&rhs).map(|(a, b)| a ^ b).collect();
        check(&sum, &case, |routes| {
            let mut out = lhs.clone();
            xor_inplace(routes, &mut out, &rhs);
            out
        });
        check(&sum, &case, |routes| {
            let mut out = vec![0; words];
            xor_sources(routes, &mut out, &[&lhs, &rhs]);
            out
        });
        let count = |words: &[u64]| words.iter().map(|w| u64::from(w.count_ones())).sum::<u64>();
        check(&count(&lhs), &case, |routes| popcount(routes, &lhs));
        let both: Vec<u64> = lhs.iter().zip(&rhs).map(|(a, b)| a & b).collect();
        check(&count(&both), &case, |routes| {
            and_popcount(routes, &lhs, &rhs)
        });
    }
}

#[test]
fn word_operations_bind_the_forced_backend() {
    check_word_operations();
}

#[test]
fn a_forced_threshold_splits_the_widths() {
    for words in LENGTHS {
        for threshold in LENGTHS {
            let route = routes(BitBackend::SimdFrom(threshold));
            let (_, [scalar, simd]) = bindings(|| popcount(route, &vec![1; words]));
            let expected = usize::from(detected() && words >= threshold);
            assert_eq!(
                [scalar, simd],
                [1 - expected, expected],
                "{words} from {threshold}"
            );
        }
    }
}

/// Two and several words per row, one and several tables per stripe, and a
/// shuffled preference, whose table keys take the indexed kernel.
#[test]
fn eliminations_bind_the_forced_backend() {
    for (rows, cols) in [(9, 65), (65, 65), (65, 130), (130, 577)] {
        let mut a = BitMatrix::random_seeded(rows, cols, 41);
        let copy = a.row_words(0).to_vec();
        a.row_words_mut(rows - 1).copy_from_slice(&copy);
        let shuffled: Vec<_> = (0..cols).step_by(2).chain((1..cols).step_by(2)).collect();
        for schedule in [TableSchedule::new(3, 0), TableSchedule::new(3, usize::MAX)] {
            let case = format!("{rows}x{cols} {schedule:?}");
            for order in [PivotOrder::LeftToRight, PivotOrder::RightToLeft] {
                check(&a.rref_with_schedule(order, schedule), &case, |routes| {
                    routes.on(&a).rref_with_schedule(order, schedule)
                });
            }
            let ordered = rref::ordered_column_elimination_with_schedule(&a, &shuffled, schedule);
            check(&ordered, &case, |routes| {
                routes
                    .on(&a)
                    .ordered_column_elimination_with_schedule(&shuffled, schedule)
            });
            check(
                &a.clone().ple_with_schedule(schedule).into_factors(),
                &case,
                |routes| routes.on(&a).ple_with_schedule(schedule).into_factors(),
            );
        }
    }
}

#[test]
fn inverses_and_solves_bind_the_forced_backend() {
    for n in [63, 64, 65, 130] {
        let a = (0..)
            .map(|seed| BitMatrix::random_seeded(n, n, seed))
            .find(|a| a.rank() == n)
            .unwrap();
        let case = format!("order {n}");
        let inverse = a.inv();
        check(&inverse, &case, |routes| routes.on(&a).inv());
        let schedule = TableSchedule::new(3, 0);
        check(&inverse, &case, |routes| {
            routes.on(&a).inv_with_schedule(schedule)
        });
        let factors = a.clone().ple();
        if n > 64 {
            check(&inverse, &case, |routes| routes.on(&factors).inv());
        }
        let b = BitMatrix::random_seeded(n, 65, 43);
        check(&factors.solve_batch(&b), &case, |routes| {
            routes.on(&factors).solve_batch(&b)
        });
    }
}

#[test]
fn sparse_products_bind_the_forced_backend() {
    for cols in [1, 63, 64, 65, 577] {
        let a = SpBitMatrix::from_dense(&BitMatrix::random_seeded(9, 65, 47));
        let b = BitMatrix::random_seeded(65, cols, 53);
        check(&a.matmat(&b), &format!("{cols} columns"), |routes| {
            routes.on(&a).matmat(&b)
        });
    }
}

/// One and several inner columns, ragged groups and the products of the
/// Krylov basis.
#[test]
fn products_bind_the_forced_backend() {
    for (m, k, n) in [(9, 1, 65), (9, 65, 130), (65, 131, 577)] {
        let a = BitMatrix::random_seeded(m, k, 59);
        let b = BitMatrix::random_seeded(k, n, 61);
        check(&(&a * &b), &format!("{m}x{k}x{n}"), |routes| {
            routes.on(&a) * &b
        });
    }
    let a = BitMatrix::random_seeded(130, 130, 67);
    check(&a.charpoly(), "charpoly", |routes| routes.on(&a).charpoly());
    check(&a.minpoly(), "minpoly", |routes| routes.on(&a).minpoly());
}

fn check_field_product<F: FiniteField>(
    routes: Routes,
    shape: (usize, usize, usize),
    case: &str,
    expected_route: Option<SmallDegreeGemmRoute>,
    element: impl Fn(u64) -> F + Sync,
) {
    let (m, k, n) = shape;
    let matrix = |rows: usize, cols: usize, factor: u64| {
        let data = (0..(rows * cols) as u64).map(|i| element(i * factor % 251));
        FieldMatrix::from_row_major(rows, cols, data.collect())
    };
    let (a, b) = (matrix(m, k, 7), matrix(k, n, 11));
    check(&ordinary(&a, &b), case, |forced| {
        take_small_degree_gemm_route();
        let product = gemm(routes.with_bit_backend(forced.bit_backend), &a, &b);
        if let Some(expected) = expected_route {
            assert_eq!(take_small_degree_gemm_route(), Some(expected), "{case}");
        }
        product
    });
}

/// Sliced products over their coefficient planes, and the packed tables of
/// small binary fields: shared rows, grouped squares and residue products.
fn check_field_products() {
    use crate::gf2m::{Gf2mByte, Gf2mWide, Poly11b};
    let sliced = Routes::AUTOMATIC
        .with_sliced_product(SlicedProduct::FromOrder(NonZeroUsize::new(64).unwrap()));
    check_field_product(sliced, (65, 64, 130), "degree 16", None, |x| {
        Gf2mWide::<1, crate::gf2m::DvbT2Degree16>::from_u64(x * 257)
    });
    check_field_product(sliced, (64, 64, 64), "degree 8", None, |x| {
        crate::gf2m::Gf256::<Poly11b>::new(x as u8)
    });
    let quartic = |x: u64| Gf2mByte::<bit_products::Quartic>::new((x % 16) as u8);
    check_field_product(
        Routes::AUTOMATIC,
        (65, 9, 9),
        "degree 4",
        Some(SmallDegreeGemmRoute::NewtonJohn),
        quartic,
    );
    // Two resident squares select the row plan, which can decline this width
    // without binding a bit kernel. Budget one square to exercise grouped tables.
    let n = 1024;
    let budget = SkinnyBytes::AtMost(NonZeroUsize::new(n * n).unwrap());
    check_field_product(
        Routes::AUTOMATIC.with_skinny_bytes(budget),
        (n, n, n),
        "square",
        Some(SmallDegreeGemmRoute::Grouped { coefficients: 2 }),
        quartic,
    );
}

#[test]
fn field_products_bind_the_forced_backend() {
    bit_products::on_pool(1, check_field_products);
}

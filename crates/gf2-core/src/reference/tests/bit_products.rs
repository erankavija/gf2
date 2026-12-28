//! Geometry and slicing that forced bit products take, with the ordinary results.

use super::*;
use crate::alg::m4rm::{
    m4rm_effective_schedule_observation, m4rm_row_strips_observation,
    reset_m4rm_effective_schedule_observation, M4rmEffectiveScheduleObservation as Observed,
};
use crate::gf2m::{
    take_last_gf256_gemm_route, DvbT2Degree16, Gf256, Gf256GemmRoute, Gf2mField, Gf2mWide, Poly11b,
};
use crate::rng::Lcg;

pub(super) struct Quartic;

impl crate::gf2m::Gf2mWideConfig<1> for Quartic {
    const M: usize = 4;
    const MODULUS: [u64; 1] = [3];
}

/// `run` on the calling thread, or in a pool of `workers`.
pub(super) fn on_pool<T: Send>(workers: usize, run: impl FnOnce() -> T + Send) -> T {
    #[cfg(feature = "parallel")]
    return crate::compute::field::run_in_dedicated_parallel_pool(NonZeroUsize::new(workers), run);
    #[cfg(not(feature = "parallel"))]
    {
        let _ = workers;
        run()
    }
}

/// The result of `run` and its last bit product on a single worker.
pub(super) fn observed<T: Send>(run: impl FnOnce() -> T + Send) -> (T, Observed) {
    on_pool(1, || {
        reset_m4rm_effective_schedule_observation();
        let result = run();
        (result, m4rm_effective_schedule_observation())
    })
}

pub(super) fn exactly(extent: usize) -> Extent {
    Extent::Exactly(NonZeroUsize::new(extent).unwrap())
}

/// Every extent alone, then full, partial and single-table groups with ragged
/// final blocks.
fn shapes() -> [M4rmShape; 7] {
    let shape = |width, count, rows| {
        M4rmShape::AUTOMATIC
            .with_table_width(exactly(width))
            .with_table_count(exactly(count))
            .with_row_block(exactly(rows))
    };
    [
        M4rmShape::AUTOMATIC.with_table_width(exactly(3)),
        M4rmShape::AUTOMATIC.with_table_count(exactly(2)),
        M4rmShape::AUTOMATIC.with_row_block(exactly(7)),
        shape(1, 8, 1),
        shape(5, 3, 11),
        shape(8, 8, usize::MAX),
        shape(7, 1, 64),
    ]
}

fn check_bit_products() {
    for (m, k, n) in [(1, 65, 64), (9, 1, 65), (63, 64, 65), (65, 131, 257)] {
        let a = BitMatrix::random_seeded(m, k, 61);
        let b = BitMatrix::random_seeded(k, n, 67);
        let expected = a.mul_row_xor_for_test(&b);
        for shape in shapes() {
            let routes = Routes::AUTOMATIC.with_m4rm(shape);
            let case = format!("{m}x{k}x{n} {shape:?}");
            let route = m4rm_schedule(routes, k, n);
            let width = shape.table_width.value().map(|w| w.min(k));
            assert_eq!(width.unwrap_or(route.table_width()), route.table_width());
            let count = shape
                .table_count
                .value()
                .map(|c| c.min(k.div_ceil(route.table_width())));
            assert_eq!(count.unwrap_or(route.table_count()), route.table_count());
            assert_eq!(
                shape.row_block.value().unwrap_or(route.row_block()),
                route.row_block()
            );
            let (product, schedule) = observed(|| routes.on(&a) * &b);
            assert_eq!(product, expected, "{case}");
            assert_eq!(schedule, Observed::Completed(route), "{case}");
            for workers in [2, 4] {
                assert_eq!(on_pool(workers, || routes.on(&a) * &b), expected, "{case}");
            }
        }
        assert_eq!(Routes::AUTOMATIC.on(&a) * &b, expected);
    }
}

#[test]
fn products_take_the_forced_table_geometry() {
    check_bit_products();
}

#[test]
fn products_take_the_forced_row_strips() {
    let shape = M4rmShape::AUTOMATIC
        .with_table_width(exactly(1))
        .with_table_count(exactly(1));
    let routes = Routes::AUTOMATIC.with_m4rm(shape);
    on_pool(4, || {
        // The intermediate minimum needs 16 rows in each strip. A second
        // minimum needs 22, so a taller 22-row strip cannot admit three
        // strips when the shortest has only 21 rows.
        for (m, k, n, at_16_rows) in [
            (0, 0, 0, 0),
            (0, 65, 65, 0),
            (65, 0, 65, 0),
            (65, 65, 0, 0),
            (1, 1, 1, 1),
            (63, 63, 63, 3),
            (64, 64, 65, 4),
            (65, 65, 65, 4),
            (63, 1, 65, 3),
            (65, 1, 1, 4),
            (63, 65, 1, 3),
        ] {
            let a = BitMatrix::random_seeded(m, k, 61);
            let b = BitMatrix::random_seeded(k, n, 67);
            let expected = a.mul_row_xor_for_test(&b);
            let passes = if k == 1 { 1 } else { 2 * k };
            let bytes_per_row = (passes * n.div_ceil(64) * size_of::<u64>()).max(1);
            for (minimum, strips) in [
                (1, m.min(4)),
                (16 * bytes_per_row, at_16_rows),
                (22 * bytes_per_row, (m / 22).max(1)),
                (usize::MAX, 1),
            ] {
                let choice = M4rmSplit::AtLeastWorkerBytes(NonZeroUsize::new(minimum).unwrap());
                reset_m4rm_effective_schedule_observation();
                let product = routes.with_m4rm_split(choice).on(&a) * &b;
                let case = format!("{m}x{k}x{n}, {choice:?}");
                assert_eq!(product, expected, "{case}");
                let nonempty = m != 0 && k != 0 && n != 0;
                let strips = if cfg!(feature = "parallel") {
                    strips
                } else {
                    1
                };
                assert_eq!(
                    m4rm_row_strips_observation(),
                    nonempty.then_some(strips),
                    "{case}"
                );
            }
        }
    });
}

#[test]
fn skinny_parity_precedes_the_forced_row_split() {
    let routes =
        Routes::AUTOMATIC.with_m4rm_split(M4rmSplit::AtLeastWorkerBytes(NonZeroUsize::MIN));
    on_pool(4, || {
        for (order, cols) in [(64, 64), (65, 1)] {
            let a = BitMatrix::random_seeded(order, order, 61);
            let b = BitMatrix::random_seeded(order, cols, 67);
            let expected = a.mul_row_xor_for_test(&b);
            reset_m4rm_effective_schedule_observation();
            assert_eq!(routes.on(&a) * &b, expected);
            assert_eq!(m4rm_effective_schedule_observation(), Observed::Parity);
            assert_eq!(m4rm_row_strips_observation(), Some(1));
        }
    });
}

#[test]
fn automatic_row_strips_match_with_conservative_profile() {
    let observe = |installed| -> [Option<usize>; 3] {
        tuning_campaign_support::transport::run_libtest_child(
            module_path!(),
            "automatic_row_strips_child",
            &installed,
            &[],
        )
        .unwrap()
    };
    assert_eq!(observe(false), observe(true));
}

#[test]
fn automatic_row_strips_child() {
    use tuning_campaign_support::transport;
    let Some(install) = transport::child_case::<bool>().unwrap() else {
        return;
    };
    if install {
        tuning::install(support::prepared_core(CoreTuning::CONSERVATIVE)).unwrap();
    }
    let strips = on_pool(4, || {
        [(65, 1, 65), (65, 65, 65), (4096, 8, 128)].map(|(m, k, n)| {
            let a = BitMatrix::random_seeded(m, k, 61);
            let b = BitMatrix::random_seeded(k, n, 67);
            let expected = a.mul_row_xor_for_test(&b);
            reset_m4rm_effective_schedule_observation();
            assert_eq!(&a * &b, expected);
            let ordinary = m4rm_row_strips_observation();
            assert!(ordinary.is_some());
            reset_m4rm_effective_schedule_observation();
            assert_eq!(Routes::AUTOMATIC.on(&a) * &b, expected);
            assert_eq!(m4rm_row_strips_observation(), ordinary);
            ordinary
        })
    });
    transport::write_result_line(std::io::stdout(), &strips).unwrap();
}

#[test]
fn row_xor_binds_the_forced_backend() {
    for k in [0, 1, 63, 64, 65] {
        let a = BitMatrix::random_seeded(9, k, 61);
        let b = BitMatrix::random_seeded(k, 257, 67);
        let expected = m4rm::multiply(&a, &b);
        if k == 0 {
            assert_eq!(mul_row_xor(Routes::AUTOMATIC, &a, &b), expected);
        } else {
            super::bit_backend::check(&expected, &format!("inner {k}"), |routes| {
                mul_row_xor(routes, &a, &b)
            });
        }
    }
}

#[cfg(feature = "parallel")]
#[test]
fn parallel_m4rm_binds_the_forced_backend_and_schedule() {
    let a = BitMatrix::random_seeded(9, 65, 61);
    let b = BitMatrix::random_seeded(65, 257, 67);
    let expected = a.mul_row_xor_for_test(&b);
    for workers in [1, 2] {
        on_pool(workers, || {
            super::bit_backend::check(&expected, &format!("{workers} workers"), |forced| {
                let routes = forced.with_m4rm(shapes()[4]);
                reset_m4rm_effective_schedule_observation();
                let product = m4rm_multiply_parallel(routes, &a, &b);
                assert_eq!(
                    m4rm_effective_schedule_observation(),
                    Observed::Completed(m4rm_schedule(routes, a.cols(), b.cols()))
                );
                assert_eq!(m4rm::m4rm_row_strips_observation(), Some(workers));
                product
            });
        });
    }
}

#[test]
fn custom_karatsuba_binds_the_forced_backend() {
    const N: usize = 64;
    let field = Gf2mField::gf256();
    let mut rng = Lcg::new(73);
    let mut bytes = || (0..N * N).map(|_| rng.next_u64() as u8).collect::<Vec<_>>();
    let (a, b) = (bytes(), bytes());
    let mut expected = vec![0; N * N];
    field.gf256_gemm(N, N, N, &a, &b, &mut expected);
    super::bit_backend::check(&expected, "custom serial leaf", |routes| {
        let mut out = vec![0xff; N * N];
        let mut phases = 0;
        gf256_karatsuba::<false>(
            routes,
            [&a, &b],
            N,
            field.modulus_tail() as u8,
            &mut out,
            |left, right| m4rm_multiply_serial(routes, left, right),
            || phases += 1,
        );
        assert_eq!(phases, 4);
        out
    });
}

/// One-row blocks build every table for each row, which no strip can cover.
#[cfg(feature = "parallel")]
#[test]
fn a_forced_row_block_changes_the_row_strips() {
    use crate::alg::m4rm::tests::count_strips;
    let a = BitMatrix::random_seeded(2048, 256, 1);
    let b = BitMatrix::random_seeded(256, 256, 2);
    let strips = |routes: Routes| count_strips(2, || drop(routes.on(&a) * &b));
    assert!(strips(Routes::AUTOMATIC) > 1);
    let shape = M4rmShape::AUTOMATIC
        .with_table_width(exactly(8))
        .with_row_block(exactly(1));
    assert_eq!(strips(Routes::AUTOMATIC.with_m4rm(shape)), 0);
}

#[test]
fn binary_invariants_take_the_forced_table_geometry() {
    let n = 128;
    let identity = BitMatrix::identity(n);
    let random = BitMatrix::random_seeded(65, 65, 71);
    for shape in shapes() {
        let routes = Routes::AUTOMATIC.with_m4rm(shape);
        let expected = Observed::Completed(m4rm_schedule(routes, n, n));
        let (p, schedule) = observed(|| routes.on(&identity).charpoly());
        assert_eq!((p, schedule), (identity.charpoly(), expected), "{shape:?}");
        let (p, schedule) = observed(|| routes.on(&identity).minpoly());
        assert_eq!((p, schedule), (identity.minpoly(), expected), "{shape:?}");
        assert_eq!(routes.on(&random).charpoly(), random.charpoly());
        assert_eq!(routes.on(&random).minpoly(), random.minpoly());
    }
}

fn from_order(n: usize) -> Routes {
    Routes::AUTOMATIC.with_sliced_product(SlicedProduct::FromOrder(NonZeroUsize::new(n).unwrap()))
}

const BASELINE: Routes = Routes::AUTOMATIC.with_sliced_product(SlicedProduct::Baseline);

pub(super) fn random<F: FiniteField>(
    rows: usize,
    cols: usize,
    seed: u64,
    element: impl Fn(u64) -> F,
) -> FieldMatrix<F> {
    let mut rng = Lcg::new(seed);
    let data = (0..rows * cols).map(|_| element(rng.next_u64()));
    FieldMatrix::from_row_major(rows, cols, data.collect())
}

/// Bit products run exactly when a product of the smallest dimension `side`
/// is sliced, and take the geometry chosen with it.
fn check_sliced<F: FiniteField>(element: impl Fn(u64) -> F) {
    for (m, k, n) in [(5, 7, 65), (63, 64, 65), (65, 65, 66)] {
        let a = random(m, k, 73, &element);
        let b = random(k, n, 79, &element);
        let (expected, _) = observed(|| gemm(BASELINE, &a, &b));
        let side = m.min(k).min(n);
        let shape = shapes()[4];
        for (routes, sliced) in [
            (BASELINE, false),
            (from_order(side), true),
            (from_order(side + 1), false),
        ] {
            let routes = routes.with_m4rm(shape);
            let (product, schedule) = observed(|| gemm(routes, &a, &b));
            assert_eq!(product, expected, "{m}x{k}x{n} {routes:?}");
            let taken = if sliced {
                Observed::Completed(m4rm_schedule(routes, k, n))
            } else {
                Observed::None
            };
            assert_eq!(schedule, taken, "{m}x{k}x{n} {routes:?}");
            assert_eq!(on_pool(4, || gemm(routes, &a, &b)), expected);
        }
        assert_eq!(gemm(Routes::AUTOMATIC, &a, &b), expected);
    }
}

fn check_sliced_bytes() {
    type Byte = Gf256<Poly11b>;
    let element = |x: u64| Byte::from_byte_vec(vec![x as u8])[0];
    for (m, k, n) in [(63, 63, 63), (64, 64, 64), (64, 64, 65), (128, 128, 128)] {
        let a = random(m, k, 83, element);
        let b = random(k, n, 89, element);
        let expected = gemm(BASELINE, &a, &b);
        let eligible = m == n && k == n && n % 64 == 0;
        for (routes, sliced) in [
            (BASELINE, false),
            (from_order(n), eligible),
            (from_order(n + 1), false),
        ] {
            // Two and six workers split products that ordinary dispatch
            // finds too small to share.
            for workers in [1, 2, 6] {
                let (product, route) = on_pool(workers, || {
                    take_last_gf256_gemm_route();
                    (gemm(routes, &a, &b), take_last_gf256_gemm_route())
                });
                assert_eq!(product, expected, "{m}x{k}x{n} {routes:?}");
                assert_eq!(
                    route == Some(Gf256GemmRoute::Karatsuba),
                    sliced,
                    "{m}x{k}x{n} {routes:?} {workers} workers"
                );
            }
        }
    }
}

#[test]
fn binary_field_products_take_the_forced_slicing() {
    check_sliced(|x| Gf2mWide::<1, DvbT2Degree16>::from_u64(x & 0xffff));
    let field = Gf2mField::gf65536();
    check_sliced(|x| field.element(x & 0xffff));
    check_sliced_bytes();
}

#[test]
fn gray_tables_bind_the_forced_backend() {
    for cols in [0, 1, 63, 64, 65, 257] {
        let b = BitMatrix::random_seeded(4, cols, 73);
        // The last of the four selected rows is absent.
        let mut expected = vec![u64::MAX; 16 * b.stride_words()];
        m4rm::build_gray_table_flat(&b, 1, 4, &mut expected);
        let build = |routes| {
            let mut table = vec![u64::MAX; expected.len()];
            build_gray_table_flat(routes, &b, 1, 4, &mut table);
            table
        };
        if cols == 0 {
            assert_eq!(
                build(Routes::AUTOMATIC.with_bit_backend(BitBackend::Scalar)),
                expected
            );
        } else {
            super::bit_backend::check(&expected, &format!("{cols} columns"), build);
        }
    }
}

#[test]
fn strassen_binds_the_forced_backend_and_leaf_schedule() {
    let shape = M4rmShape::AUTOMATIC
        .with_table_width(exactly(3))
        .with_table_count(exactly(2))
        .with_row_block(exactly(7));
    // Two levels of aligned quadrant XORs and a ragged leaf.
    for n in [256, 260] {
        let a = BitMatrix::random_seeded(n, n, 79);
        let b = BitMatrix::random_seeded(n, n, 83);
        let expected = a.mul_row_xor_for_test(&b);
        assert_eq!(a.strassen_mul_for_test(&b, 1, 2), expected);
        let routes = Routes::AUTOMATIC
            .with_m4rm(shape)
            .with_skinny_output(SkinnyOutput::Baseline);
        let leaf = m4rm_schedule(routes, n / 4, n / 4);
        super::bit_backend::check(&expected, &format!("order {n}"), |forced| {
            reset_m4rm_effective_schedule_observation();
            let product = strassen_mul(routes.with_bit_backend(forced.bit_backend), &a, &b, 1, 2);
            assert_eq!(
                m4rm_effective_schedule_observation(),
                Observed::Completed(leaf)
            );
            product
        });
        if n == 256 {
            let parity = routes.with_skinny_output(SkinnyOutput::Force {
                tile_cols: Extent::Automatic,
                slab_bytes: Extent::Automatic,
            });
            assert_eq!(
                observed(|| strassen_mul(parity, &a, &b, 1, 2)),
                (expected, Observed::Parity)
            );
        }
    }
}

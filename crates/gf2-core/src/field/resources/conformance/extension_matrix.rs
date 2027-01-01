//! Tables that matrices over extension fields derive, under the shared
//! resource-policy contract: the logarithms and packings of a sparse matrix
//! and the workspace of a dense elimination.

use super::extension::{
    code, element, runtime, Carrier, Quotient, RuntimeBinary, RuntimeNested, RuntimeQuotient,
};
use super::operations::observe;
use super::{
    release_thread_scratch, take_table_observations, Ordinary, Prepare, Prohibit, ResourceMarker,
    ResourcePolicy, TableCounts, TableKind, TableObservations,
};
use crate::core_tuning as support;
use crate::field::matrix::{gemm, gemm_into_view, gemm_with_panel_threshold, FieldMatrix};
use crate::field::panel_gemm::PanelThreshold;
use crate::field::ple::EliminationWorkspace;
use crate::field::sparse_matrix::log_products::column_block;
use crate::field::sparse_matrix::{SpFieldMatrix, SparseProductPacking, SPARSE_CARRIER};
use crate::field::{
    ConstField, FieldVec, FiniteField, FlatPresentation, FlatShape, PresentationCoordinates,
};
use crate::gf2m::Gf2mElement;
use crate::gfp::Fp;
use crate::gfpn::quotient::{HANDLE_COMPARISONS, POLICY_READS};
use crate::gfpn::{
    ConstQuotient, ConstQuotientConfig, CubicExt, ExtConfig, QuadraticExt, QuotientElement,
};
use crate::reference::{self, Routes, RowStrips, SparseProduct, TowerPresentation};
use crate::tuning;
use rayon::{prelude::*, ThreadPool, ThreadPoolBuilder};
use std::any::type_name;
use std::marker::PhantomData;
use TableKind::{
    Convolution, DecodedPowers, MatrixLogs, PackedPowers, TowerConvolution, UpdateLogs,
};

fn workers(count: usize) -> ThreadPool {
    ThreadPoolBuilder::new().num_threads(count).build().unwrap()
}

fn digits<F: FiniteField>(values: &[F]) -> Vec<u64> {
    let mut out = Vec::new();
    for value in values {
        let codec = value.presentation_coordinates().unwrap();
        let start = out.len();
        out.resize(start + codec.degree(), 0);
        codec.encode(value, &mut out[start..]).unwrap();
    }
    out
}

/// Four entries per row, which repay a table of a small field.
pub(super) fn sparse<F: FiniteField>(one: &F, n: usize) -> SpFieldMatrix<F> {
    let entry = |k: usize| element(one, (37 * k as u64 + 11) % 26 + 1);
    let triplets = (0..4 * n).map(|k| (k / 4, (k / 4 + 5 * k) % n, entry(k)));
    SpFieldMatrix::from_coo(n, n, triplets.collect::<Vec<_>>())
}

pub(super) fn block<F: FiniteField>(one: &F, n: usize, width: usize) -> FieldMatrix<F> {
    let entries: Vec<_> = (0..n * width)
        .map(|i| element(one, (7 * i as u64 + 3) % 27))
        .collect();
    FieldMatrix::from_row_major(n, width, entries.into())
}

/// x⁸ + x + 3 over GF(7), above the orders with packed powers.
struct Octic<M>(PhantomData<M>);
impl<M: ResourceMarker> ConstQuotientConfig<8> for Octic<M> {
    type BaseField = Fp<7, M>;
    const MODULUS: [Fp<7, M>; 8] = {
        let mut coefficients = [Fp::new(0); 8];
        coefficients[0] = Fp::new(3);
        coefficients[1] = Fp::new(1);
        coefficients
    };
}

/// Forward products through the packing `kind`, which the matrix retains
/// from its first use or its preparation and which Prohibit excludes.
fn forward<F: FiniteField + Send + Sync>(one: &F, kind: TableKind) -> Vec<u64> {
    const N: usize = 27;
    let admitted = usize::from(one.resource_policy() != ResourcePolicy::Prohibit);
    let pool = workers(2);
    let b = block(one, N, 3);
    let x: FieldVec<F> = (0..N).map(|i| b.get(i, 0)).collect();
    let products = |a: &SpFieldMatrix<F>| {
        let mut out = digits(a.matvec(&x).as_slice());
        out.extend(digits(a.matmat(&b).as_data_slice()));
        out
    };
    let expect = |counts: TableObservations, build, local| {
        let expected = TableCounts {
            build: admitted * build,
            local: admitted * local,
            // The matrix's cell for derived tables and the packing's own.
            lock: admitted * 2 * build,
            ..Default::default()
        };
        assert_eq!(counts[kind], expected, "{:?}", one.resource_policy());
        // The logarithms retain the table of a runtime field with one clone.
        let retained = kind == MatrixLogs && F::zero_hint().is_none();
        let clones = usize::from(retained) * expected.build;
        assert_eq!(counts[PackedPowers].clones, clones);
        if admitted == 0 {
            assert_eq!(counts, TableObservations::default());
        }
    };
    let elsewhere = |a: &SpFieldMatrix<F>| {
        std::thread::scope(|scope| {
            let run = || (products(a), take_table_observations());
            scope.spawn(run).join().unwrap()
        })
    };

    let a = sparse(one, N);
    let (expected, counts) = observe(&pool, || products(&a));
    expect(counts, 1, 1);
    let (actual, counts) = elsewhere(&a);
    assert_eq!(actual, expected);
    expect(counts, 0, 2);
    // The matrix holds what it derived, so the field's table is not requested.
    assert_eq!(counts[PackedPowers], TableCounts::default());

    let mut prepared = sparse(one, N);
    take_table_observations();
    prepared.prepare_resources();
    expect(take_table_observations(), 1, 0);
    let (actual, counts) = elsewhere(&prepared);
    assert_eq!(actual, expected);
    expect(counts, 0, 2);
    let native = SparseProductPacking::Native;
    for matrix in [&a, &prepared] {
        assert_eq!(matrix.product_packing().0 == native, admitted == 0);
    }
    expected
}

fn forward_policies<C: Carrier>()
where
    C::Element<Prohibit>: Send + Sync,
    C::Element<Ordinary>: Send + Sync,
    C::Element<Prepare>: Send + Sync,
{
    let prohibit = C::one::<Prohibit>();
    let expected = forward(&prohibit, MatrixLogs);
    assert_eq!(forward(&C::one::<Ordinary>(), MatrixLogs), expected);
    assert_eq!(forward(&C::one::<Prepare>(), MatrixLogs), expected);
    assert_eq!(forward(&prohibit, MatrixLogs), expected);
}

fn convolution_policies() {
    fn run<M: ResourceMarker>() -> Vec<u64> {
        forward(&ConstQuotient::<8, Octic<M>>::one(), Convolution)
    }
    let expected = run::<Prohibit>();
    assert_eq!(run::<Ordinary>(), expected);
    assert_eq!(run::<Prepare>(), expected);
    assert_eq!(run::<Prohibit>(), expected);
}

#[test]
fn first_products_match_serial_across_pool_widths() {
    use tuning_campaign_support::transport;

    // Outside callers use the process-wide pool.
    let Some(width) = transport::child_case::<usize>().unwrap() else {
        for width in [1usize, 2, 4, 6, 12] {
            transport::run_libtest_child::<_, ()>(
                module_path!(),
                "first_products_match_serial_across_pool_widths",
                &width,
                &[("RAYON_NUM_THREADS", width.to_string())],
            )
            .unwrap();
        }
        return;
    };
    assert_eq!(rayon::current_num_threads(), width);
    assert!(rayon::current_thread_index().is_none());
    let check = || {
        fn products<M: ResourceMarker>(strips: RowStrips) -> Vec<u64> {
            let one = Quotient::one::<M>();
            let routes = Routes::AUTOMATIC.with_row_strips(strips);
            let b = block(&one, 96, 3);
            let x: FieldVec<_> = (0..96).map(|i| b.get(i, 0)).collect();
            let mut out = Vec::new();
            for vector in [true, false] {
                let a = sparse(&one, 96);
                for first in [true, false] {
                    use crate::field::sparse_matrix::log_products::LOG_PACK_STRIPS;
                    LOG_PACK_STRIPS.take();
                    take_table_observations();
                    let product = if vector {
                        routes.on(&a).matvec(&x)
                    } else {
                        routes.on(&a).matmat(&b).into_row_major()
                    };
                    let counts = take_table_observations();
                    let packing = LOG_PACK_STRIPS.take();
                    if M::POLICY == ResourcePolicy::Prohibit {
                        assert_eq!(packing, None);
                        assert_eq!(counts, TableObservations::default());
                        assert_eq!(a.product_packing(), (SparseProductPacking::Native, 0));
                    } else {
                        let actual = crate::field::sparse_matrix::last_row_strips().unwrap();
                        assert_eq!(packing, first.then_some(actual));
                        match strips {
                            RowStrips::Rayon => assert_eq!(actual, rayon::current_num_threads()),
                            RowStrips::Serial => assert_eq!(actual, 1),
                            RowStrips::Automatic => {}
                        }
                        assert_eq!(counts[MatrixLogs].build, usize::from(first));
                        assert_eq!(counts[MatrixLogs].local, usize::from(!first));
                        if !first {
                            assert_eq!(counts[PackedPowers], TableCounts::default());
                        }
                    }
                    out.extend(digits(product.as_slice()));
                }
            }
            out
        }
        let expected = products::<Prohibit>(RowStrips::Serial);
        assert_eq!(products::<Prohibit>(RowStrips::Rayon), expected);
        for route in [RowStrips::Serial, RowStrips::Automatic, RowStrips::Rayon] {
            assert_eq!(products::<Ordinary>(route), expected);
        }
        use crate::field::sparse_matrix::log_products::LOG_PACK_STRIPS;
        let one = Quotient::one::<Ordinary>();
        let x = block(&one, 96, 1).into_row_major();
        let mut prepared = sparse(&one, 96);
        let cold = prepared.clone();
        LOG_PACK_STRIPS.take();
        prepared.prepare_resources();
        assert_eq!(LOG_PACK_STRIPS.take(), Some(1));
        let expected = prepared.matvec_transpose(&x);
        assert_eq!(LOG_PACK_STRIPS.take(), None);
        assert_eq!(cold.matvec_transpose(&x), expected);
        assert_eq!(LOG_PACK_STRIPS.take(), Some(1));
    };
    check();
    workers(width).install(check);
    transport::write_result_line(std::io::stdout(), &()).unwrap();
}

/// The first product of a matrix packs its stored entries in the strips of
/// that product, and a later product packs nothing.
#[test]
fn convolution_entries_pack_in_the_strips_of_the_first_product() {
    use crate::field::sparse_matrix::convolution::CONVOLUTION_PACK_STRIPS;
    const N: usize = 96;
    let one = ConstQuotient::<8, Octic<Ordinary>>::one();
    let b = block(&one, N, 3);
    let x: FieldVec<_> = (0..N).map(|i| b.get(i, 0)).collect();
    let product = |routes: Routes, a: &SpFieldMatrix<_>, vector: bool| {
        if vector {
            digits(routes.on(a).matvec(&x).as_slice())
        } else {
            digits(routes.on(a).matmat(&b).into_row_major().as_slice())
        }
    };
    let serial = Routes::AUTOMATIC.with_row_strips(RowStrips::Serial);
    let expected = [true, false].map(|vector| product(serial, &sparse(&one, N), vector));
    for width in [1usize, 2, 4] {
        workers(width).install(|| {
            for (strips, packed) in [(RowStrips::Serial, 1), (RowStrips::Rayon, width)] {
                let routes = Routes::AUTOMATIC.with_row_strips(strips);
                for vector in [true, false] {
                    let a = sparse(&one, N);
                    for first in [true, false] {
                        CONVOLUTION_PACK_STRIPS.take();
                        let context = format!("{width} workers, {strips:?}, vector {vector}");
                        assert_eq!(
                            product(routes, &a, vector),
                            expected[usize::from(!vector)],
                            "{context}"
                        );
                        assert_eq!(
                            CONVOLUTION_PACK_STRIPS.take(),
                            first.then_some(packed),
                            "{context}, first {first}"
                        );
                    }
                }
            }
        });
    }
    // Preparation has no product whose strips it could share.
    let mut prepared = sparse(&one, N);
    workers(4).install(|| {
        CONVOLUTION_PACK_STRIPS.take();
        prepared.prepare_resources();
        assert_eq!(CONVOLUTION_PACK_STRIPS.take(), Some(1));
    });
    assert_eq!(product(serial, &prepared, true), expected[0]);
}

/// Cold first products on the convolution route. Every case packs a fresh
/// matrix and compares its products, its retained words and the strips that
/// packed them with those of a serial packing.
fn cold_convolution_packing<F: FiniteField + Send + Sync>(
    one: &F,
    (characteristic, degree): (u64, usize),
    routes: Routes,
) {
    use crate::field::sparse_matrix::convolution::CONVOLUTION_PACK_STRIPS;
    use crate::field::sparse_matrix::last_row_strips;
    const WIDTH: usize = 3;
    type Weights = fn(usize, usize) -> usize;
    let chunk = SpFieldMatrix::<F>::convolution_chunk(characteristic, degree).unwrap();
    let cols = chunk + 8;
    let order = characteristic.pow(degree as u32);
    let value = |k: usize| {
        let value = element(one, (k as u64 * 2_654_435_761 + 12_345) % (order - 1) + 1);
        if value.is_zero() {
            one.clone()
        } else {
            value
        }
    };
    // Rows, their weights by row and chunk, and whether any row convolves.
    let shapes: [(&str, usize, Weights, bool); 4] = [
        (
            "all fit",
            24,
            |r, chunk| [chunk, 1, 4, chunk / 2][r % 4],
            true,
        ),
        ("all exceed", 6, |r, chunk| chunk + 1 + r % 3, false),
        (
            "partly fit",
            24,
            |r, chunk| [chunk, chunk + 1, 0, 1][r % 4],
            true,
        ),
        // No pool splits one row, whatever its entries would pay.
        ("one fitting row", 1, |_, _| 4, true),
    ];
    let b: Vec<F> = (0..cols * WIDTH).map(|i| value(i + 7)).collect();
    let x: FieldVec<F> = b.iter().step_by(WIDTH).cloned().collect();
    let dense = FieldMatrix::from_row_major(cols, WIDTH, b.clone().into());
    for (name, rows, weight, convolves) in shapes {
        let mut triplets = Vec::new();
        for r in 0..rows {
            let start = triplets.len();
            let row = (0..weight(r, chunk)).map(|i| (r, (7 * r + i) % cols, value(start + i)));
            triplets.extend(row);
        }
        let mut sums = vec![one.zero_like(); rows * WIDTH];
        for (r, c, left) in &triplets {
            for lane in 0..WIDTH {
                sums[r * WIDTH + lane] += left.clone() * &b[c * WIDTH + lane];
            }
        }
        let first_lane: Vec<F> = sums.iter().step_by(WIDTH).cloned().collect();
        let expected = [digits(&first_lane), digits(&sums)];
        let cold = |strips: RowStrips, vector: bool| {
            let a = SpFieldMatrix::from_coo(rows, cols, triplets.clone());
            let routes = routes.with_row_strips(strips);
            CONVOLUTION_PACK_STRIPS.take();
            let product = if vector {
                routes.on(&a).matvec(&x)
            } else {
                routes.on(&a).matmat(&dense).into_row_major()
            };
            let words = a.convolution_words().map(<[_]>::to_vec);
            let packed = CONVOLUTION_PACK_STRIPS.take();
            (digits(product.as_slice()), words, packed, last_row_strips())
        };
        let serial = [true, false].map(|vector| cold(RowStrips::Serial, vector));
        for ((product, words, packed, _), expected) in serial.iter().zip(&expected) {
            assert_eq!(product, expected, "{name}");
            let stored = convolves.then_some(triplets.len());
            assert_eq!(words.as_ref().map(Vec::len), stored, "{name}");
            assert_eq!(*packed, convolves.then_some(1), "{name}");
        }
        for count in [1usize, 2, 4] {
            workers(count).install(|| {
                for strips in [RowStrips::Serial, RowStrips::Automatic, RowStrips::Rayon] {
                    for (vector, serial) in [true, false].into_iter().zip(&serial) {
                        let case = format!("{name}, {count} workers, {strips:?}, vector {vector}");
                        let (product, words, packed, row_strips) = cold(strips, vector);
                        assert_eq!(product, serial.0, "{case}");
                        assert_eq!(words, serial.1, "{case}");
                        let row_strips = row_strips.unwrap();
                        assert_eq!(packed, convolves.then_some(row_strips), "{case}");
                        if !convolves {
                            continue;
                        }
                        if strips == RowStrips::Serial || count == 1 || rows == 1 {
                            assert_eq!(row_strips, 1, "{case}");
                        } else if strips == RowStrips::Rayon {
                            assert!(row_strips > 1, "{case}");
                        }
                    }
                }
            });
        }
    }
}

/// Compile-time and run-time quotients of degree 8 over GF(7), and GF(31⁶)
/// as a compile-time quotient and as a tower that takes its coordinates.
#[test]
fn cold_convolution_packing_equals_serial_packing_on_every_carrier() {
    // v³ = 3 and w² = v give w⁶ = 3.
    struct Cubic;
    impl ExtConfig for Cubic {
        type BaseField = Fp<31>;
        const NON_RESIDUE: Fp<31> = Fp::new(3);
    }
    struct Tower;
    impl ExtConfig for Tower {
        type BaseField = CubicExt<Cubic>;
        const NON_RESIDUE: Self::BaseField = CubicExt::new(Fp::new(0), Fp::new(1), Fp::new(0));
        fn quadratic_flat(
            shape: FlatShape,
        ) -> Option<FlatPresentation<QuadraticExt<Self>, impl FiniteField>> {
            let generator = QuadraticExt::new(CubicExt::zero(), CubicExt::one());
            ConstQuotient::<6, Sextic>::for_tower(shape, generator)
        }
    }
    struct Sextic;
    impl ConstQuotientConfig<6> for Sextic {
        type BaseField = Fp<31>;
        const MODULUS: [Fp<31>; 6] = {
            let mut modulus = [Fp::new(0); 6];
            modulus[0] = Fp::new(28);
            modulus
        };
    }
    let routes = Routes::AUTOMATIC;
    let octic = [3, 1, 0, 0, 0, 0, 0, 0, 1].map(Fp::<7>::new).to_vec();
    cold_convolution_packing(&ConstQuotient::<8, Octic<Ordinary>>::one(), (7, 8), routes);
    cold_convolution_packing(&runtime(Fp::zero(), octic), (7, 8), routes);
    cold_convolution_packing(&ConstQuotient::<6, Sextic>::one(), (31, 6), routes);
    let flat = routes.with_tower(TowerPresentation::Flat);
    cold_convolution_packing(&QuadraticExt::<Tower>::one(), (31, 6), flat);
}

#[test]
fn racing_first_products_publish_one_packing() {
    const CALLERS: usize = 4;
    fn race<F: FiniteField>(one: F, kind: TableKind, routes: Routes) {
        let b = block(&one, 256, 1);
        let x = b.into_row_major();
        let a = sparse(&one, x.len());
        let expected = routes
            .with_row_strips(RowStrips::Serial)
            .on(&a.clone())
            .matvec(&x);
        let routes = routes.with_row_strips(RowStrips::Rayon);
        for in_pool in [false, true] {
            let matrix = a.clone();
            let start = std::sync::Barrier::new(CALLERS);
            let run = || {
                take_table_observations();
                start.wait();
                let product = routes.on(&matrix).matvec(&x);
                assert_eq!(product, expected);
                take_table_observations()[kind].build
            };
            let builds = if in_pool {
                workers(CALLERS).broadcast(|_| run())
            } else {
                std::thread::scope(|scope| {
                    let calls: Vec<_> = (0..CALLERS).map(|_| scope.spawn(run)).collect();
                    calls.into_iter().map(|call| call.join().unwrap()).collect()
                })
            };
            assert_eq!(builds.into_iter().sum::<usize>(), 1);
            assert_ne!(matrix.product_packing().0, SparseProductPacking::Native);
        }
        // With more products than workers, a worker waiting for its strips can
        // steal another first product of the same matrix.
        for _ in 0..16 {
            let matrix = a.clone();
            workers(CALLERS).install(|| {
                (0..8 * CALLERS).into_par_iter().for_each(|_| {
                    assert_eq!(routes.on(&matrix).matvec(&x), expected);
                });
            });
        }
    }
    race(
        RuntimeQuotient::one::<Ordinary>(),
        MatrixLogs,
        Routes::AUTOMATIC,
    );
    race(
        ConstQuotient::<8, Octic<Ordinary>>::one(),
        Convolution,
        Routes::AUTOMATIC,
    );
}

/// A forced table product decodes one period per call. Prohibit wins over
/// the forced route and keeps the canonical result.
fn decoded_powers() {
    fn run<M: ResourceMarker>() -> (Vec<usize>, Vec<usize>, Vec<u64>) {
        let a = sparse(&Quotient::one::<M>(), 27);
        let routes = Routes::AUTOMATIC.with_sparse_product(SparseProduct::Table);
        let product = || routes.on(&a).matmul(&a);
        let expected = product();
        for _ in 0..2 {
            take_table_observations();
            assert_eq!(product(), expected);
            let counts = take_table_observations();
            if M::POLICY == ResourcePolicy::Prohibit {
                assert_eq!(counts, TableObservations::default());
            } else {
                assert_eq!(counts[DecodedPowers].build, 1);
                assert_eq!(counts[MatrixLogs].build, 0);
            }
        }
        let (rows, cols, values) = expected.as_raw_parts();
        (rows.to_vec(), cols.to_vec(), digits(values))
    }
    let expected = run::<Ordinary>();
    assert_eq!(run::<Prepare>(), expected);
    assert_eq!(run::<Prohibit>(), expected);
}

/// Route selection reads the declared preparation of both operands and
/// nothing that earlier products left behind.
fn sparse_history<C: Carrier>() {
    // A 13 × 1 column by a 1 × 2 row visits 26 pairs, the period of GF(27).
    fn operands<F: FiniteField>(one: &F) -> [SpFieldMatrix<F>; 2] {
        let column = (0..13).map(|r| (r, 0, element(one, r as u64 + 1)));
        let row = [(0, 0, element(one, 5)), (0, 1, element(one, 7))];
        [
            SpFieldMatrix::from_coo(13, 1, column.collect::<Vec<_>>()),
            SpFieldMatrix::from_coo(1, 2, row),
        ]
    }
    fn packed<F: FiniteField>(a: &SpFieldMatrix<F>, b: &SpFieldMatrix<F>) -> bool {
        let expected = gemm(&a.to_dense(), &b.to_dense());
        take_table_observations();
        let product = a.matmul(b);
        let counts = take_table_observations()[MatrixLogs];
        assert_eq!(product.to_dense(), expected);
        counts != TableCounts::default()
    }
    let one = C::one::<Ordinary>();
    let [mut a, mut b] = operands(&one);
    assert!(!packed(&a, &b), "cold");
    let mut cold = a.clone();
    take_table_observations();
    let x = |n| vec![one.clone(); n].into();
    let _ = (a.matvec(&x(1)), b.matvec(&x(2)));
    assert_eq!(take_table_observations()[MatrixLogs].build, 2);
    assert!(!packed(&a, &b), "warm");

    let (warm_a, warm_b) = (a.clone(), b.clone());
    a.prepare_resources();
    assert!(!packed(&a, &b), "left operand prepared");
    b.prepare_resources();
    assert!(packed(&a, &b), "both operands prepared");
    assert!(packed(&a.clone(), &b.clone()), "copied marks");
    // Clones taken earlier keep their own mark beside the shared logarithms.
    assert!(!packed(&warm_a, &warm_b));
    cold.prepare_resources();
    assert!(packed(&cold, &b));
    assert!(!packed(&warm_a, &b));

    let [a, b] = operands(&C::one::<Prepare>());
    assert!(packed(&a, &b), "a Prepare field marks every matrix");
    let [mut a, mut b] = operands(&C::one::<Prohibit>());
    a.prepare_resources();
    b.prepare_resources();
    assert!(!packed(&a, &b), "Prohibit");
}

/// Coordinates of GF(7)[x]/(x⁴ − 1), where x ↦ x³ permutes the basis and
/// gives a second valid order for the same products.
fn basis_orders() {
    struct Cyclic<M>(PhantomData<M>);
    impl<M: ResourceMarker> ConstQuotientConfig<4> for Cyclic<M> {
        type BaseField = Fp<7, M>;
        const MODULUS: [Fp<7, M>; 4] = [Fp::new(6), Fp::new(0), Fp::new(0), Fp::new(0)];
    }
    const ORDERS: [[usize; 4]; 2] = [[0, 1, 2, 3], [0, 3, 2, 1]];
    fn run<M: ResourceMarker>() {
        type T<M> = ConstQuotient<4, Cyclic<M>>;
        let one = T::<M>::one();
        // Full-degree entries, so that products fold through the modulus.
        let entries = (0..2 * 27).map(|i| element(&one, (353 * i + 1000) % 2401));
        let b = FieldMatrix::from_row_major(27, 2, entries.collect::<Vec<_>>().into());
        let modulus = [6, 0, 0, 0].map(Fp::<7>::new);
        let other = [5, 0, 0, 0].map(Fp::<7>::new);
        let product = |a: &SpFieldMatrix<_>, order: &[usize; 4], modulus: &[Fp<7>; 4]| {
            take_table_observations();
            let product = a.permuted_convolution(
                b.as_data_slice(),
                2,
                (order, order),
                modulus,
                crate::reference::RowStrips::Serial,
            );
            (product, take_table_observations()[TowerConvolution])
        };
        let counts = |build, local, lock| TableCounts {
            build,
            local,
            lock,
            ..Default::default()
        };
        for [first, second] in [ORDERS, [ORDERS[1], ORDERS[0]]] {
            let a = sparse(&one, 27);
            if M::POLICY == ResourcePolicy::Prohibit {
                assert_eq!(product(&a, &first, &modulus), (None, counts(0, 0, 0)));
                continue;
            }
            let expected = gemm_with_panel_threshold(&a.to_dense(), &b, PanelThreshold::Generic);
            let expected = Some(expected.as_data_slice().to_vec().into());
            assert_eq!(
                product(&a, &first, &modulus),
                (expected.clone(), counts(1, 0, 2))
            );
            assert_eq!(
                product(&a, &first, &modulus),
                (expected.clone(), counts(0, 1, 0))
            );
            // The other basis packs for its call and leaves the retained one.
            assert_eq!(
                product(&a, &second, &modulus),
                (expected.clone(), counts(1, 0, 0))
            );
            assert_eq!(
                product(&a, &first, &modulus),
                (expected.clone(), counts(0, 1, 0))
            );
            let (fresh, built) = product(&sparse(&one, 27), &first, &other);
            assert_ne!(fresh, expected);
            assert_eq!(built, counts(1, 0, 2));
            assert_eq!(product(&a, &first, &other), (fresh, counts(1, 0, 0)));
        }
        if M::POLICY == ResourcePolicy::Prohibit {
            return;
        }
        // Racing first products each pack on their strips; one packing and
        // one build are retained.
        use crate::field::sparse_matrix::convolution::CONVOLUTION_PACK_STRIPS;
        const N: usize = 96;
        const CALLERS: usize = 4;
        let entries = (0..N as u64).map(|i| element(&one, (353 * i + 1000) % 2401));
        let x: Vec<_> = entries.collect();
        let rayon = crate::reference::RowStrips::Rayon;
        let call = |a: &SpFieldMatrix<_>| {
            a.permuted_convolution(&x, 1, (&ORDERS[0], &ORDERS[0]), &modulus, rayon)
        };
        let a = sparse(&one, N);
        workers(2).install(|| {
            CONVOLUTION_PACK_STRIPS.take();
            assert!(call(&a).is_some());
            assert_eq!(CONVOLUTION_PACK_STRIPS.take(), Some(2));
        });
        let expected = call(&a);
        let a = sparse(&one, N);
        let start = std::sync::Barrier::new(CALLERS);
        let builds = workers(CALLERS).broadcast(|_| {
            take_table_observations();
            start.wait();
            assert_eq!(call(&a), expected);
            take_table_observations()[TowerConvolution].build
        });
        assert_eq!(builds.into_iter().sum::<usize>(), 1);
    }
    run::<Prohibit>();
    run::<Ordinary>();
    run::<Prepare>();
}

/// The pivots and packed updates of an elimination read the field's table
/// whenever its policy admits it, whatever ran before on the worker.
fn elimination<C: Carrier>() {
    fn run<C: Carrier, M: ResourceMarker>(pool: &ThreadPool) -> Vec<Vec<u64>> {
        const N: usize = 48;
        let one = C::one::<M>();
        let admitted = M::POLICY != ResourcePolicy::Prohibit;
        let entry = |i: usize, j: usize| ((i * i + 3 * i * j + 7 * j * j * j + 1) % 27) as u64;
        // The single column runs no packed update.
        let shapes = [(N, N), (N, 1), (17, N)];
        let mut built = false;
        let results = shapes.map(|(m, n)| {
            let entries = (0..m * n).map(|k| element(&one, entry(k / n, k % n)));
            let a = FieldMatrix::from_row_major(m, n, entries.collect::<Vec<_>>().into());
            let mut history = Vec::new();
            for release in [true, false, true] {
                if release {
                    pool.broadcast(|_| release_thread_scratch());
                }
                let ((reduced, rank), counts) = observe(pool, || a.rref());
                let (powers, logs) = (counts[PackedPowers], counts[UpdateLogs]);
                // The workspace keeps the table of a fixed type. A runtime
                // pivot asks its own handle.
                let reads = if C::TYPE_FIXED {
                    powers.local
                } else {
                    powers.published
                };
                if admitted {
                    assert!(reads >= rank, "{:?} {m}×{n}", M::POLICY);
                    assert_eq!(logs != TableCounts::default(), n > 1, "{m}×{n}");
                    // One worker takes a lock only to build. Repetition of an
                    // elimination builds nothing.
                    assert_eq!((powers.lock, logs.lock), (powers.build, 0));
                    assert_eq!(powers.clones, 0);
                    let steady = !history.is_empty();
                    assert!(!steady || powers.build == 0, "{m}×{n}");
                    built |= powers.build > 0;
                } else {
                    assert_eq!(counts, TableObservations::default());
                }
                history.push((
                    digits(reduced.as_data_slice()),
                    reads,
                    logs.local + logs.build,
                ));
                // Only a type that fixes its field may keep the reference.
                let kept = pool.install(|| {
                    EliminationWorkspace::<C::Element<M>>::with(|_, updates| {
                        updates.buffers.powers.is_some()
                    })
                });
                assert_eq!(kept, admitted && C::TYPE_FIXED);
            }
            assert_eq!(history[0], history[1], "warm {m}×{n}");
            assert_eq!(history[0], history[2], "released {m}×{n}");
            history.swap_remove(0).0
        });
        // An earlier case may have built the table of a fixed type.
        assert!(
            built || !admitted || C::TYPE_FIXED,
            "no construction observed"
        );
        results.into()
    }
    let pool = workers(1);
    let expected = run::<C, Prohibit>(&pool);
    assert_eq!(run::<C, Ordinary>(&pool), expected);
    assert_eq!(run::<C, Prepare>(&pool), expected);
    assert_eq!(run::<C, Prohibit>(&pool), expected);
}

/// A matrix over one field and policy whose last pivot has a descriptor of its
/// own, without a table. Each descriptor builds its table once.
fn second_descriptor_pivot() {
    const N: usize = 5;
    fn run<M: ResourceMarker>() -> Vec<u64> {
        let [first, last] = [0; 2].map(|_| RuntimeQuotient::one::<M>());
        assert!(!first.shares_handle(&last));
        // Upper triangular, so that the last entry stays the last pivot.
        let entries = (0..N * N).map(|k| {
            let (i, j) = (k / N, k % N);
            let one = if k + 1 == N * N { &last } else { &first };
            element(
                one,
                if i > j {
                    0
                } else {
                    (3 * i + 5 * j) as u64 % 26 + 1
                },
            )
        });
        let a = FieldMatrix::from_row_major(N, N, entries.collect::<Vec<_>>().into());
        take_table_observations();
        for builds in [2, 0] {
            assert_eq!(a.rref().1, N);
            let counts = take_table_observations();
            if M::POLICY == ResourcePolicy::Prohibit {
                assert_eq!(counts, TableObservations::default());
                continue;
            }
            let expected = TableCounts {
                published: counts[PackedPowers].published,
                slow: builds,
                build: builds,
                lock: builds,
                ..Default::default()
            };
            assert_eq!(counts[PackedPowers], expected, "{:?}", M::POLICY);
            assert!(expected.published >= N);
        }
        let x: FieldVec<_> = (1..=N as u64).map(|i| element(&first, i)).collect();
        [
            digits(a.rref().0.as_data_slice()),
            digits(a.inv().unwrap().as_data_slice()),
            digits(a.solve(&x).unwrap().as_slice()),
        ]
        .concat()
    }
    let expected = run::<Prohibit>();
    assert_eq!(run::<Ordinary>(), expected);
    assert_eq!(run::<Prepare>(), expected);
    assert_eq!(run::<Prohibit>(), expected);
}

/// Basis reducers and chains of polynomials read a published table through
/// the element they keep, without a lock or a clone of its reference.
fn reducers<C: Carrier>() {
    fn run<F: FiniteField>(one: &F) -> Vec<u64> {
        one.prepare_resources();
        take_table_observations();
        let value = |i| element(one, i);
        let mut basis = F::try_make_basis_reducer(Routes::AUTOMATIC, 3).unwrap();
        basis.push_col(&[5, 7, 0].map(value));
        basis.push_col(&[0, 11, 2].map(value));
        let (residual, coefficients) = basis.reduce(&[1, 13, 4].map(value), &[0, 1]);
        let mut chain = F::try_make_chain_poly_arith(Routes::AUTOMATIC, 3).unwrap();
        chain.push_one();
        let mut buf = chain.alloc_buf(2);
        chain.shift_x_last_into(&mut buf);
        chain.sub_scaled_into(&mut buf, &value(5), 0);
        chain.push_buf(&buf);
        chain.shift_x_last_into(&mut buf);
        chain.sub_scaled_into(&mut buf, &value(7), 0);
        chain.sub_scaled_into(&mut buf, &value(11), 1);
        let polynomial = chain.finish_buf(&buf, &one.zero_like());
        let counts = take_table_observations();
        if one.resource_policy() == ResourcePolicy::Prohibit {
            assert_eq!(counts, TableObservations::default());
        } else {
            let expected = TableCounts {
                published: counts[PackedPowers].published,
                ..Default::default()
            };
            assert_eq!(counts[PackedPowers], expected);
            assert!(expected.published > 0);
        }
        let polynomial: Vec<_> = polynomial.iter().cloned().collect();
        [residual, coefficients, polynomial]
            .map(|v| digits(&v))
            .concat()
    }
    let expected = run(&C::one::<Prohibit>());
    assert_eq!(run(&C::one::<Ordinary>()), expected);
    assert_eq!(run(&C::one::<Prepare>()), expected);
    assert_eq!(run(&C::one::<Prohibit>()), expected);
}

type Operation<'a, F> = (&'static str, Box<dyn Fn() -> Vec<F> + Send + Sync + 'a>);

/// Operations that can read packed powers, over one sparse matrix, one dense
/// matrix and one vector.
fn readers<'a, F: FiniteField>(
    a: &'a SpFieldMatrix<F>,
    b: &'a FieldMatrix<F>,
    x: &'a FieldVec<F>,
) -> Vec<Operation<'a, F>> {
    fn dense<F: FiniteField>(m: FieldMatrix<F>) -> Vec<F> {
        m.as_data_slice().to_vec()
    }
    fn sparse<F: FiniteField>(m: SpFieldMatrix<F>) -> Vec<F> {
        m.as_raw_parts().2.to_vec()
    }
    fn vector<F: FiniteField>(v: FieldVec<F>) -> Vec<F> {
        v.as_slice().to_vec()
    }
    vec![
        ("sparse matvec", Box::new(|| vector(a.matvec(x)))),
        ("sparse matmat", Box::new(|| dense(a.matmat(b)))),
        ("sparse matmul", Box::new(|| sparse(a.matmul(a)))),
        ("sparse rref", Box::new(|| sparse(a.rref()))),
        ("matvec", Box::new(|| vector(b.matvec(x)))),
        ("gemm", Box::new(|| dense(gemm(b, b)))),
        ("rref", Box::new(|| dense(b.rref_with_transform().1))),
        ("inverse", Box::new(|| dense(b.inv().unwrap()))),
        ("solve", Box::new(|| vector(b.solve(x).unwrap()))),
        (
            "minpoly",
            Box::new(|| b.minpoly().iter().cloned().collect()),
        ),
        (
            "charpoly",
            Box::new(|| b.charpoly().iter().cloned().collect()),
        ),
        ("frobenius", Box::new(|| dense(b.frobenius_form().1))),
    ]
}

/// One entry of another descriptor, last in written order, resolves the whole
/// operation. A lone Prohibit entry keeps every table unread. Two descriptors
/// of one policy keep the values and the table use of a single one.
fn mixed_descriptors() {
    const N: usize = 27;
    let pool = ThreadPoolBuilder::new().num_threads(2).build().unwrap();
    let [prohibit, ordinary, twin, prepare] = [
        RuntimeBinary::one::<Prohibit>(),
        RuntimeBinary::one::<Ordinary>(),
        RuntimeBinary::one::<Ordinary>(),
        RuntimeBinary::one::<Prepare>(),
    ];
    for one in [&ordinary, &twin, &prepare] {
        one.prepare_resources();
    }
    let run = |first: &QuotientElement<Gf2mElement>, last: &QuotientElement<Gf2mElement>| {
        let entries: Vec<_> = (0..4 * N as u64)
            .map(|k| {
                let one = if k + 1 == 4 * N as u64 { last } else { first };
                let (i, j) = (k as usize / 4, (k as usize / 4 + 5 * k as usize) % N);
                (i, j, element(one, (37 * k + 11) % 255 + 1))
            })
            .collect();
        let a = SpFieldMatrix::from_coo(N, N, entries);
        // Unit upper triangular with a dense strict triangle.
        let mut b = FieldMatrix::new(N, N, first.zero_like());
        for i in 0..N {
            b.set(i, i, first.clone());
            for j in i + 1..N {
                b.set(i, j, element(first, (19 * i + 7 * j) as u64 % 256));
            }
        }
        b.set(N - 1, N - 1, last.clone());
        let mut x: Vec<_> = (0..N as u64).map(|i| element(first, 9 * i + 1)).collect();
        x[N - 1] = element(last, 77);
        let x = x.into();
        readers(&a, &b, &x)
            .into_iter()
            .map(|(name, operation)| {
                let (values, counts) = observe(&pool, operation);
                let policy = first.resource_policy().meet(last.resource_policy());
                if policy == ResourcePolicy::Prohibit {
                    assert_eq!(counts, TableObservations::default(), "{name}");
                }
                assert!(
                    values.iter().all(|v| v.resource_policy() == policy),
                    "{name}: {policy:?}"
                );
                let codes: Vec<_> = values.iter().map(code).collect();
                (name, codes, counts[PackedPowers])
            })
            .collect::<Vec<_>>()
    };
    let expected = run(&ordinary, &ordinary);
    let values = |results: &[(_, Vec<u64>, TableCounts)]| {
        let entries = results
            .iter()
            .map(|(name, codes, _)| (*name, codes.clone()));
        entries.collect::<Vec<_>>()
    };
    assert!(expected.iter().any(|(.., counts)| counts.published > 0));
    for (first, last) in [(&ordinary, &twin), (&twin, &ordinary)] {
        assert_eq!(run(first, last), expected);
    }
    for (first, last) in [
        (&prohibit, &prohibit),
        (&prepare, &prohibit),
        (&prohibit, &prepare),
        (&ordinary, &prohibit),
        (&prepare, &ordinary),
        (&ordinary, &prepare),
        (&prepare, &prepare),
    ] {
        assert_eq!(values(&run(first, last)), values(&expected));
    }
}

/// Operands of one descriptor each resolve to the more restrictive one, on
/// either side and with every other table primed.
fn uniform_operands() {
    const N: usize = 27;
    type Element = QuotientElement<Gf2mElement>;
    let pool = workers(2);
    let [prohibit, ordinary, prepare] = [
        RuntimeBinary::one::<Prohibit>(),
        RuntimeBinary::one::<Ordinary>(),
        RuntimeBinary::one::<Prepare>(),
    ];
    let run = |left: &Element, right: &Element| {
        let policy = left.resource_policy().meet(right.resource_policy());
        let [a, c] = [left, right].map(|one| {
            let mut matrix = sparse(one, N);
            matrix.prepare_resources();
            matrix
        });
        // Unit triangular, so that the solve has a solution.
        let mut triangular = FieldMatrix::new(N, N, left.zero_like());
        for i in 0..N {
            for j in i + 1..N {
                triangular.set(i, j, element(left, (19 * i + 7 * j) as u64 % 256));
            }
            triangular.set(i, i, left.clone());
        }
        let b = block(right, N, N);
        let x: FieldVec<_> = b.row(0).to_vec().into();
        let list = |m: FieldMatrix<Element>| m.as_data_slice().to_vec();
        let operations: Vec<Operation<'_, Element>> = vec![
            (
                "sparse matvec",
                Box::new(|| a.matvec(&x).as_slice().to_vec()),
            ),
            (
                "sparse transpose",
                Box::new(|| a.matvec_transpose(&x).as_slice().to_vec()),
            ),
            ("sparse matmat", Box::new(|| list(a.matmat(&b)))),
            (
                "sparse matmul",
                Box::new(|| a.matmul(&c).as_raw_parts().2.to_vec()),
            ),
            (
                "matvec",
                Box::new(|| triangular.matvec(&x).as_slice().to_vec()),
            ),
            ("gemm", Box::new(|| list(gemm(&triangular, &b)))),
            (
                "solve",
                Box::new(|| triangular.solve(&x).unwrap().as_slice().to_vec()),
            ),
        ];
        let results = operations.into_iter().map(|(name, operation)| {
            let (values, counts) = observe(&pool, operation);
            let context = format!("{name}: {policy:?}");
            if policy == ResourcePolicy::Prohibit {
                assert_eq!(counts, TableObservations::default(), "{context}");
            } else if left.resource_policy() == right.resource_policy()
                && ["sparse matvec", "sparse transpose", "sparse matmat"].contains(&name)
            {
                assert_ne!(counts, TableObservations::default(), "{context}");
            }
            assert!(
                values.iter().all(|v| v.resource_policy() == policy),
                "{context}"
            );
            (name, values.iter().map(code).collect::<Vec<_>>())
        });
        results.collect::<Vec<_>>()
    };
    let expected = run(&ordinary, &ordinary);
    let choices = [&prohibit, &ordinary, &prepare];
    for left in choices {
        for right in choices {
            assert_eq!(run(left, right), expected);
        }
    }
}

/// One stored entry of a stricter descriptor, last in written order, resolves
/// a product with a dense operand of one descriptor. The entries are scanned
/// by the first product only, so a second product is observed as well.
fn mixed_stored_entry() {
    const N: usize = 27;
    let [prohibit, ordinary] = [
        RuntimeBinary::one::<Prohibit>(),
        RuntimeBinary::one::<Ordinary>(),
    ];
    ordinary.prepare_resources();
    let uniform = sparse(&ordinary, N);
    let mut entries: Vec<_> = (0..N)
        .flat_map(|r| uniform.row_iter(r).map(move |(c, v)| (r, c, v.clone())))
        .collect();
    let last = entries.last_mut().unwrap();
    last.2 = last.2.rebind_like(&prohibit);
    let a = SpFieldMatrix::from_coo(N, N, entries);
    let b = block(&ordinary, N, 3);
    let x: FieldVec<_> = b.as_data_slice()[..N].to_vec().into();
    let expected = [
        uniform.matvec(&x),
        uniform.matvec_transpose(&x),
        uniform.matmat(&b).as_data_slice().to_vec().into(),
    ];
    for call in ["first", "second"] {
        take_table_observations();
        let products = [
            a.matvec(&x),
            a.matvec_transpose(&x),
            a.matmat(&b).as_data_slice().to_vec().into(),
        ];
        let counts = take_table_observations();
        assert_eq!(counts, TableObservations::default(), "{call}");
        assert_eq!(products, expected, "{call}");
        let mut values = products.iter().flat_map(|p| p.as_slice());
        assert!(
            values.all(|v| v.resource_policy() == ResourcePolicy::Prohibit),
            "{call}"
        );
    }
}

/// Stored entries that take no part in a product neither admit nor exclude a
/// table, and the result carries the descriptor of those that do.
fn idle_entries() {
    let [prohibit, ordinary] = [
        RuntimeBinary::one::<Prohibit>(),
        RuntimeBinary::one::<Ordinary>(),
    ];
    ordinary.prepare_resources();
    for (idle, one) in [(&ordinary, &prohibit), (&prohibit, &ordinary)] {
        let base = sparse(one, 27);
        let shifted = |rows: usize, cols: usize| {
            let row = move |r| {
                move |(c, v): (usize, &QuotientElement<_>)| (r + rows, c + cols, v.clone())
            };
            let entries = (0..27).flat_map(|r| base.row_iter(r).map(row(r)));
            entries.collect::<Vec<_>>()
        };
        // The first entry of `a` meets the empty first row of `b`.
        let mut left = shifted(0, 1);
        left.push((0, 0, element(idle, 5)));
        let a = SpFieldMatrix::from_coo(27, 28, left);
        let b = SpFieldMatrix::from_coo(28, 27, shifted(1, 0));
        assert_eq!(
            a.as_raw_parts().2[0].resource_policy(),
            idle.resource_policy()
        );
        for route in [SparseProduct::Automatic, SparseProduct::Table] {
            let routes = Routes::AUTOMATIC.with_sparse_product(route);
            take_table_observations();
            let product = a.matmul_dispatch(&b, routes);
            let counts = take_table_observations();
            if one.resource_policy() == ResourcePolicy::Prohibit {
                assert_eq!(counts, TableObservations::default(), "{route:?}");
            }
            assert_eq!(product, base.matmul(&base));
            let values = product.as_raw_parts().2;
            let policy = one.resource_policy();
            assert!(values.iter().all(|v| v.resource_policy() == policy));
        }
    }
}

/// GF(3⁵) by x⁵ + 2x + 1, which has packed powers and rows that convolve.
pub(super) struct Quintic<M>(PhantomData<M>);
impl<M: ResourceMarker> ConstQuotientConfig<5> for Quintic<M> {
    type BaseField = Fp<3, M>;
    const MODULUS: [Fp<3, M>; 5] = {
        let mut coefficients = [Fp::new(0); 5];
        coefficients[0] = Fp::new(1);
        coefficients[1] = Fp::new(2);
        coefficients
    };
}

fn monic<const P: u64, M: ResourceMarker>(modulus: &[u64]) -> QuotientElement<Fp<P, M>> {
    runtime(Fp::zero(), modulus.iter().map(|&c| Fp::new(c)).collect())
}

pub(super) fn runtime_quintic<M: ResourceMarker>() -> QuotientElement<Fp<3, M>> {
    monic(&[1, 2, 0, 0, 0, 1])
}

/// GF(5⁴) by i² = 2 and z² = i, with the compiled flat carrier z⁴ = 2.
pub(super) struct Square<M>(PhantomData<M>);
impl<M: ResourceMarker> ExtConfig for Square<M> {
    type BaseField = Fp<5, M>;
    const NON_RESIDUE: Fp<5, M> = Fp::new(2);
}
pub(super) struct Fourth<M>(PhantomData<M>);
impl<M: ResourceMarker> ExtConfig for Fourth<M> {
    type BaseField = QuadraticExt<Square<M>>;
    const NON_RESIDUE: Self::BaseField = QuadraticExt::new(Fp::new(0), Fp::new(1));
    fn quadratic_flat(
        shape: FlatShape,
    ) -> Option<FlatPresentation<QuadraticExt<Self>, impl FiniteField>> {
        let generator = QuadraticExt::new(QuadraticExt::zero(), QuadraticExt::one());
        ConstQuotient::<4, FlatFourth<M>>::for_tower(shape, generator)
    }
}
struct FlatFourth<M>(PhantomData<M>);
impl<M: ResourceMarker> ConstQuotientConfig<4> for FlatFourth<M> {
    type BaseField = Fp<5, M>;
    const MODULUS: [Fp<5, M>; 4] = [Fp::new(3), Fp::new(0), Fp::new(0), Fp::new(0)];
}

/// GF(5⁴) by t² + t + 4(1 + i) over i² = 2. The basis of its compiled flat
/// carrier is no permutation of the tower coordinates.
struct General<M>(PhantomData<M>);
impl<M: ResourceMarker> ConstQuotientConfig<2> for General<M> {
    type BaseField = QuadraticExt<Square<M>>;
    const MODULUS: [Self::BaseField; 2] = [
        QuadraticExt::new(Fp::new(4), Fp::new(4)),
        QuadraticExt::new(Fp::new(1), Fp::new(0)),
    ];
    fn quotient_flat(
        shape: FlatShape,
    ) -> Option<FlatPresentation<ConstQuotient<2, Self>, impl FiniteField>> {
        ConstQuotient::<4, FlatGeneral<M>>::for_tower(shape, ConstQuotient::indeterminate())
    }
}
struct FlatGeneral<M>(PhantomData<M>);
impl<M: ResourceMarker> ConstQuotientConfig<4> for FlatGeneral<M> {
    type BaseField = Fp<5, M>;
    const MODULUS: [Fp<5, M>; 4] = [Fp::new(4), Fp::new(3), Fp::new(4), Fp::new(2)];
}

/// Products and eliminations of the tower `T` in both presentations. Each
/// sparse operation runs the presentation that pricing reports, and
/// `automatic` lists for an order whether that is the flat one for the
/// automatic matvec, matmat, matmul and rref.
fn presentations<T: ConstField, Flat>(automatic: fn(usize) -> [bool; 4]) -> Vec<u64> {
    const WIDTH: usize = 3;
    let one = T::one();
    let policy = one.resource_policy();
    let csr = |m: &SpFieldMatrix<T>| {
        let (rows, cols, values) = m.as_raw_parts();
        let mut out: Vec<u64> = rows.iter().chain(cols).map(|&i| i as u64).collect();
        out.extend(digits(values));
        out
    };
    let run = |n: usize, routes: Routes, tower: TowerPresentation| {
        let weight = 8.min(n - 1);
        let entry = |k: usize| element(&one, (37 * k as u64 + 11) % 26 + 1);
        let cell = |k: usize| (k / weight, (k / weight + k % weight * (n / weight)) % n);
        let triplets = (0..n * weight).map(|k| (cell(k).0, cell(k).1, entry(k)));
        let a = SpFieldMatrix::from_coo(n, n, triplets.collect::<Vec<_>>());
        let b = block(&one, n, WIDTH);
        let x: FieldVec<T> = (0..n).map(|i| b.get(i, 0)).collect();
        let (nnz, pairs) = (a.nnz(), a.nnz() * a.nnz() / n);
        // The dispatchers price these shapes.
        let shapes = [
            FlatShape::sparse(routes, nnz, nnz + 2 * n),
            FlatShape::sparse(routes, nnz * WIDTH, nnz + 2 * n * WIDTH),
            FlatShape::sparse(routes, pairs, 2 * nnz + pairs.min(n * n)),
            FlatShape::sparse_elimination(routes, nnz, n, n),
        ];
        let reported = shapes.map(|shape| T::flat_presentation(shape).is_some());
        let expected = match tower {
            TowerPresentation::Automatic => automatic(n),
            forced => [forced == TowerPresentation::Flat; 4],
        };
        assert_eq!(reported, expected, "{policy:?} {tower:?}, order {n}");
        let operations: [(&str, &dyn Fn() -> Vec<u64>); 4] = [
            ("matvec", &|| {
                digits(a.matvec_dispatch(routes, &x).as_slice())
            }),
            ("matmat", &|| {
                digits(a.matmat_dispatch(routes, &b).as_data_slice())
            }),
            ("matmul", &|| csr(&a.matmul_dispatch(&a, routes))),
            ("rref", &|| csr(&a.rref_dispatch(routes))),
        ];
        let mut out = Vec::new();
        for ((name, operation), flat) in operations.into_iter().zip(reported) {
            SPARSE_CARRIER.take();
            out.extend(operation());
            let carriers = [type_name::<T>(), type_name::<Flat>()];
            assert_eq!(
                SPARSE_CARRIER.take(),
                Some(carriers[usize::from(flat)]),
                "{name}: {policy:?} {tower:?}, order {n}"
            );
        }
        let dense = block(&one, n, n);
        out.extend(digits(
            reference::gemm(routes, &dense, &dense).as_data_slice(),
        ));
        out
    };
    let mut first: Option<Vec<u64>> = None;
    for threads in [1, 2, 4] {
        let pool = workers(threads);
        for tower in [
            TowerPresentation::Native,
            TowerPresentation::Flat,
            TowerPresentation::Automatic,
        ] {
            let routes = Routes::AUTOMATIC.with_tower(tower);
            let (out, counts) = observe(&pool, || {
                let orders = [5, 27, 65].map(|n| run(n, routes, tower));
                orders.concat()
            });
            if policy == ResourcePolicy::Prohibit {
                assert_eq!(counts, TableObservations::default(), "{tower:?}");
            }
            let first = first.get_or_insert_with(|| out.clone());
            assert_eq!(&out, first, "{policy:?} {tower:?}, {threads} workers");
        }
    }
    first.unwrap()
}

/// A table makes one product per pair, which never repays the conversion on
/// these shapes. Without one a product costs 16 prime operations, and the
/// flat carrier repays a permutation of the basis earlier than a general map.
fn flat_presentations() {
    const NATIVE: fn(usize) -> [bool; 4] = |_| [false; 4];
    fn permuted<M: ResourceMarker>(automatic: fn(usize) -> [bool; 4]) -> Vec<u64> {
        type Flat<M> = ConstQuotient<4, FlatFourth<M>>;
        presentations::<QuadraticExt<Fourth<M>>, Flat<M>>(automatic)
    }
    fn general<M: ResourceMarker>(automatic: fn(usize) -> [bool; 4]) -> Vec<u64> {
        type Flat<M> = ConstQuotient<4, FlatGeneral<M>>;
        presentations::<ConstQuotient<2, General<M>>, Flat<M>>(automatic)
    }
    let flat = |_| [true, true, true, false];
    let expected = permuted::<Prohibit>(flat);
    assert_eq!(permuted::<Ordinary>(NATIVE), expected);
    assert_eq!(permuted::<Prepare>(NATIVE), expected);
    assert_eq!(permuted::<Prohibit>(flat), expected);
    let flat = |n| [false, true, n < 65, false];
    let expected = general::<Prohibit>(flat);
    assert_eq!(general::<Ordinary>(NATIVE), expected);
    assert_eq!(general::<Prepare>(NATIVE), expected);
    assert_eq!(general::<Prohibit>(flat), expected);
}

/// The widths beside the column block of a sparse product over a field of
/// order `q`, from the formula and the host caches that the product uses.
fn block_widths(q: usize) -> [usize; 3] {
    let caches = tuning::host_caches();
    let block = column_block(
        crate::field::packed_powers::PackedPowers::bytes(q),
        0,
        caches.l2,
        caches.l1d,
    );
    [(block - 1).max(1), block, block + 1]
}

/// A matrix whose preparation retained logarithms neither builds nor reads
/// the convolution packing on any route, on both sides of the pair count,
/// the column block, the flat pricing and the parallel split. Returns the
/// presentations that automatic pricing chose for matmat and for matmul, as
/// whether a native and a flat one occurred.
fn prepared_logs_suffice<F: FiniteField + Send + Sync>(one: &F) -> [[bool; 2]; 2] {
    let order = one.presentation_coordinates().unwrap().small_order();
    let q = order.unwrap() as usize;
    let value = |k: usize| element(one, ((37 * k + 11) % (q - 1) + 1) as u64);
    let square = |n: usize, weight: usize| {
        let cell = |r: usize, j: usize| (r, (r + j * (n / weight)) % n, value(weight * r + j));
        let cells = (0..n).flat_map(|r| (0..weight).map(move |j| (r, j)));
        let triplets: Vec<_> = cells.map(|(r, j)| cell(r, j)).collect();
        SpFieldMatrix::from_coo(n, n, triplets)
    };
    let prepare = |mut a: SpFieldMatrix<F>| {
        take_table_observations();
        a.prepare_resources();
        let counts = take_table_observations();
        assert_eq!(
            (counts[MatrixLogs].build, counts[Convolution].build),
            (1, 0)
        );
        a
    };
    let quiet = |pool: &ThreadPool, name: &str, op: &(dyn Fn() + Sync)| {
        let ((), counts) = observe(pool, op);
        assert_eq!(counts[Convolution], TableCounts::default(), "{name}");
    };
    // The dispatchers price these shapes.
    let flat = |products: usize, elements: usize| {
        F::flat_presentation(FlatShape::sparse(Routes::AUTOMATIC, products, elements)).is_some()
    };
    let mut chosen = [[false; 2]; 2];
    let block = block_widths(q);
    let beside_block: Vec<usize> = [1, 2, 3].into_iter().chain(block).collect();
    let generic = |a: &FieldMatrix<F>, b: &FieldMatrix<F>| {
        gemm_with_panel_threshold(a, b, PanelThreshold::Generic)
    };
    // A field without a flat carrier runs one route under every choice.
    let forced = Routes::AUTOMATIC.with_tower(TowerPresentation::Flat);
    let towers: &[TowerPresentation] =
        if F::flat_presentation(FlatShape::sparse(forced, 1, 1)).is_some() {
            &[
                TowerPresentation::Automatic,
                TowerPresentation::Native,
                TowerPresentation::Flat,
            ]
        } else {
            &[TowerPresentation::Automatic]
        };
    let pools = [1, 2, 4].map(workers);
    for (n, weight) in [(5, 4), (27, 4), (27, 16), (130, 4), (130, 16)] {
        let dense = square(n, weight).to_dense();
        let squared = generic(&dense, &dense);
        let widths: &[usize] = if n == 5 { &beside_block } else { &[1, 2, 65] };
        let operands: Vec<_> = widths
            .iter()
            .map(|&width| {
                let entries: Vec<_> = (0..n * width).map(|k| value(3 * k + 1)).collect();
                let b = FieldMatrix::from_row_major(n, width, entries.into());
                let expected = generic(&dense, &b);
                (width, b, expected)
            })
            .collect();
        for pool in &pools {
            let a = prepare(square(n, weight));
            let plain = square(n, weight);
            let nnz = a.nnz();
            for &tower in towers {
                let automatic = tower == TowerPresentation::Automatic;
                let routes = Routes::AUTOMATIC.with_tower(tower);
                for (width, b, expected) in &operands {
                    let width = *width;
                    let choice = flat(nnz * width, nnz + 2 * n * width);
                    if automatic {
                        chosen[0][usize::from(choice)] = true;
                    }
                    quiet(pool, "matmat", &|| {
                        assert_eq!(&a.matmat_dispatch(routes, b), expected);
                    });
                    quiet(pool, "lazy operand", &|| {
                        let mut out = FieldMatrix::new(n, width, one.zero_like());
                        gemm_into_view(routes, &a, b, out.submat_mut(.., ..));
                        assert_eq!(&out, expected);
                    });
                    if width == 1 {
                        // One product per stored entry never repays the
                        // conversion of at least that many entries.
                        assert!(!choice, "matvec");
                        let x: FieldVec<F> = b.as_data_slice().to_vec().into();
                        quiet(pool, "matvec", &|| {
                            let y = a.matvec_dispatch(routes, &x);
                            assert_eq!(y.as_slice(), expected.as_data_slice());
                        });
                        let y = dense.transpose().matvec(&x);
                        quiet(pool, "transpose", &|| assert_eq!(a.matvec_transpose(&x), y));
                    }
                }
                if automatic {
                    let pairs = nnz * nnz / n;
                    let choice = flat(pairs, 2 * nnz + pairs.min(n * n));
                    chosen[1][usize::from(choice)] = true;
                }
                for (left, right) in [(&a, &a), (&a, &plain), (&plain, &a)] {
                    quiet(pool, "matmul", &|| {
                        assert_eq!(left.matmul_dispatch(right, routes).to_dense(), squared);
                    });
                }
                quiet(pool, "rref", &|| drop(a.rref_dispatch(routes)));
            }
            // The matrix still holds what its preparation built.
            assert_eq!(a.product_packing().0, SparseProductPacking::PackedPowers);
        }
    }
    for pool in &pools {
        // Prepared operands charge one period: 2·rows pairs against q − 1.
        let threshold = (q - 1).div_ceil(2);
        for (rows, packed) in [(threshold - 1, false), (threshold, true)] {
            let column: Vec<_> = (0..rows).map(|r| (r, 0, value(r))).collect();
            let row = [0, 1].map(|c| (0, c, value(c)));
            let a = prepare(SpFieldMatrix::from_coo(rows, 1, column));
            let b = prepare(SpFieldMatrix::from_coo(1, 2, row));
            // The flat copies of a prepared tower carry its preparation mark.
            for tower in [TowerPresentation::Native, TowerPresentation::Flat] {
                let routes = Routes::AUTOMATIC.with_tower(tower);
                let (_, counts) = observe(pool, || a.matmul_dispatch(&b, routes));
                assert_eq!(counts[Convolution], TableCounts::default());
                let read = counts[MatrixLogs] != TableCounts::default();
                assert_eq!(read, packed, "{rows} rows, {tower:?}");
            }
        }
    }
    chosen
}

const NATIVE_ONLY: [[bool; 2]; 2] = [[true, false]; 2];

fn prepared_logs_static<M: ResourceMarker>() {
    let chosen = prepared_logs_suffice(&ConstQuotient::<5, Quintic<M>>::one());
    assert_eq!(chosen, NATIVE_ONLY);
}

fn prepared_logs_runtime<M: ResourceMarker>() {
    let chosen = prepared_logs_suffice(&runtime_quintic::<M>());
    assert_eq!(chosen, NATIVE_ONLY);
}

fn prepared_logs_tower<M: ResourceMarker>() {
    let chosen = prepared_logs_suffice(&QuadraticExt::<Fourth<M>>::one());
    assert_eq!(chosen, [[true; 2]; 2], "both presentations");
}

/// A right-hand side holding an entry of another field. Rows that the matrix
/// never indexes admit it, and no packing is built for a product that cannot
/// read it. An indexed one panics like the arithmetic it reaches.
fn foreign_operands() {
    fn run<const P: u64, M: ResourceMarker>(moduli: [&[u64]; 2], packed_powers: bool) {
        let [one, foreign] = moduli.map(monic::<P, M>);
        // Column 0 stays empty.
        let base = sparse(&one, 27);
        let entries = (0..27).flat_map(|r| {
            let row = base.row_iter(r).map(move |(c, v)| (r, c + 1, v.clone()));
            row.collect::<Vec<_>>()
        });
        let a = SpFieldMatrix::from_coo(27, 28, entries.collect::<Vec<_>>());
        let mut prepared = a.clone();
        prepared.prepare_resources();
        for (a, prepared) in [(a, false), (prepared, true)] {
            for width in [1, 3] {
                let mut b = block(&one, 28, width);
                let expected =
                    gemm_with_panel_threshold(&a.to_dense(), &b, PanelThreshold::Generic);
                b.set(0, width - 1, foreign.clone());
                take_table_observations();
                assert_eq!(a.matmat(&b), expected);
                if width == 1 {
                    let x: FieldVec<_> = b.as_data_slice().to_vec().into();
                    assert_eq!(a.matvec(&x).as_slice(), expected.as_data_slice());
                }
                let context = format!("{:?}, width {width}, prepared {prepared}", M::POLICY);
                assert_eq!(take_table_observations()[Convolution].build, 0, "{context}");

                b.set(5, width - 1, foreign.clone());
                let product = std::panic::AssertUnwindSafe(|| a.matmat(&b));
                assert!(std::panic::catch_unwind(product).is_err(), "{context}");
                assert_eq!(take_table_observations()[Convolution].build, 0, "{context}");
            }
            // An operand of one foreign handle is refused by its first entry.
            for width in [1, 3] {
                let b = block(&foreign, 28, width);
                let x: FieldVec<_> = b.as_data_slice()[..28].to_vec().into();
                let y: FieldVec<_> = b.as_data_slice()[..27].to_vec().into();
                let products: [&dyn Fn(); 3] =
                    [&|| drop(a.matmat(&b)), &|| drop(a.matvec(&x)), &|| {
                        drop(a.matvec_transpose(&y))
                    }];
                for (i, product) in products.into_iter().enumerate() {
                    let product = std::panic::AssertUnwindSafe(product);
                    assert!(std::panic::catch_unwind(product).is_err(), "product {i}");
                }
                assert_eq!(take_table_observations()[Convolution].build, 0);
            }
            // The first operand that can be encoded packs the matrix once.
            for first in [true, false] {
                let _ = a.matmat(&block(&one, 28, 3));
                let builds = usize::from(first && !prepared && !packed_powers);
                assert_eq!(take_table_observations()[Convolution].build, builds);
            }
        }
    }
    let quintic: [&[u64]; 2] = [&[1, 2, 0, 0, 0, 1], &[2, 2, 0, 0, 0, 1]];
    run::<3, Ordinary>(quintic, true);
    run::<3, Prepare>(quintic, true);
    // Above the orders with packed powers.
    let octic: [&[u64]; 2] = [&[3, 1, 0, 0, 0, 0, 0, 0, 1], &[3, 6, 0, 0, 0, 0, 0, 0, 1]];
    run::<7, Ordinary>(octic, false);
    run::<7, Prepare>(octic, false);
}

type Twin = QuotientElement<Fp<3>>;

type TwinProduct = fn(&SpFieldMatrix<Twin>, &FieldMatrix<Twin>, &SpFieldMatrix<Twin>);

/// The policy reads and handle comparisons of a repeated `product` with
/// operands of order `n` over the descriptors of `ones`.
fn scans(product: TwinProduct, ones: [&Twin; 2], n: usize) -> [usize; 2] {
    let [left, right] = ones.map(|one| {
        let mut a = sparse(one, n);
        a.prepare_resources();
        a
    });
    let dense = right.to_dense();
    product(&left, &dense, &right);
    POLICY_READS.take();
    HANDLE_COMPARISONS.take();
    product(&left, &dense, &right);
    [POLICY_READS.take(), HANDLE_COMPARISONS.take()]
}

/// A product of order `n` compares the handle of each of its `scanned(n)`
/// entries once. Beside that, the number of comparisons and of policy reads
/// is independent of `n`, for operands of one descriptor and of two.
/// `arithmetic(n)` elementwise products read both policies themselves when
/// their operands carry two descriptors.
fn assert_scan_cost(
    name: &str,
    scanned: fn(usize) -> usize,
    arithmetic: fn(usize) -> usize,
    product: TwinProduct,
) {
    let twins = [0; 2].map(|_| runtime_quintic::<Ordinary>());
    for right in 0..2 {
        let [small, large] = [27, 81].map(|n| {
            let [policies, handles] = scans(product, [&twins[0], &twins[right]], n);
            let policies = policies as isize - (2 * right * arithmetic(n)) as isize;
            [policies, handles as isize - scanned(n) as isize]
        });
        let context = format!("{name}, {} descriptors", right + 1);
        assert_eq!(
            small, large,
            "{context}: policy reads and extra comparisons"
        );
        assert!(
            small.iter().all(|c| (0..=4).contains(c)),
            "{context}: {small:?}"
        );
    }
}

/// The stored entries of a sparse operand are compared by its first product
/// only, so a repeated one scans the dense operand alone.
fn sparse_scan_cost() {
    let check = |name: &str, scanned, product| assert_scan_cost(name, scanned, |_| 0, product);
    check(
        "matvec",
        |n| n,
        |a, b, _| drop(a.matvec(&b.row(0).to_vec().into())),
    );
    check(
        "transpose",
        |n| n,
        |a, b, _| drop(a.matvec_transpose(&b.row(0).to_vec().into())),
    );
    check("matmat", |n| n * n, |a, b, _| drop(a.matmat(b)));
    check("matmul", |_| 0, |a, _, b| drop(a.matmul(b)));
}

/// A dense product scans each operand once.
fn dense_scan_cost() {
    assert_scan_cost(
        "matvec",
        |n| n * n + n,
        |n| n * n,
        |a, b, _| drop(a.to_dense().matvec(&b.row(0).to_vec().into())),
    );
    assert_scan_cost(
        "gemm",
        |n| 2 * n * n,
        |_| 0,
        |a, b, _| drop(gemm(&a.to_dense(), b)),
    );
}

support::fresh_tuning_test!(
    matrix_sparse_scan_cost,
    { sparse_scan_cost() },
    matrix_dense_scan_cost,
    { dense_scan_cost() },
    matrix_logs_static,
    { forward_policies::<Quotient>() },
    matrix_logs_runtime,
    { forward_policies::<RuntimeQuotient>() },
    matrix_convolution,
    { convolution_policies() },
    matrix_decoded_powers,
    { decoded_powers() },
    matrix_history_static,
    { sparse_history::<Quotient>() },
    matrix_history_runtime,
    { sparse_history::<RuntimeQuotient>() },
    matrix_basis_orders,
    { basis_orders() },
    matrix_elimination_static,
    { elimination::<Quotient>() },
    matrix_elimination_runtime,
    { elimination::<RuntimeQuotient>() },
    matrix_second_descriptor_pivot,
    { second_descriptor_pivot() },
    matrix_reducers_static,
    { reducers::<Quotient>() },
    matrix_reducers_runtime,
    { reducers::<RuntimeQuotient>() },
    matrix_reducers_nested,
    { reducers::<RuntimeNested>() },
    matrix_mixed_descriptors,
    { mixed_descriptors() },
    matrix_uniform_operands,
    { uniform_operands() },
    matrix_mixed_stored_entry,
    { mixed_stored_entry() },
    matrix_idle_entries,
    { idle_entries() },
    matrix_logs_nested,
    { forward_policies::<RuntimeNested>() },
    matrix_elimination_nested,
    { elimination::<RuntimeNested>() },
    matrix_flat_presentations,
    { flat_presentations() },
    matrix_prepared_logs_static_ordinary,
    { prepared_logs_static::<Ordinary>() },
    matrix_prepared_logs_static_prepare,
    { prepared_logs_static::<Prepare>() },
    matrix_prepared_logs_runtime_ordinary,
    { prepared_logs_runtime::<Ordinary>() },
    matrix_prepared_logs_runtime_prepare,
    { prepared_logs_runtime::<Prepare>() },
    matrix_prepared_logs_tower_ordinary,
    { prepared_logs_tower::<Ordinary>() },
    matrix_prepared_logs_tower_prepare,
    { prepared_logs_tower::<Prepare>() },
    matrix_foreign_operands,
    { foreign_operands() }
);

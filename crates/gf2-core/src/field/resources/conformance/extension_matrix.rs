//! Tables that matrices over extension fields derive, under the shared
//! resource-policy contract: the logarithms and packings of a sparse matrix
//! and the workspace of a dense elimination.

use super::extension::{code, element, Carrier, Quotient, RuntimeBinary, RuntimeQuotient};
use super::operations::observe;
use super::{
    release_thread_scratch, take_table_observations, Ordinary, Prepare, Prohibit, ResourceMarker,
    ResourcePolicy, TableCounts, TableKind, TableObservations,
};
use crate::core_tuning as support;
use crate::field::matrix::{gemm, gemm_with_panel_threshold, FieldMatrix};
use crate::field::panel_gemm::PanelThreshold;
use crate::field::ple::EliminationWorkspace;
use crate::field::sparse_matrix::{SparseFieldMatrix, SparseProductPacking};
use crate::field::{ConstField, FieldVec, FiniteField, PresentationCoordinates};
use crate::gf2m::Gf2mElement;
use crate::gfp::Fp;
use crate::gfpn::{ConstQuotient, ConstQuotientConfig, QuotientElement};
use crate::reference::{Routes, SparseProduct};
use rayon::{ThreadPool, ThreadPoolBuilder};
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
fn sparse<F: FiniteField>(one: &F, n: usize) -> SparseFieldMatrix<F> {
    let entry = |k: usize| element(one, (37 * k as u64 + 11) % 26 + 1);
    let triplets = (0..4 * n).map(|k| (k / 4, (k / 4 + 5 * k) % n, entry(k)));
    SparseFieldMatrix::from_triplets(n, n, triplets.collect::<Vec<_>>())
}

fn block<F: FiniteField>(one: &F, n: usize, width: usize) -> FieldMatrix<F> {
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
    let products = |a: &SparseFieldMatrix<F>| {
        let mut out = digits(a.matvec(&x).as_slice());
        out.extend(digits(a.matmat(&b).as_data_slice()));
        out
    };
    let expect = |counts: TableObservations, build, local| {
        let expected = TableCounts {
            build: admitted * build,
            local: admitted * local,
            ..Default::default()
        };
        assert_eq!(counts[kind], expected, "{:?}", one.resource_policy());
        if admitted == 0 {
            assert_eq!(counts, TableObservations::default());
        }
    };
    let elsewhere = |a: &SparseFieldMatrix<F>| {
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
    fn operands<F: FiniteField>(one: &F) -> [SparseFieldMatrix<F>; 2] {
        let column = (0..13).map(|r| (r, 0, element(one, r as u64 + 1)));
        let row = [(0, 0, element(one, 5)), (0, 1, element(one, 7))];
        [
            SparseFieldMatrix::from_triplets(13, 1, column.collect::<Vec<_>>()),
            SparseFieldMatrix::from_triplets(1, 2, row),
        ]
    }
    fn packed<F: FiniteField>(a: &SparseFieldMatrix<F>, b: &SparseFieldMatrix<F>) -> bool {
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
        let product = |a: &SparseFieldMatrix<_>, order: &[usize; 4], modulus: &[Fp<7>; 4]| {
            take_table_observations();
            let product = a.permuted_convolution(b.as_data_slice(), 2, order, order, modulus);
            (product, take_table_observations()[TowerConvolution])
        };
        let counts = |build, local| TableCounts {
            build,
            local,
            ..Default::default()
        };
        for [first, second] in [ORDERS, [ORDERS[1], ORDERS[0]]] {
            let a = sparse(&one, 27);
            if M::POLICY == ResourcePolicy::Prohibit {
                assert_eq!(product(&a, &first, &modulus), (None, counts(0, 0)));
                continue;
            }
            let expected = gemm_with_panel_threshold(&a.to_dense(), &b, PanelThreshold::Generic);
            let expected = Some(expected.as_data_slice().to_vec().into());
            assert_eq!(
                product(&a, &first, &modulus),
                (expected.clone(), counts(1, 0))
            );
            assert_eq!(
                product(&a, &first, &modulus),
                (expected.clone(), counts(0, 1))
            );
            // The other basis packs for its call and leaves the retained one.
            assert_eq!(
                product(&a, &second, &modulus),
                (expected.clone(), counts(1, 0))
            );
            assert_eq!(
                product(&a, &first, &modulus),
                (expected.clone(), counts(0, 1))
            );
            let fresh = product(&sparse(&one, 27), &first, &other);
            assert_ne!(fresh.0, expected);
            assert_eq!(product(&a, &first, &other), fresh);
        }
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
                if admitted {
                    assert!(powers.local >= rank, "{:?} {m}×{n}", M::POLICY);
                    assert_eq!(logs != TableCounts::default(), n > 1, "{m}×{n}");
                    assert_eq!(powers.lock + logs.lock, 0);
                } else {
                    assert_eq!(counts, TableObservations::default());
                }
                history.push((
                    digits(reduced.as_data_slice()),
                    powers.local,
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
        results.into()
    }
    let pool = workers(1);
    let expected = run::<C, Prohibit>(&pool);
    assert_eq!(run::<C, Ordinary>(&pool), expected);
    assert_eq!(run::<C, Prepare>(&pool), expected);
    assert_eq!(run::<C, Prohibit>(&pool), expected);
}

type Operation<'a, F> = (&'static str, Box<dyn Fn() -> Vec<F> + Send + Sync + 'a>);

/// Operations that can read packed powers, over one sparse matrix, one dense
/// matrix and one vector.
fn readers<'a, F: FiniteField>(
    a: &'a SparseFieldMatrix<F>,
    b: &'a FieldMatrix<F>,
    x: &'a FieldVec<F>,
) -> Vec<Operation<'a, F>> {
    fn dense<F: FiniteField>(m: FieldMatrix<F>) -> Vec<F> {
        m.as_data_slice().to_vec()
    }
    fn sparse<F: FiniteField>(m: SparseFieldMatrix<F>) -> Vec<F> {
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
        let a = SparseFieldMatrix::from_triplets(N, N, entries);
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
        let a = SparseFieldMatrix::from_triplets(27, 28, left);
        let b = SparseFieldMatrix::from_triplets(28, 27, shifted(1, 0));
        assert_eq!(
            a.as_raw_parts().2[0].resource_policy(),
            idle.resource_policy()
        );
        take_table_observations();
        let product = a.matmul(&b);
        let counts = take_table_observations();
        if one.resource_policy() == ResourcePolicy::Prohibit {
            assert_eq!(counts, TableObservations::default());
        }
        assert_eq!(product, base.matmul(&base));
        let values = product.as_raw_parts().2;
        assert!(values
            .iter()
            .all(|v| v.resource_policy() == one.resource_policy()));
    }
}

support::fresh_tuning_test!(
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
    matrix_mixed_descriptors,
    { mixed_descriptors() },
    matrix_idle_entries,
    { idle_entries() }
);

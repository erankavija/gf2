//! Prime fields under the shared resource-policy contract.

use super::operations::{self, Check, Family, Operations};
use super::{take_table_observations, TableCounts, TableKind, TableObservations};
use super::{Ordinary, Prepare, Prohibit, Rebound, ResourceMarker, ResourcePolicy};
use crate::core_tuning as support;
use crate::field::axiom_tests::{fp_strategy, test_const_field_axioms};
use crate::field::matrix::{gemm, gemm_with_panel_threshold, observe_gemm, FieldMatrix};
use crate::field::panel_gemm::{PanelProduct, PanelThreshold, ProductParts};
use crate::field::runtime_prime::RuntimePrime;
use crate::field::sparse_matrix::SpFieldMatrix;
use crate::field::{ConstField, FieldVec, FiniteField, FlatPresentation, FlatShape, PlePanelLane};
use crate::gfp::Fp;
use crate::gfpn::{ConstQuotient, ConstQuotientConfig, CubicExt, ExtConfig, QuadraticExt};
use crate::reference::{self, BytePrimeBatch, Gf256Product, Routes, TowerPresentation};
use crate::simd::maybe_fp_small;
use proptest::strategy::Strategy;
use rayon::{ThreadPool, ThreadPoolBuilder};
use std::marker::PhantomData;
use std::panic::{catch_unwind, AssertUnwindSafe};
use TableKind::{
    ByteBinding, ByteDecode, ByteRegistry, MediumInverse, PackedPowers, QuarticSplit, SmallPrime,
};

const KINDS: [TableKind; 7] = [
    ByteRegistry,
    ByteBinding,
    QuarticSplit,
    ByteDecode,
    SmallPrime,
    MediumInverse,
    PackedPowers,
];

/// The table that preparation builds for `P`.
fn prepared<const P: u64>() -> Option<TableKind> {
    match P {
        3..=251 => Some(SmallPrime),
        // Only the u16 panel lane reads the pivot inverses.
        _ => witness::<P>(),
    }
}

/// Whether byte products of `P` convert storage words through the tables.
fn converts<const P: u64>() -> bool {
    P <= 251 && Fp::<P>::one().raw_storage() != 1
}

/// The table the ordinary routes of `exercise` read on this build and host.
/// Byte products convert storage words through the small-prime tables unless
/// the Montgomery scale is one. Panel elimination reads the pivot inverses.
fn witness<const P: u64>() -> Option<TableKind> {
    let lane = Fp::<P>::simd_ple_panel_lane(Gf256Product::Automatic, None);
    match P {
        3..=251 => (converts::<P>() || lane.is_some()).then_some(SmallPrime),
        _ => (lane == Some(PlePanelLane::U16)).then_some(MediumInverse),
    }
}

// Two nonzero residues for every prime from 3.
const fn inputs<const P: u64>() -> [u64; 2] {
    [2, P - 2]
}

fn case<const P: u64, M: ResourceMarker>(check: &impl Check) {
    check.run(
        M::POLICY,
        inputs::<P>().map(Fp::<P, M>::new),
        |x| x.value(),
        witness::<P>(),
    );
}

impl<const P: u64> Family for Fp<P> {
    fn visit(&self, check: &impl Check) {
        case::<P, Prohibit>(check);
        case::<P, Ordinary>(check);
        case::<P, Prepare>(check);
    }
}

fn laws<const P: u64, M: ResourceMarker>() {
    take_table_observations();
    let strategy = fp_strategy::<P>().prop_map(<Fp<P> as Rebound<M>>::rebound);
    test_const_field_axioms(strategy.boxed(), P);
    if M::POLICY == ResourcePolicy::Prohibit {
        assert_eq!(take_table_observations(), TableObservations::default());
    }
}

// Elimination and scaling of a 65 × 65 upper bidiagonal matrix cross a word
// boundary.
fn eliminate<const P: u64, M: ResourceMarker>() {
    let n = 65;
    let mut a = FieldMatrix::new(n, n, Fp::<P, M>::zero());
    for i in 0..n {
        a.set(i, i, Fp::new(2));
        if i + 1 < n {
            a.set(i, i + 1, Fp::new(3));
        }
    }
    let inverse = a.inv().unwrap();
    assert_eq!(gemm(&a, &inverse), FieldMatrix::identity(n));
    let doubled = FieldMatrix::eval(Fp::<P, M>::new(2) * &a);
    assert_eq!(doubled, FieldMatrix::eval(&a + &a));
}

/// A worker that did not build the table reads it once per request and never
/// probes, builds or locks in steady state. Prohibit reads nothing.
fn worker<const P: u64>() {
    take_table_observations();
    for _ in 0..2 {
        Fp::<P>::one().prepare_resources();
        Fp::<P, Prepare>::one().prepare_resources();
    }
    let counts = take_table_observations();
    match prepared::<P>() {
        Some(kind) => {
            assert_eq!(
                counts[kind],
                TableCounts {
                    published: 4,
                    ..Default::default()
                }
            );
        }
        None => assert_eq!(counts, TableObservations::default()),
    }
    eliminate::<P, Ordinary>();
    eliminate::<P, Prepare>();
    let warm = take_table_observations();
    for kind in [SmallPrime, MediumInverse] {
        let TableCounts {
            slow, build, lock, ..
        } = warm[kind];
        assert_eq!((slow, build, lock), (0, 0, 0), "{kind:?}");
    }
    Fp::<P, Prohibit>::one().prepare_resources();
    eliminate::<P, Prohibit>();
    assert_eq!(take_table_observations(), TableObservations::default());
}

/// Operations that `exercise` does not send through a policy-gated route.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reach {
    /// 512 output columns select the `f64` cascade for a medium prime.
    WideProduct,
    SkinnyProduct,
    /// One product packs the matrix and the vector.
    Matvec,
    /// Repeated products by a packed matrix, and basis reduction.
    Minpoly,
    /// A derogatory matrix also builds packed chain polynomials.
    Charpoly,
    Frobenius,
}

/// Passes each operation over the field of `v` to `run`, which decides how to
/// execute it.
fn reach<F: FiniteField>(
    v: impl Fn(u64) -> F,
    encode: fn(&F) -> u64,
    mut run: impl FnMut(Reach, &(dyn Fn() -> Vec<u64> + Sync)),
) {
    let matrix = |m: usize, n: usize| {
        let entries: Vec<_> = (0..m * n).map(|i| v((i * i + 3 * i + 1) as u64)).collect();
        FieldMatrix::from_row_major(m, n, entries.into())
    };
    let all = |values: &[F]| values.iter().map(encode).collect::<Vec<_>>();
    let (a, b) = (matrix(2, 3), matrix(3, 512));
    run(Reach::WideProduct, &|| all(gemm(&a, &b).as_data_slice()));
    let (a, b) = (matrix(17, 129), matrix(129, 19));
    run(Reach::SkinnyProduct, &|| all(gemm(&a, &b).as_data_slice()));
    let (a, x) = (
        matrix(2, 65),
        FieldVec::from(matrix(65, 1).as_data_slice().to_vec()),
    );
    run(Reach::Matvec, &|| all(a.matvec(&x).as_slice()));

    // Two equal blocks give a minimal polynomial below the order.
    let block = matrix(4, 4);
    let mut a = FieldMatrix::new(8, 8, v(0));
    for (i, j) in (0..4).flat_map(|i| (0..4).map(move |j| (i, j))) {
        for offset in [0, 4] {
            a.set(offset + i, offset + j, block.get(i, j));
        }
    }
    run(Reach::Minpoly, &|| a.minpoly().iter().map(encode).collect());
    run(Reach::Charpoly, &|| {
        a.charpoly().iter().map(encode).collect()
    });
    run(Reach::Frobenius, &|| {
        let (p, f) = a.frobenius_form();
        [all(p.as_data_slice()), all(f.as_data_slice())].concat()
    });
}

/// Every read of `counts` is a warm registry read of `kind`.
fn assert_warm(counts: TableObservations, kind: Option<TableKind>, context: impl std::fmt::Debug) {
    let Some(kind) = kind else {
        assert_eq!(counts, TableObservations::default(), "{context:?}");
        return;
    };
    for other in KINDS {
        let published = if other == kind {
            counts[kind].published
        } else {
            0
        };
        let expected = TableCounts {
            published,
            ..Default::default()
        };
        assert_eq!(counts[other], expected, "{context:?}, {other:?}");
    }
    assert!(counts[kind].published > 0, "{context:?}");
}

/// Runs `reach` against the table-free oracle. An admitted byte prime must
/// read its tables on each route that has a kernel, and no other prime reads
/// any.
fn check_reach<const P: u64, M: ResourceMarker>(pool: &ThreadPool) {
    let mut expected = Vec::new();
    let oracle = |v| RuntimePrime::new(P, v).unwrap();
    reach(oracle, |v| v.value(), |_, op| expected.push(op()));
    let mut expected = expected.into_iter();
    let admitted = P <= 251 && M::POLICY != ResourcePolicy::Prohibit;
    let kernel = maybe_fp_small().is_some();
    reach(
        Fp::<P, M>::new,
        |v| v.value(),
        |route, op| {
            let ((actual, _gemm), counts) = operations::observe(pool, || observe_gemm(op));
            assert_eq!(
                actual,
                expected.next().unwrap(),
                "{:?} {route:?}",
                M::POLICY
            );
            let reads = match route {
                Reach::WideProduct | Reach::SkinnyProduct => converts::<P>(),
                Reach::Matvec | Reach::Frobenius => kernel && converts::<P>(),
                Reach::Minpoly | Reach::Charpoly => kernel,
            };
            let kind = (admitted && reads).then_some(SmallPrime);
            assert_warm(counts, kind, (M::POLICY, route));
            #[cfg(feature = "simd")]
            if route == Reach::WideProduct {
                use crate::gfp::simd_ops::PrimeGemmRoute::F64Cascade;
                let medium = (252..1 << 16).contains(&P);
                let cascade = medium && crate::simd::maybe_fp_medium_f64().is_some();
                assert_eq!(_gemm.prime_route() == Some(F64Cascade), cascade);
            }
        },
    );
    assert_eq!(expected.next(), None);
    schur_update::<P, M>(pool);
    product_batch::<P, M>(pool);
    if P > 251 {
        solve_resident::<P, M>(pool);
    }
}

/// A fused update `c ← c − a·b` of 512 columns. The `f32` tiles read the
/// tables once per update for a byte prime whose policy admits them.
fn schur_update<const P: u64, M: ResourceMarker>(pool: &ThreadPool) {
    let (m, k, n) = (8, 1, 512);
    let matrix = |m: usize, n: usize, seed: usize| {
        let entries: Vec<_> = (seed..seed + m * n)
            .map(|i| Fp::<P, M>::new((i * i + i / 3) as u64))
            .collect();
        FieldMatrix::from_row_major(m, n, entries.into())
    };
    let (a, b, c) = (matrix(m, k, 1), matrix(k, n, 5), matrix(m, n, 9));
    let ((out, used), counts) = operations::observe(pool, || {
        let mut out = c.clone();
        let used = Fp::try_simd_schur_update(
            Routes::AUTOMATIC,
            &a.submat(.., ..),
            &b.submat(.., ..),
            &mut out.submat_mut(.., ..),
            None,
        );
        (out, used)
    });
    let byte = P <= 251;
    #[cfg(feature = "simd")]
    let available = crate::simd::maybe_fp_small_f32().is_some()
        && if byte {
            maybe_fp_small().is_some()
        } else {
            P < 1 << 16 && crate::simd::maybe_fp_medium_f64().is_some()
        };
    #[cfg(not(feature = "simd"))]
    let available = false;
    assert_eq!(used, available, "{:?}", M::POLICY);
    if used {
        let mut expected = c;
        for (i, j) in (0..m).flat_map(|i| (0..n).map(move |j| (i, j))) {
            let product = (0..k).fold(Fp::zero(), |sum, t| sum + a.get(i, t) * b.get(t, j));
            expected.set(i, j, expected.get(i, j) - product);
        }
        assert_eq!(out, expected, "{:?}", M::POLICY);
    } else {
        assert_eq!(out, c, "{:?}", M::POLICY);
    }
    let reads = used && byte && M::POLICY != ResourcePolicy::Prohibit;
    assert_warm(counts, reads.then_some(SmallPrime), (M::POLICY, "Schur"));
    assert_eq!(counts[SmallPrime].published, usize::from(reads));
}

/// Products in one batch of [`observe_batch`].
const BATCH: usize = 3;

/// Compares each product with the table-free oracle and the row tasks
/// with the field's admission under the requested schedule.
fn observe_batch<const P: u64, M: ResourceMarker>(
    pool: &ThreadPool,
    parts: Option<&mut [ProductParts]>,
    schedule: BytePrimeBatch,
) -> TableObservations {
    fn operands<F: FiniteField>(v: impl Fn(u64) -> F) -> Vec<[FieldMatrix<F>; 2]> {
        let (k, n) = (64, 65);
        let m = crate::tuning::host_caches().l2.div_ceil(k * n);
        let matrix = |m: usize, n: usize, seed: usize| {
            let entries: Vec<_> = (seed..seed + m * n)
                .map(|i| v((i * i + i / 3) as u64))
                .collect();
            FieldMatrix::from_row_major(m, n, entries.into())
        };
        (0..BATCH)
            .map(|s| [matrix(m, k, s + 1), matrix(k, n, s + 5)])
            .collect()
    }
    assert_eq!(pool.current_num_threads(), 2);
    let elements = operands(Fp::<P, M>::new);
    let mut pairs: Vec<_> = elements
        .iter()
        .map(|[a, b]| PanelProduct::new(a, b))
        .collect();
    let batch = Fp::<P, M>::CONCURRENT_PANEL_PRODUCTS.expect("prime batch hook");
    let ((products, _gemm), counts) = operations::observe(pool, || {
        let routes = Routes::AUTOMATIC.with_byte_prime_batch(schedule);
        observe_gemm(|| batch(routes, &mut pairs, true, parts))
    });
    assert_eq!(products.len(), BATCH);
    let oracle = operands(|v| RuntimePrime::new(P, v).unwrap());
    for (product, [a, b]) in products.iter().zip(&oracle) {
        let actual = product.as_data_slice().iter().map(|x| x.value());
        let expected = gemm(a, b);
        let expected = expected.as_data_slice().iter().map(|x| x.value());
        assert!(actual.eq(expected), "{:?}", M::POLICY);
    }
    #[cfg(feature = "simd")]
    {
        use crate::gfp::simd_ops::PrimeGemmRoute::{ByteLaneBaseline, ScalarByte};
        let [a, b] = &elements[0];
        let (m, k, n) = (a.rows(), a.cols(), b.cols());
        let route = reference::prime_gemm_route::<Fp<P, M>>(Routes::AUTOMATIC, m, k, n);
        let byte = matches!(route, ByteLaneBaseline | ScalarByte);
        assert_eq!(byte, P <= 251, "{:?}", M::POLICY);
        let tasks = (byte && schedule == BytePrimeBatch::SplitRows).then_some(2);
        assert_eq!(_gemm.base_row_tasks(), tasks, "{:?}", M::POLICY);
    }
    counts
}

/// A warm batch with admitted conversion tables reads them once per product on both
/// schedules, with and without lent buffers.
fn product_batch<const P: u64, M: ResourceMarker>(pool: &ThreadPool) {
    let reads = converts::<P>() && M::POLICY != ResourcePolicy::Prohibit;
    let mut parts: Vec<_> = (0..BATCH).map(|_| ProductParts::default()).collect();
    for lent in [false, true] {
        for schedule in [BytePrimeBatch::Automatic, BytePrimeBatch::SplitRows] {
            let counts = observe_batch::<P, M>(pool, lent.then_some(&mut parts[..]), schedule);
            assert_warm(counts, reads.then_some(SmallPrime), (M::POLICY, schedule));
            assert_eq!(counts[SmallPrime].published, if reads { BATCH } else { 0 });
        }
    }
}

/// A batch as the first table use of the process builds the tables once,
/// whichever of its tasks probe the empty slot.
fn first_batch<const P: u64, M: ResourceMarker>() {
    assert!(converts::<P>());
    let pool = || ThreadPoolBuilder::new().num_threads(2).build().unwrap();
    product_batch::<P, Prohibit>(&pool());
    let counts = observe_batch::<P, M>(&pool(), None, BytePrimeBatch::SplitRows);
    let TableCounts { slow, lock, .. } = counts[SmallPrime];
    assert!((1..=BATCH).contains(&slow), "{slow} probes");
    // A task may find the tables published between its probe and its request.
    assert!((1..=slow).contains(&lock), "{lock} locks");
    for kind in KINDS {
        let expected = if kind == SmallPrime {
            TableCounts {
                published: BATCH,
                slow,
                build: 1,
                lock,
                ..Default::default()
            }
        } else {
            TableCounts::default()
        };
        assert_eq!(counts[kind], expected, "{kind:?}");
    }
    let fresh = pool();
    product_batch::<P, Prohibit>(&fresh);
    product_batch::<P, M>(&fresh);
}

/// Order 512 selects resident prime factors, which read the pivot inverses of
/// a medium prime once. Word elimination reads them once per panel.
fn solve_resident<const P: u64, M: ResourceMarker>(pool: &ThreadPool) {
    let n = 512;
    let v = Fp::<P, M>::new;
    let mut a = FieldMatrix::new(n, n, v(0));
    for i in 0..n {
        a.set(i, i, v(2));
        a.set(i, n - 1 - i, v(3));
    }
    let x: FieldVec<_> = (0..n as u64).map(v).collect();
    let b = a.matvec(&x);
    let (solution, counts) = operations::observe(pool, || a.solve(&b));
    assert_eq!(solution, Some(x), "{:?}", M::POLICY);
    let kind = witness::<P>().filter(|_| M::POLICY != ResourcePolicy::Prohibit);
    assert_warm(counts, kind, (M::POLICY, "resident factors"));
    if kind.is_some() {
        assert_eq!(counts[MediumInverse].published, 1);
    }
}

/// Packed handles bind any conversion tables at construction. Prohibit
/// performs the same operations without binding tables.
fn packed_handles<const P: u64, M: ResourceMarker>() {
    let v = Fp::<P, M>::new;
    let available = maybe_fp_small().is_some();
    let binds = available && M::POLICY != ResourcePolicy::Prohibit;
    let bound = |reads: bool, name: &str| {
        let counts = take_table_observations();
        assert_warm(counts, reads.then_some(SmallPrime), (M::POLICY, name));
        assert_eq!(counts[SmallPrime].published, usize::from(reads), "{name}");
    };
    take_table_observations();

    let matvec = Fp::<P, M>::try_prepack_matvec(&[v(1), v(2)], 1, 2);
    assert_eq!(matvec.is_some(), available);
    if let Some(matvec) = matvec {
        for x in [1, 2] {
            let mut out = [v(0)];
            matvec.matvec(&[v(x), v(1)], &mut out);
            assert_eq!(out, [v(x + 2)]);
        }
    }
    bound(binds && converts::<P>(), "matvec");

    let basis = Fp::<P, M>::try_make_basis_reducer(Routes::AUTOMATIC, 2);
    assert_eq!(basis.is_some(), available);
    if let Some(mut basis) = basis {
        basis.push_col_with_pivot_row(&[v(2), v(1)], 0);
        // (1, 1) − ½ (2, 1) = (0, ½).
        let half = v(P.div_ceil(2));
        let (residual, coeffs) = basis.reduce(&[v(1), v(1)], &[0]);
        assert_eq!((residual, coeffs), (vec![v(0), half], vec![half]));
    }
    bound(binds, "basis");

    assert_eq!(Fp::<P, M>::chain_poly_arith_available(), available);
    let chain = Fp::<P, M>::try_make_chain_poly_arith(Routes::AUTOMATIC, 2);
    assert_eq!(chain.is_some(), available);
    if let Some(mut chain) = chain {
        chain.push_one();
        let mut buf = chain.alloc_buf(2);
        chain.shift_x_last_into(&mut buf);
        chain.sub_scaled_into(&mut buf, &v(2), 0);
        let poly = chain.finish_buf(&buf, &v(0));
        assert_eq!(poly.into_coefficients(), [v(P - 2), v(1)]);
    }
    bound(binds, "chain polynomials");
}

fn shared<const P: u64>() {
    let pool = ThreadPoolBuilder::new().num_threads(2).build().unwrap();
    let oracle = |v| RuntimePrime::new(P, v).unwrap();
    let expected = pool.install(|| operations::exercise(inputs::<P>().map(oracle), |v| v.value()));
    let operations = Operations {
        pool: &pool,
        orders: &operations::DEFAULT_ORDERS,
        expected: &expected,
    };
    let prohibited = || {
        case::<P, Prohibit>(&operations);
        pool.broadcast(|_| {
            take_table_observations();
            Fp::<P, Prohibit>::one().prepare_resources();
            eliminate::<P, Prohibit>();
            laws::<P, Prohibit>();
            assert_eq!(take_table_observations(), TableObservations::default());
            if P <= 251 {
                packed_handles::<P, Prohibit>();
            }
        });
        check_reach::<P, Prohibit>(&pool);
    };
    prohibited();
    // Each case runs in its own process, so this thread builds the table.
    let _owner = std::thread::spawn(|| {
        let a = Fp::<P, Prepare>::one();
        assert_eq!(a.resource_policy(), ResourcePolicy::Prepare);
        assert_eq!(take_table_observations(), TableObservations::default());
        a.prepare_resources();
        let counts = take_table_observations();
        for kind in KINDS {
            let built = TableCounts {
                published: 1,
                slow: 1,
                build: 1,
                lock: 1,
                ..Default::default()
            };
            let expected = if prepared::<P>() == Some(kind) {
                built
            } else {
                TableCounts::default()
            };
            assert_eq!(counts[kind], expected, "{kind:?}");
        }
        a
    })
    .join()
    .unwrap();
    prohibited();

    pool.broadcast(|_| {
        worker::<P>();
        if P <= 251 {
            packed_handles::<P, Ordinary>();
            packed_handles::<P, Prepare>();
        }
    });
    check_reach::<P, Ordinary>(&pool);
    check_reach::<P, Prepare>(&pool);
    laws::<P, Ordinary>();
    laws::<P, Prepare>();

    let family = Fp::<P>::one();
    family.visit(&operations);
    drop(pool);
    let serial = ThreadPoolBuilder::new().num_threads(1).build().unwrap();
    family.visit(&Operations {
        pool: &serial,
        orders: &operations::DEFAULT_ORDERS,
        expected: &expected,
    });
}

// z² = y and y³ = 3 over the seven-element field give z⁶ = 3.
pub(super) struct Cubic<M>(PhantomData<M>);
impl<M: ResourceMarker> ExtConfig for Cubic<M> {
    type BaseField = Fp<7, M>;
    const NON_RESIDUE: Fp<7, M> = Fp::new(3);
}

struct Sextic<M>(PhantomData<M>);
impl<M: ResourceMarker> ExtConfig for Sextic<M> {
    type BaseField = CubicExt<Cubic<M>>;
    const NON_RESIDUE: Self::BaseField = CubicExt::new(Fp::new(0), Fp::new(1), Fp::new(0));
    fn quadratic_flat(
        shape: FlatShape,
    ) -> Option<FlatPresentation<QuadraticExt<Self>, impl FiniteField>> {
        let generator = QuadraticExt::new(CubicExt::zero(), CubicExt::one());
        ConstQuotient::<6, Flat<M>>::for_tower(shape, generator)
    }
}

// The compiled carrier takes the marker of the tower's prime.
struct Flat<M>(PhantomData<M>);
impl<M: ResourceMarker> ConstQuotientConfig<6> for Flat<M> {
    type BaseField = Fp<7, M>;
    const MODULUS: [Fp<7, M>; 6] = {
        let mut modulus = [Fp::new(0); 6];
        modulus[0] = Fp::new(4);
        modulus
    };
}

// t² − (1 + z) over the sextic field, a quotient above two binomial levels.
// The norm of 1 + z to the prime field is 1 − 3 = 5, a non-square.
struct Quotient<M>(PhantomData<M>);
impl<M: ResourceMarker> ConstQuotientConfig<2> for Quotient<M> {
    type BaseField = QuadraticExt<Sextic<M>>;
    const MODULUS: [Self::BaseField; 2] = [
        QuadraticExt::new(
            CubicExt::new(Fp::new(6), Fp::new(0), Fp::new(0)),
            CubicExt::new(Fp::new(6), Fp::new(0), Fp::new(0)),
        ),
        QuadraticExt::new(
            CubicExt::new(Fp::new(0), Fp::new(0), Fp::new(0)),
            CubicExt::new(Fp::new(0), Fp::new(0), Fp::new(0)),
        ),
    ];
}

/// Every level reports the policy of the prime, and rebinding keeps the value.
fn composite_policy<M: ResourceMarker>() {
    fn check<F: ConstField>(policy: ResourcePolicy) {
        let v = F::one() + F::one();
        assert_eq!(v.resource_policy(), policy);
        assert_eq!(F::zero().resource_policy(), policy);
        let rebound = v.rebind_like(&F::one());
        assert_eq!((rebound, rebound.resource_policy()), (v, policy));
    }
    check::<CubicExt<Cubic<M>>>(M::POLICY);
    check::<QuadraticExt<Sextic<M>>>(M::POLICY);
    check::<ConstQuotient<2, Quotient<M>>>(M::POLICY);
    assert!(ConstQuotient::<2, Quotient<M>>::extension().is_ok());
}

/// Returns the reference coordinates after checking the automatic and forced
/// flat products against them on each pool.
fn tower_product<M: ResourceMarker>(pools: &[ThreadPool]) -> Vec<u64> {
    type Tower<M> = QuadraticExt<Sextic<M>>;
    let n = 128;
    let matrix = |seed: usize| {
        let mut digits = (seed..).map(|i| Fp::new((i * i + i / 7) as u64));
        let mut cubic = || {
            let [a, b, c] = std::array::from_fn(|_| digits.next().unwrap());
            CubicExt::new(a, b, c)
        };
        let entries: Vec<_> = (0..n * n)
            .map(|_| Tower::<M>::new(cubic(), cubic()))
            .collect();
        FieldMatrix::from_row_major(n, n, entries.into())
    };
    let (a, b) = (matrix(1), matrix(5));
    let expected = gemm_with_panel_threshold(&a, &b, PanelThreshold::Generic);
    let admitted = M::POLICY != ResourcePolicy::Prohibit;
    let choices = [
        Routes::AUTOMATIC,
        Routes::AUTOMATIC.with_tower(TowerPresentation::Flat),
    ];
    for (pool, routes) in pools.iter().flat_map(|pool| choices.map(|r| (pool, r))) {
        let ((product, flat), counts) = operations::observe(pool, || {
            let flat = Tower::<M>::flat_presentation(FlatShape::gemm(routes, n, n, n)).is_some();
            (reference::gemm(routes, &a, &b), flat)
        });
        assert_eq!(product, expected, "{:?} {routes:?}", M::POLICY);
        assert!(flat, "{:?} {routes:?}", M::POLICY);
        assert_warm(counts, admitted.then_some(SmallPrime), (M::POLICY, routes));
    }
    // Keep the tower's panel loan live across changes of presentation.
    use crate::field::ple::EliminationWorkspace;
    use crate::field::winograd::{gemm_winograd_with_workspace, WinogradAdmission};
    let ((), counts) = operations::observe(&pools[0], || {
        EliminationWorkspace::with(|_, work| {
            for presentation in [
                TowerPresentation::Native,
                TowerPresentation::Flat,
                TowerPresentation::Automatic,
            ] {
                let product = gemm_winograd_with_workspace(
                    Routes::AUTOMATIC.with_tower(presentation),
                    &a,
                    &b,
                    WinogradAdmission::MinDim(n),
                    Some(work),
                );
                assert_eq!(product, expected, "{:?} {presentation:?}", M::POLICY);
            }
        });
    });
    assert_warm(counts, admitted.then_some(SmallPrime), M::POLICY);
    expected
        .as_data_slice()
        .iter()
        .flat_map(|x| [x.c0(), x.c1()])
        .flat_map(|x| [x.c0(), x.c1(), x.c2()])
        .map(|x| x.value())
        .collect()
}

/// Sparse products through the flat carrier agree with the generic dense
/// product. Only an admitted policy retains a packing of the matrix.
fn tower_sparse<M: ResourceMarker>(pool: &ThreadPool) {
    type Tower<M> = QuadraticExt<Sextic<M>>;
    let n = 65;
    let value = |seed: usize| {
        let digit = |i: usize| Fp::new((seed * (i + 2) + i) as u64);
        Tower::<M>::new(
            CubicExt::new(digit(0), digit(1), digit(2)),
            CubicExt::new(digit(3), digit(4), digit(5)),
        )
    };
    let entries = (0..4 * n).map(|k| (k / 4, (k / 4 + 7 * (k % 4)) % n, value(k)));
    let a = SpFieldMatrix::from_coo(n, n, entries.collect::<Vec<_>>());
    let b = FieldMatrix::from_row_major(n, 2, (3..2 * n + 3).map(value).collect::<Vec<_>>().into());
    let expected = gemm_with_panel_threshold(&a.to_dense(), &b, PanelThreshold::Generic);
    let admitted = M::POLICY != ResourcePolicy::Prohibit;
    for tower in [
        TowerPresentation::Flat,
        TowerPresentation::Automatic,
        TowerPresentation::Native,
    ] {
        let routes = Routes::AUTOMATIC.with_tower(tower);
        let (product, counts) = operations::observe(pool, || a.matmat_dispatch(routes, &b));
        assert_eq!(product, expected, "{:?} {tower:?}", M::POLICY);
        if !admitted {
            assert_eq!(counts, TableObservations::default(), "{tower:?}");
        }
    }
    let flat = Routes::AUTOMATIC.with_tower(TowerPresentation::Flat);
    let FlatPresentation(plan) =
        Tower::<M>::flat_presentation(FlatShape::sparse(flat, a.nnz(), n)).unwrap();
    let packed = plan.packed_csr_product(
        flat,
        &a,
        b.as_data_slice(),
        2,
        crate::reference::RowStrips::Serial,
    );
    assert_eq!(packed.is_some(), admitted, "{:?}", M::POLICY);
    if let Some(packed) = packed {
        assert_eq!(packed.as_slice(), expected.as_data_slice());
    }
}

/// Force compact interpolation independently of the automatic crossover.
fn compact_product<M: ResourceMarker>(pool: &ThreadPool) {
    use crate::field::panel_gemm::{panel_route, PanelRoute};
    let n = 17;
    let matrix = |seed: usize| {
        let digit = |i: usize| Fp::new((i * i + i / 7) as u64);
        let entries: Vec<_> = (seed..seed + n * n)
            .map(|i| CubicExt::<Cubic<M>>::new(digit(i), digit(i + 1), digit(i + 2)))
            .collect();
        FieldMatrix::from_row_major(n, n, entries.into())
    };
    let (a, b) = (matrix(1), matrix(5));
    let expected = gemm_with_panel_threshold(&a, &b, PanelThreshold::Generic);
    let threshold = PanelThreshold::EvaluationInterpolation;
    let (product, counts) = operations::observe(pool, || {
        assert!(matches!(
            panel_route(&a.get(0, 0), n, n, n, threshold),
            PanelRoute::Panels { compact: true, .. }
        ));
        gemm_with_panel_threshold(&a, &b, threshold)
    });
    assert_eq!(product, expected);
    let reads = M::POLICY != ResourcePolicy::Prohibit;
    assert_warm(counts, reads.then_some(SmallPrime), (M::POLICY, "compact"));
}

/// Every policy of a prime under two extension levels selects the flat
/// carrier, which reads the tables of the prime only when admitted.
fn nested_tower() {
    let pools = [1, 2, 4].map(|threads| {
        ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()
            .unwrap()
    });
    for pool in &pools {
        compact_product::<Prohibit>(pool);
    }
    composite_policy::<Prohibit>();
    composite_policy::<Ordinary>();
    composite_policy::<Prepare>();
    std::thread::spawn(|| Fp::<7>::one().prepare_resources())
        .join()
        .unwrap();
    let expected = tower_product::<Prohibit>(&pools);
    assert_eq!(tower_product::<Ordinary>(&pools), expected);
    assert_eq!(tower_product::<Prepare>(&pools), expected);
    for pool in &pools {
        compact_product::<Prohibit>(pool);
        compact_product::<Ordinary>(pool);
        compact_product::<Prepare>(pool);
        tower_sparse::<Prohibit>(pool);
        tower_sparse::<Ordinary>(pool);
        tower_sparse::<Prepare>(pool);
    }
}

/// `None` accepts a family without tables and rejects each kind of table
/// and each kind of access planted on a pool worker.
#[test]
fn absent_witness_rejects_every_table_access() {
    type F = Fp<1_000_003>;
    let pool = ThreadPoolBuilder::new().num_threads(1).build().unwrap();
    let expected =
        pool.install(|| operations::exercise(inputs::<1_000_003>().map(F::new), |x| x.value()));
    let operations = Operations {
        pool: &pool,
        orders: &operations::DEFAULT_ORDERS,
        expected: &expected,
    };
    let accepts = |encode: fn(&F) -> u64| {
        catch_unwind(AssertUnwindSafe(|| {
            operations.run(
                ResourcePolicy::Ordinary,
                inputs::<1_000_003>().map(F::new),
                encode,
                None,
            )
        }))
        .is_ok()
    };
    macro_rules! planted {
        ($kind:ident, $access:ident) => {
            accepts(|x| {
                $kind.record(|counts| counts.$access += 1);
                x.value()
            })
        };
    }
    assert!(accepts(|x| x.value()));
    assert!(!planted!(ByteRegistry, published));
    assert!(!planted!(ByteBinding, local));
    assert!(!planted!(QuarticSplit, build));
    assert!(!planted!(ByteDecode, slow));
    assert!(!planted!(SmallPrime, lock));
    assert!(!planted!(MediumInverse, published));
    assert!(!planted!(PackedPowers, build));
}

// Every case asserts the first publication in a process-wide registry.
support::fresh_tuning_test!(
    prime_3,
    { shared::<3>() },
    prime_251,
    { shared::<251>() },
    prime_257,
    { shared::<257>() },
    prime_65521,
    { shared::<65521>() },
    prime_above_word,
    { shared::<1_000_003>() },
    prime_first_batch_ordinary,
    { first_batch::<7, Ordinary>() },
    prime_first_batch_prepare,
    { first_batch::<251, Prepare>() },
    prime_nested_tower,
    { nested_tower() }
);

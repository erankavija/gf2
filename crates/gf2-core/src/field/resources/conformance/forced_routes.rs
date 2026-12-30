//! Reference routes under each resource policy: the algorithm that a forced
//! sparse product runs, and the admission and column block that a table
//! budget selects in sparse, dense and tower operations.

use super::extension::{element, Carrier, Quotient, RuntimeQuotient};
use super::extension_matrix::{block, runtime_quintic, sparse, Fourth, Quintic};
use super::operations::observe;
use super::{
    support, take_last_gf256_gemm_route, take_table_observations, Gf2mWide, Ordinary, Poly11b,
    Poly11d, Prepare, Prohibit, ResourceMarker, ResourcePolicy, TableCounts, TableKind,
    TableObservations,
};
use crate::field::matrix::{gemm_with_panel_threshold, FieldMatrix};
use crate::field::packed_powers::PackedPowers as Table;
use crate::field::panel_gemm::PanelThreshold;
use crate::field::ple::EliminationWorkspace;
use crate::field::sparse_matrix::log_products::{MATMAT_BLOCK, MATMUL_TABLE};
use crate::field::sparse_matrix::{
    PackedMatmulRoute, SpFieldMatrix, SparseProductPacking, MATMUL_PACKED,
};
use crate::field::{ConstField, FieldVec, FiniteField, FlatShape, PresentationCoordinates};
use crate::gf2m::Gf2mField;
use crate::gfp::Fp;
use crate::gfpn::{ConstQuotient, ConstQuotientConfig, QuadraticExt};
use crate::reference::{
    charpoly_cubic_generic, minpoly_generic, panel_gemm_axpy_into_view, trsm_lower,
    trsm_lower_blocked, trsm_upper, trsm_upper_blocked, Gf256Product, Routes, SparseForward,
    SparseProduct, TowerPresentation,
};
use crate::tuning;
use rayon::ThreadPoolBuilder;
use std::marker::PhantomData;
use TableKind::{
    ByteBinding, ByteRegistry, Convolution, DecodedPowers, MatrixLogs, PackedPowers,
    TowerConvolution, UpdateLogs,
};

/// Bytes of a packed column sum and its right-hand logarithm.
const COLUMN: usize = size_of::<u64>() + size_of::<u32>();

/// The admission rule stated for each policy: `None` declines every table,
/// otherwise the cap in bytes.
fn cap(policy: ResourcePolicy, budget: Option<usize>) -> Option<usize> {
    match (policy, budget) {
        (ResourcePolicy::Prohibit, _) => None,
        (ResourcePolicy::Prepare, None | Some(0)) => Some(usize::MAX),
        (ResourcePolicy::Ordinary, None | Some(0)) => Some(tuning::host_caches().l2),
        (_, Some(bytes)) => Some(bytes),
    }
}

/// The columns that the bytes beside a table of `table` bytes hold.
fn columns(table: usize, budget: Option<usize>, width: usize) -> usize {
    let caches = tuning::host_caches();
    let available = match budget {
        None | Some(0) if table > caches.l2 => caches.l1d,
        None | Some(0) => (caches.l2 - table).min(caches.l1d),
        Some(bytes) => (bytes - table).min(caches.l1d),
    };
    (available / COLUMN).max(1).min(width)
}

fn order<F: FiniteField>(one: &F) -> usize {
    let codec = one.presentation_coordinates().unwrap();
    codec.small_order().unwrap() as usize
}

fn read(counts: TableCounts) -> bool {
    counts != TableCounts::default()
}

/// x² + 1, irreducible for p ≡ 3 mod 4.
struct Gaussian<const P: u64, M>(PhantomData<M>);
impl<const P: u64, M: ResourceMarker> ConstQuotientConfig<2> for Gaussian<P, M> {
    type BaseField = Fp<P, M>;
    const MODULUS: [Fp<P, M>; 2] = [Fp::new(1), Fp::new(0)];
}

/// Every reader of packed powers in a sparse matrix over GF(P²), under each
/// budget beside a boundary of admission or of the column block.
fn sparse_budgets<const P: u64, M: ResourceMarker>() {
    let one = ConstQuotient::<2, Gaussian<P, M>>::one();
    let (q, policy) = (order(&one), M::POLICY);
    let table = Table::bytes(q);
    let decoded = table + (q - 1) * size_of_val(&one);
    let caches = tuning::host_caches();
    let mut budgets = vec![None, Some(0), Some(1), Some(caches.l2), Some(usize::MAX)];
    for boundary in [table, table + 2 * COLUMN, table + caches.l1d, decoded] {
        budgets.extend([boundary - 1, boundary, boundary + 1].map(Some));
    }

    let value = |k: usize| element(&one, ((k * 7919 + 5) % (q - 1) + 1) as u64);
    let entries = [(0, 0, value(1)), (0, 1, value(2)), (1, 1, value(3))];
    let a = SpFieldMatrix::from_coo(2, 2, entries);
    let dense = a.to_dense();
    // One column more than the largest block.
    let widest = caches.l1d / COLUMN + 1;
    let products = [1, 2, 3, widest].map(|width| {
        let rhs: Vec<_> = (0..2 * width).map(value).collect();
        let rhs = FieldMatrix::from_row_major(2, width, rhs.into());
        let product = gemm_with_panel_threshold(&dense, &rhs, PanelThreshold::Generic);
        (rhs, product)
    });
    let x: FieldVec<_> = vec![value(8), value(9)].into();
    let [y, transposed] = [&dense, &dense.transpose()].map(|m| {
        let x = FieldMatrix::from_row_major(2, 1, x.clone());
        let y = gemm_with_panel_threshold(m, &x, PanelThreshold::Generic);
        FieldVec::from(y.as_data_slice().to_vec())
    });
    let square = gemm_with_panel_threshold(&dense, &dense, PanelThreshold::Generic);

    // The matrix keeps its logarithms from the first admitted product on, so
    // each budget also runs after the ones before it.
    for budget in budgets {
        let routes = Routes::AUTOMATIC.with_table_budget(budget);
        let cap = cap(policy, budget);
        let admitted = cap.is_some_and(|cap| table <= cap);
        let context = format!("GF({P}²), {policy:?}, {budget:?}");
        take_table_observations();
        assert_eq!(routes.on(&a).matvec(&x), y, "{context}");
        assert_eq!(read(take_table_observations()[MatrixLogs]), admitted);
        assert_eq!(routes.on(&a).matvec_transpose(&x), transposed, "{context}");
        assert_eq!(read(take_table_observations()[MatrixLogs]), admitted);
        for (rhs, product) in &products {
            MATMAT_BLOCK.take();
            assert_eq!(routes.on(&a).matmat(rhs), *product, "{context}");
            let expected = admitted.then(|| columns(table, budget, rhs.cols()));
            assert_eq!(MATMAT_BLOCK.take(), expected, "{context}");
        }
        take_table_observations();
        let forced = routes.with_sparse_product(SparseProduct::Table);
        assert_eq!(forced.on(&a).matmul(&a).to_dense(), square, "{context}");
        let decodes = cap.is_some_and(|cap| decoded <= cap);
        let counts = take_table_observations();
        assert_eq!(
            counts[DecodedPowers].build,
            usize::from(decodes),
            "{context}"
        );
        if policy == ResourcePolicy::Prohibit {
            assert_eq!(counts, TableObservations::default(), "{context}");
        }
    }
}

fn sparse_budget_policies<const P: u64>() {
    sparse_budgets::<P, Prohibit>();
    sparse_budgets::<P, Ordinary>();
    sparse_budgets::<P, Prepare>();
    sparse_budgets::<P, Prohibit>();
}

/// Dense readers obtain the table exactly where the budget admits it, and an
/// explicit budget leaves the next structural call as it was.
fn dense_budgets<F: FiniteField>(one: &F) {
    const N: usize = 33;
    let policy = one.resource_policy();
    let table = Table::bytes(order(one));
    // Unit upper triangular plus one full row, so that pivots move.
    let mut a = FieldMatrix::new(N, N, one.zero_like());
    for i in 0..N {
        for j in i + 1..N {
            a.set(i, j, element(one, (19 * i + 7 * j) as u64 % 27));
        }
        a.set(i, i, one.clone());
    }
    let upper = a.clone();
    let lower = a.transpose();
    for j in 0..N {
        let sum = a.get(N - 1, j) + a.get(0, j);
        a.set(N - 1, j, sum);
    }
    let b = block(one, N, 5);
    let x: FieldVec<F> = (0..N).map(|i| b.get(i, 0)).collect();
    // Two equal blocks bound the degree of the minimal polynomial by half the
    // order. No projection then reaches full degree under any seed: charpoly
    // runs the cubic decomposition, and minpoly accepts its result only after
    // reducing chains against a basis. Both push a column into the reducer.
    let half = N / 2;
    let mut repeated = FieldMatrix::new(2 * half, 2 * half, one.zero_like());
    for i in 0..half {
        for j in 0..half {
            repeated.set(i, j, a.get(i, j));
            repeated.set(half + i, half + j, a.get(i, j));
        }
    }
    // The generic routes decline both table hooks.
    let small = Routes::AUTOMATIC.with_table_budget(Some(1));
    let polynomials = (
        charpoly_cubic_generic(Routes::AUTOMATIC, &repeated),
        minpoly_generic(Routes::AUTOMATIC, &repeated),
    );
    assert!(polynomials.1.degree().is_some_and(|d| d <= half));
    assert_eq!(small.on(&repeated).charpoly(), polynomials.0);
    assert_eq!(small.on(&repeated).minpoly(), polynomials.1);
    let list = |m: FieldMatrix<F>| m.as_data_slice().to_vec();
    let solved = |solve: &dyn Fn(&FieldMatrix<F>, &mut FieldMatrix<F>), t: &FieldMatrix<F>| {
        let mut out = b.clone();
        solve(t, &mut out);
        list(out)
    };
    type Run<'a, F> = (&'static str, Box<dyn Fn(Routes) -> Vec<F> + 'a>);
    let operations: Vec<Run<'_, F>> = vec![
        ("ple", Box::new(|r| list(r.on(&a).ple().into_factors().2))),
        ("rref", Box::new(|r| list(r.on(&a).rref().0))),
        (
            "rref with transform",
            Box::new(|r| list(r.on(&a).rref_with_transform().0)),
        ),
        ("inverse", Box::new(|r| list(r.on(&a).inv().unwrap()))),
        (
            "solve",
            Box::new(|r| r.on(&a).solve(&x).unwrap().as_slice().to_vec()),
        ),
        (
            "solve batch",
            Box::new(|r| list(r.on(&a).solve_batch(&b).unwrap())),
        ),
        (
            "charpoly",
            Box::new(|r| r.on(&repeated).charpoly().iter().cloned().collect()),
        ),
        (
            "minpoly",
            Box::new(|r| r.on(&repeated).minpoly().iter().cloned().collect()),
        ),
        (
            "trsm upper",
            Box::new(|r| {
                let solve = |t: &FieldMatrix<F>, b: &mut FieldMatrix<F>| {
                    trsm_upper(r, t.submat(.., ..), b.submat_mut(.., ..));
                };
                solved(&solve, &upper)
            }),
        ),
        (
            "trsm lower",
            Box::new(|r| {
                let solve = |t: &FieldMatrix<F>, b: &mut FieldMatrix<F>| {
                    trsm_lower(r, t.submat(.., ..), b.submat_mut(.., ..));
                };
                solved(&solve, &lower)
            }),
        ),
        (
            "blocked trsm upper",
            Box::new(|r| {
                let solve = |t: &FieldMatrix<F>, b: &mut FieldMatrix<F>| {
                    trsm_upper_blocked(r, t.submat(.., ..), b.submat_mut(.., ..), 8);
                };
                solved(&solve, &upper)
            }),
        ),
        (
            "blocked trsm lower",
            Box::new(|r| {
                let solve = |t: &FieldMatrix<F>, b: &mut FieldMatrix<F>| {
                    trsm_lower_blocked(r, t.submat(.., ..), b.submat_mut(.., ..), 8);
                };
                solved(&solve, &lower)
            }),
        ),
    ];
    let budgets = [1, table - 1, table, tuning::host_caches().l2, usize::MAX];
    for (name, run) in &operations {
        let observed = |routes| {
            take_table_observations();
            let values = run(routes);
            let counts = take_table_observations();
            (values, read(counts[PackedPowers]), read(counts[UpdateLogs]))
        };
        // Reads no table under any policy.
        let (expected, ..) = observed(Routes::AUTOMATIC.with_table_budget(Some(1)));
        let structural = observed(Routes::AUTOMATIC);
        assert_eq!(structural.0, expected, "{name}, {policy:?}");
        let reads = policy != ResourcePolicy::Prohibit;
        assert_eq!(structural.1, reads, "{name}, {policy:?}");
        for budget in [None, Some(0)].into_iter().chain(budgets.map(Some)) {
            let context = format!("{name}, {policy:?}, {budget:?} of {table}");
            let admitted = cap(policy, budget).is_some_and(|cap| table <= cap);
            let (values, powers, logs) = observed(Routes::AUTOMATIC.with_table_budget(budget));
            assert_eq!(values, expected, "{context}");
            assert_eq!(powers, admitted, "{context}");
            assert_eq!(logs, admitted && structural.2, "{context}");
            assert_eq!(observed(Routes::AUTOMATIC), structural, "after {context}");
        }
    }
}

/// Whether a product reads packed powers and whether a forced table product
/// decodes them. Over GF(251²) the two footprints are 1.1 and 2.1 MB, above
/// common private caches. An omitted or zero budget admits both under Prepare,
/// an explicit L2 caps Prepare as it caps Ordinary, and no budget widens
/// admission past Prohibit.
fn structural_admission_above_private_cache() {
    fn admitted<M: ResourceMarker>(budget: Option<usize>) -> [bool; 2] {
        let one = ConstQuotient::<2, Gaussian<251, M>>::one();
        let a = sparse(&one, 9);
        let b = block(&one, 9, 2);
        let routes = Routes::AUTOMATIC
            .with_table_budget(budget)
            .with_sparse_product(SparseProduct::Table);
        take_table_observations();
        routes.on(&a).matmat(&b);
        let powers = read(take_table_observations()[MatrixLogs]);
        routes.on(&a).matmul(&a);
        [powers, take_table_observations()[DecodedPowers].build == 1]
    }
    let l2 = tuning::host_caches().l2;
    let table = Table::bytes(251 * 251);
    let decoded = table + (251 * 251 - 1) * 2 * size_of::<Fp<251>>();
    let fits = [table <= l2, decoded <= l2];
    for budget in [None, Some(0)] {
        assert_eq!(admitted::<Prohibit>(budget), [false; 2]);
        assert_eq!(admitted::<Ordinary>(budget), fits);
        assert_eq!(admitted::<Prepare>(budget), [true; 2]);
    }
    assert_eq!(admitted::<Prohibit>(Some(l2)), [false; 2]);
    assert_eq!(admitted::<Ordinary>(Some(l2)), fits);
    assert_eq!(admitted::<Prepare>(Some(l2)), fits);
    assert_eq!(admitted::<Prohibit>(Some(usize::MAX)), [false; 2]);
    assert_eq!(admitted::<Ordinary>(Some(usize::MAX)), [true; 2]);
    assert_eq!(admitted::<Prepare>(Some(usize::MAX)), [true; 2]);
}

/// The elimination of a single column updates no trailing block, so its table
/// reads are the pivot inversions. A runtime pivot asks its own handle under
/// the budget of the running call.
fn runtime_pivot_budgets<M: ResourceMarker>() {
    let one = RuntimeQuotient::one::<M>();
    let table = Table::bytes(order(&one));
    let entries = (1..10).map(|k| element(&one, k)).collect::<Vec<_>>();
    let a = FieldMatrix::from_row_major(9, 1, entries.into());
    let budgets = [1, table - 1, table, usize::MAX].map(Some);
    for budget in [None, Some(0)].into_iter().chain(budgets) {
        let context = format!("{:?}, {budget:?} of {table}", M::POLICY);
        let admitted = cap(M::POLICY, budget).is_some_and(|cap| table <= cap);
        take_table_observations();
        let routes = Routes::AUTOMATIC.with_table_budget(budget);
        let (reduced, rank) = routes.on(&a).rref();
        let counts = take_table_observations();
        assert_eq!(rank, 1, "{context}");
        for i in 0..9 {
            let expected = if i == 0 { one.clone() } else { one.zero_like() };
            assert_eq!(reduced.get(i, 0), expected, "{context}, row {i}");
        }
        assert_eq!(read(counts[PackedPowers]), admitted, "{context}");
        assert_eq!(counts[UpdateLogs], TableCounts::default(), "{context}");
        // The budget ends with its call.
        a.rref();
        let after = take_table_observations()[PackedPowers];
        assert_eq!(read(after), M::POLICY != ResourcePolicy::Prohibit);
    }
}

/// The table a static field's workspace keeps between ordinary eliminations
/// serves no call with an explicit budget, and such a call leaves none.
fn explicit_budgets_and_the_retained_table() {
    type F = <Quotient as Carrier>::Element<Ordinary>;
    fn retained() -> bool {
        EliminationWorkspace::<F>::with(|_, updates| updates.buffers.powers.is_some())
    }
    let a = block(&F::one(), 17, 17);
    let run = |budget| {
        take_table_observations();
        let reduced = Routes::AUTOMATIC.with_table_budget(budget).on(&a).rref();
        let counts = take_table_observations()[PackedPowers];
        (reduced, counts, retained())
    };
    // An explicit call first, so that nothing is retained before it.
    assert!(!retained());
    let (expected, counts, kept) = run(Some(usize::MAX));
    assert!(counts.published > 0 && !kept);
    for budget in [1, usize::MAX, tuning::host_caches().l2] {
        // A later ordinary call requests the table itself and keeps it.
        let (reduced, counts, kept) = run(None);
        assert_eq!(reduced, expected);
        assert!(counts.published > 0 && kept, "{budget}");
        let (reduced, counts, kept) = run(None);
        assert_eq!(reduced, expected);
        assert!(
            counts.published == 0 && counts.local > 0 && kept,
            "{budget}"
        );
        // An explicit call after it does not reach the kept table.
        let (reduced, counts, kept) = run(Some(budget));
        assert_eq!(reduced, expected);
        if budget == 1 {
            assert_eq!(counts, TableCounts::default());
        } else {
            assert!(counts.published > 0, "{budget}");
        }
        assert!(!kept, "{budget}");
    }
}

/// An elimination above the private cache reads its table under an explicit
/// budget only, and the next one reads none.
fn dense_budget_above_private_cache() {
    let one = ConstQuotient::<2, Gaussian<251, Ordinary>>::one();
    let above = Table::bytes(order(&one)) > tuning::host_caches().l2;
    let a = block(&one, 17, 17);
    let large = Routes::AUTOMATIC.with_table_budget(Some(usize::MAX));
    let reads = |routes: Routes| {
        take_table_observations();
        let reduced = routes.on(&a).rref();
        (reduced, read(take_table_observations()[PackedPowers]))
    };
    let expected = reads(Routes::AUTOMATIC);
    assert_eq!(expected.1, !above);
    assert_eq!(reads(large), (expected.0.clone(), true));
    assert_eq!(reads(Routes::AUTOMATIC), expected);
}

/// The pricing of a flat presentation follows the budget. Between one and
/// two products per converted element, only products without a table, which
/// cost the square of the degree, repay the conversion.
fn tower_budgets<M: ResourceMarker>() {
    type Tower<M> = QuadraticExt<Fourth<M>>;
    let one = Tower::<M>::one();
    let table = Table::bytes(order(&one));
    let (products, elements) = (400, 300);
    let a = sparse(&one, 27);
    let b = block(&one, 27, 65);
    let expected = gemm_with_panel_threshold(&a.to_dense(), &b, PanelThreshold::Generic);
    let budgets = [None, Some(0), Some(1), Some(table - 1), Some(table)];
    let budgets = budgets
        .into_iter()
        .chain([Some(tuning::host_caches().l2), Some(usize::MAX)]);
    for budget in budgets {
        let routes = Routes::AUTOMATIC.with_table_budget(budget);
        let admitted = cap(M::POLICY, budget).is_some_and(|cap| table <= cap);
        let shape = FlatShape::sparse(routes, products, elements);
        let flat = Tower::<M>::flat_presentation(shape).is_some();
        assert_eq!(flat, !admitted, "{:?}, {budget:?}", M::POLICY);
        for tower in [
            TowerPresentation::Automatic,
            TowerPresentation::Native,
            TowerPresentation::Flat,
        ] {
            take_table_observations();
            let routes = routes.with_tower(tower);
            assert_eq!(routes.on(&a).matmat(&b), expected);
            let counts = take_table_observations();
            let context = format!("{:?}, {budget:?}, {tower:?}", M::POLICY);
            assert_eq!(read(counts[MatrixLogs]), admitted, "{context}");
            if admitted || M::POLICY == ResourcePolicy::Prohibit {
                assert_eq!(
                    counts[TowerConvolution],
                    TableCounts::default(),
                    "{context}"
                );
            }
        }
    }
}

/// The algorithm that served a product.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Served {
    Powers,
    Convolution,
    DecodedPowers,
    Carrier,
}

fn forward_served(policy: ResourcePolicy, route: SparseForward, run: impl FnOnce()) -> Served {
    take_table_observations();
    run();
    let counts = take_table_observations();
    if policy == ResourcePolicy::Prohibit {
        assert_eq!(counts, TableObservations::default());
    }
    if route == SparseForward::Native {
        assert_eq!(counts[Convolution], TableCounts::default());
        assert_eq!(counts[TowerConvolution], TableCounts::default());
    }
    // A cold slot can lock to remember that a packing is unavailable.
    let used = |kind| counts[kind].build + counts[kind].local > 0;
    match (
        used(MatrixLogs),
        used(Convolution) || used(TowerConvolution),
    ) {
        (true, false) => Served::Powers,
        (false, true) => Served::Convolution,
        (false, false) => Served::Carrier,
        (true, true) => panic!("two packings: {counts:?}"),
    }
}

fn matmul_served(run: impl FnOnce()) -> Served {
    MATMUL_PACKED.take();
    MATMUL_TABLE.take();
    run();
    match (MATMUL_PACKED.take(), MATMUL_TABLE.take()) {
        (Some(PackedMatmulRoute::Powers), false) => Served::Powers,
        (Some(PackedMatmulRoute::Convolution), false) => Served::Convolution,
        (None, true) => Served::DecodedPowers,
        (None, false) => Served::Carrier,
        both => panic!("two routes: {both:?}"),
    }
}

/// Every combination of a packing switch, a product route and a table cap,
/// expressed by reference routes. `tower` states the presentation where the
/// field has two: a tower convolves in flat coordinates only, and its flat
/// matvec has no table route.
fn switch_combinations<F: FiniteField>(one: &F, tower: TowerPresentation, is_tower: bool) {
    const N: usize = 81;
    let policy = one.resource_policy();
    let q = order(one);
    let table = Table::bytes(q);
    let decoded = table + (q - 1) * size_of::<F>();
    let native_tower = is_tower && tower == TowerPresentation::Native;
    let flat_tower = is_tower && !native_tower;
    let a = sparse(one, N);
    let dense = a.to_dense();
    let b = block(one, N, 3);
    let x: FieldVec<F> = (0..N).map(|i| b.get(i, 0)).collect();
    let generic =
        |m: &FieldMatrix<F>| gemm_with_panel_threshold(&dense, m, PanelThreshold::Generic);
    let (forward, square) = (generic(&b), generic(&dense));
    let y: FieldVec<F> = (0..N).map(|i| forward.get(i, 0)).collect();

    let mut served = Vec::new();
    let caps = [
        None,
        Some(1),
        Some(table - 1),
        Some(table),
        Some(decoded - 1),
    ];
    for budget in caps.into_iter().chain([Some(decoded), Some(usize::MAX)]) {
        let cap = cap(policy, budget);
        let powers = cap.is_some_and(|cap| table <= cap);
        // Carriers that own heap storage decode no table.
        let decodes = cap.is_some_and(|cap| decoded <= cap) && !std::mem::needs_drop::<F>();
        for packs in [true, false] {
            // Packed halves are retained, which Prohibit excludes.
            let convolves = packs && !native_tower && policy != ResourcePolicy::Prohibit;
            let route = if packs {
                SparseForward::Automatic
            } else {
                SparseForward::Native
            };
            let routes = Routes::AUTOMATIC
                .with_tower(tower)
                .with_table_budget(budget)
                .with_sparse_forward(route);
            let context = format!("{policy:?}, {tower:?}, {budget:?}, {route:?}");
            let without_powers = if convolves {
                Served::Convolution
            } else {
                Served::Carrier
            };
            let expected = if powers {
                Served::Powers
            } else {
                without_powers
            };
            let matmat = forward_served(policy, route, || {
                assert_eq!(routes.on(&a).matmat(&b), forward)
            });
            assert_eq!(matmat, expected, "matmat, {context}");
            let matvec = forward_served(policy, route, || assert_eq!(routes.on(&a).matvec(&x), y));
            let expected = if flat_tower && powers {
                Served::Carrier
            } else {
                expected
            };
            assert_eq!(matvec, expected, "matvec, {context}");
            served.push(matmat);

            for product in [
                SparseProduct::Automatic,
                SparseProduct::Table,
                SparseProduct::Carrier,
            ] {
                let forced = match product {
                    SparseProduct::Automatic if !packs => SparseProduct::Unpacked,
                    product => product,
                };
                let table = if decodes {
                    Served::DecodedPowers
                } else {
                    Served::Carrier
                };
                // The operands repay their logarithms and one period.
                let expected = match forced {
                    SparseProduct::Automatic if !native_tower && powers => Served::Powers,
                    // Bounded convolution keeps nothing, so Prohibit admits it.
                    SparseProduct::Automatic if !native_tower => Served::Convolution,
                    SparseProduct::Carrier => Served::Carrier,
                    _ => table,
                };
                let actual = matmul_served(|| {
                    let c = routes.with_sparse_product(forced).on(&a).matmul(&a);
                    assert_eq!(c.to_dense(), square);
                });
                assert_eq!(actual, expected, "{forced:?}, {context}");
                served.push(actual);
            }
        }
    }
    // The cases reach each algorithm that the presentation and policy have.
    let reached = |kind| served.contains(&kind);
    let tables = policy != ResourcePolicy::Prohibit;
    assert!(reached(Served::Carrier));
    assert_eq!(reached(Served::Powers), tables);
    assert_eq!(reached(Served::Convolution), !native_tower);
    let decodes = tables && !std::mem::needs_drop::<F>();
    assert_eq!(reached(Served::DecodedPowers), decodes);
}

fn switch_policies<M: ResourceMarker>() {
    let automatic = TowerPresentation::Automatic;
    switch_combinations(&ConstQuotient::<5, Quintic<M>>::one(), automatic, false);
    switch_combinations(&runtime_quintic::<M>(), automatic, false);
    let tower = QuadraticExt::<Fourth<M>>::one();
    switch_combinations(&tower, TowerPresentation::Native, true);
    switch_combinations(&tower, TowerPresentation::Flat, true);
}

/// The native tower has a nonprime base. Its first request caches the
/// refusal without building or reading any convolution packing.
fn native_tower_refusal() {
    let one = QuadraticExt::<Fourth<Ordinary>>::one();
    let a = sparse(&one, 27);
    let b = block(&one, 27, 3);
    let expected = gemm_with_panel_threshold(&a.to_dense(), &b, PanelThreshold::Generic);
    let routes = Routes::AUTOMATIC
        .with_tower(TowerPresentation::Native)
        .with_table_budget(Some(1));
    let native = (SparseProductPacking::Native, 0);
    assert_eq!(a.product_packing(), native);
    for cold in [true, false] {
        take_table_observations();
        assert_eq!(routes.on(&a).matmat(&b), expected);
        let counts = take_table_observations();
        let lock = counts[Convolution].lock;
        assert_eq!(lock > 0, cold);
        assert_eq!(
            counts[Convolution],
            TableCounts {
                lock,
                ..Default::default()
            }
        );
        assert_eq!(counts[MatrixLogs], TableCounts::default());
        assert_eq!(counts[TowerConvolution], TableCounts::default());
        assert_eq!(a.product_packing(), native);
    }
}

/// A prepared matrix holds logarithms. A product whose budget excludes them
/// builds the convolution packing on demand and keeps both.
fn prepared_matrix_under_a_budget() {
    let mut a = sparse(&ConstQuotient::<5, Quintic<Ordinary>>::one(), 27);
    let b = block(&ConstQuotient::one(), 27, 3);
    let expected = a.matmat(&b);
    a.prepare_resources();
    let small = Routes::AUTOMATIC.with_table_budget(Some(1));
    for (routes, kind, build) in [
        (small, Convolution, 1),
        (small, Convolution, 0),
        (Routes::AUTOMATIC, MatrixLogs, 0),
    ] {
        take_table_observations();
        assert_eq!(routes.on(&a).matmat(&b), expected);
        let counts = take_table_observations();
        assert!(read(counts[kind]));
        assert_eq!(counts[kind].build, build);
    }
}

/// The carriers, order and routes of the classical GF(2⁸) probe in
/// `experiments/gf256-baselines`. Its eliminations request no packed powers
/// under structural admission and keep the byte tables that the classical
/// Schur update reads.
fn classical_probe_reads_no_packed_powers() {
    const ORDER: usize = 96;
    fn eliminations<F: FiniteField>(value: impl Fn(u64) -> F) -> TableObservations {
        let half = std::num::NonZeroUsize::new(ORDER / 2).unwrap();
        let routes = Routes::AUTOMATIC.with_ple(
            crate::reference::PleShape::AUTOMATIC
                .with_panel_base(crate::reference::Extent::Exactly(half))
                .with_byte_lane(crate::reference::BytePanelLane::MaxCols(half)),
        );
        // The product of a unit lower and a unit upper triangle.
        let mut state = 0x9eed_0011;
        let [lower, upper] = [true, false].map(|lower| {
            let mut m = FieldMatrix::new(ORDER, ORDER, value(0));
            for i in 0..ORDER {
                for j in 0..ORDER {
                    if (j < i) == lower && i != j {
                        m.set(i, j, value(crate::rng::splitmix64(&mut state) & 0xff));
                    }
                }
                m.set(i, i, value(1));
            }
            m
        });
        let a = gemm_with_panel_threshold(&lower, &upper, PanelThreshold::Generic);
        let mut total = TableObservations::default();
        for cols in [1, 16] {
            let entries =
                (0..ORDER * cols).map(|_| value(crate::rng::splitmix64(&mut state) & 0xff));
            let x = FieldMatrix::from_row_major(ORDER, cols, entries.collect::<Vec<_>>().into());
            let b = gemm_with_panel_threshold(&a, &x, PanelThreshold::Generic);
            for (product, classical) in [
                (Gf256Product::PerCell, false),
                (Gf256Product::Classical, true),
            ] {
                let routes = routes.with_gf256_product(product);
                take_last_gf256_gemm_route();
                take_table_observations();
                assert_eq!(routes.on(&a).ple().rank(), ORDER);
                assert_eq!(take_last_gf256_gemm_route().is_some(), classical);
                assert_eq!(routes.on(&a).solve_batch(&b).as_ref(), Some(&x));
                let mut out = x.clone();
                panel_gemm_axpy_into_view(
                    routes,
                    value(1),
                    &a.submat(.., ..),
                    &x.submat(.., ..),
                    value(0),
                    out.submat_mut(.., ..),
                    PanelThreshold::Structural,
                );
                assert_eq!(out, b);
                total = total + take_table_observations();
            }
        }
        total
    }
    fn check<F: FiniteField>(value: impl Fn(u64) -> F) {
        let counts = eliminations(value);
        for kind in [PackedPowers, UpdateLogs] {
            assert_eq!(counts[kind], TableCounts::default(), "{kind:?}");
        }
        assert!(read(counts[ByteRegistry]) || read(counts[ByteBinding]));
    }
    for modulus in [0x11b, 0x11d] {
        let field = Gf2mField::new(8, modulus);
        check(|v| field.element(v));
    }
    check(Gf2mWide::<1, Poly11b>::from_u64);
    check(Gf2mWide::<1, Poly11d>::from_u64);

    // The same observation sees the table of an extension that has one.
    let a = block(&<Quotient as Carrier>::one::<Ordinary>(), 9, 9);
    take_table_observations();
    a.ple();
    assert!(read(take_table_observations()[PackedPowers]));
}

fn dense_policies<C: Carrier>() {
    // Observations of nested products reach this thread through the pool.
    let pool = ThreadPoolBuilder::new().num_threads(1).build().unwrap();
    observe(&pool, || dense_budgets(&C::one::<Prohibit>()));
    observe(&pool, || dense_budgets(&C::one::<Ordinary>()));
    observe(&pool, || dense_budgets(&C::one::<Prepare>()));
}

support::fresh_tuning_test!(
    routes_sparse_budgets,
    {
        // Small and near the maximum eligible order. The reference caps
        // exercise exact-fit and L1d boundaries on every host.
        sparse_budget_policies::<7>();
        sparse_budget_policies::<251>();
    },
    routes_dense_budgets_static,
    { dense_policies::<Quotient>() },
    routes_dense_budgets_runtime,
    { dense_policies::<RuntimeQuotient>() },
    routes_dense_budget_above_private_cache,
    { dense_budget_above_private_cache() },
    routes_structural_admission_above_private_cache,
    { structural_admission_above_private_cache() },
    routes_explicit_budgets_and_the_retained_table,
    { explicit_budgets_and_the_retained_table() },
    routes_runtime_pivot_budgets,
    {
        runtime_pivot_budgets::<Ordinary>();
        runtime_pivot_budgets::<Prepare>();
        runtime_pivot_budgets::<Prohibit>();
    },
    routes_tower_budgets,
    {
        tower_budgets::<Prohibit>();
        tower_budgets::<Ordinary>();
        tower_budgets::<Prepare>();
    },
    routes_switch_combinations_prohibit,
    { switch_policies::<Prohibit>() },
    routes_switch_combinations_ordinary,
    { switch_policies::<Ordinary>() },
    routes_switch_combinations_prepare,
    { switch_policies::<Prepare>() },
    routes_native_tower_refusal,
    { native_tower_refusal() },
    routes_prepared_matrix_under_a_budget,
    { prepared_matrix_under_a_budget() },
    routes_classical_probe_reads_no_packed_powers,
    { classical_probe_reads_no_packed_powers() }
);

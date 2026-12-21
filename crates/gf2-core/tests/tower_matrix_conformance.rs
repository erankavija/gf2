//! Transport matrix results between independently declared presentations of a tower.

use gf2_core::bench_seed::{
    field_matrix_from_seed, field_matrix_with_rank_from_seed, field_sparse_from_seed,
};
use gf2_core::field::matrix::{gemm, gemm_with_panel_threshold, FieldMatrix};
use gf2_core::field::panel_gemm::PanelThreshold;
use gf2_core::field::sparse_matrix::{SparseFieldMatrix, SparseProductPacking};
use gf2_core::field::{
    ConstField, FieldIdentity, FieldPoly, FieldVec, FiniteField, FlatPresentation, FlatShape,
};
use gf2_core::gfp::specialized::GoldilocksFp;
use gf2_core::gfp::Fp;
use gf2_core::gfpn::{ConstQuotient, ConstQuotientConfig, CubicExt, ExtConfig, QuadraticExt};
use gf2_core::reference::{self, PivotWindow, Routes, SparseProduct, TowerPresentation};

mod common;
#[path = "common/tower_presentations.rs"]
mod tower_presentations;
use common::Fq6Small;
use tower_presentations::*;

fn matrix<F: ConstField>(
    rows: usize,
    cols: usize,
    entry: impl Fn(usize, usize) -> F,
) -> FieldMatrix<F> {
    let mut result = FieldMatrix::new(rows, cols, F::zero());
    for i in 0..rows {
        for j in 0..cols {
            result.set(i, j, entry(i, j));
        }
    }
    result
}

fn compare<F: ConstField + FieldIdentity, T: ConstField>(routes: Routes, embed: impl Fn(F) -> T) {
    let mapped = |m: &FieldMatrix<F>| matrix(m.rows(), m.cols(), |i, j| embed(m.get(i, j)));
    let polynomial = |f: FieldPoly<F>| FieldPoly::new(f.iter().map(|&x| embed(x)).collect());
    const SIZES: [usize; 5] = [0, 1, 63, 64, 65];
    for n in SIZES {
        let a = field_matrix_from_seed(&F::zero(), 3, n, 17);
        let b = field_matrix_from_seed(&F::zero(), n, 2, 41);
        let (ta, tb) = (mapped(&a), mapped(&b));
        assert_eq!(reference::gemm(routes, &ta, &tb), mapped(&gemm(&a, &b)));
        let (s, ts) = (
            SparseFieldMatrix::from_dense(&a),
            SparseFieldMatrix::from_dense(&ta),
        );
        let x = FieldVec::from((0..n).map(|i| b.get(i, 0)).collect::<Vec<_>>());
        assert_eq!(
            routes.on(&ts).matvec(&x.map(|&v| embed(v))),
            s.matvec(&x).map(|&v| embed(v))
        );
        assert_eq!(routes.on(&ts).matmat(&tb), mapped(&s.matmat(&b)));
        let rhs = SparseFieldMatrix::from_dense(&tb);
        let product = mapped(&s.matmul(&SparseFieldMatrix::from_dense(&b)).to_dense()).to_sparse();
        let reduced = mapped(&s.rref().to_dense()).to_sparse();
        assert_eq!(routes.on(&ts).matmul(&rhs), product);
        assert_eq!(routes.on(&ts).rref(), reduced);
        for route in [
            SparseProduct::Automatic,
            SparseProduct::Table,
            SparseProduct::Carrier,
        ] {
            assert_eq!(
                routes.with_sparse_product(route).on(&ts).matmul(&rhs),
                product
            );
        }
        for window in [
            PivotWindow::Automatic,
            PivotWindow::Within(0),
            PivotWindow::Within(1),
        ] {
            assert_eq!(routes.with_pivot_window(window).on(&ts).rref(), reduced);
        }
        let (held, thold) = (a.clone().ple(), routes.on(&ta).ple());
        let (rank, tr) = (held.rank(), thold.rank());
        assert_eq!(routes.on(&ta).rank(), rank);
        let (p, l, e) = held.into_factors();
        let (tp, tl, te) = thold.into_factors();
        assert_eq!(tp.apply(&reference::gemm(routes, &tl, &te)), ta);
        assert_eq!((tp, tl, te, tr), (p, mapped(&l), mapped(&e), rank));
        let (r, rank) = a.rref();
        assert_eq!(routes.on(&ta).rref(), (mapped(&r), rank));
        let (transform, r) = a.rref_with_transform();
        let (tx, tr) = routes.on(&ta).rref_with_transform();
        assert_eq!(reference::gemm(routes, &tx, &ta), tr);
        assert_eq!((tx, tr), (mapped(&transform), mapped(&r)));
    }

    for n in SIZES {
        let a = FieldMatrix::<F>::identity(n);
        let ta = mapped(&a);
        let x = FieldVec::from(vec![F::one(); n]);
        assert_eq!(routes.on(&ta).inv(), a.inv().as_ref().map(&mapped));
        assert_eq!(
            routes.on(&ta).solve(&x.map(|&v| embed(v))),
            a.solve(&x).map(|v| v.map(|&v| embed(v)))
        );
        assert_eq!(routes.on(&ta).charpoly(), polynomial(a.charpoly()));
        assert_eq!(routes.on(&ta).minpoly(), polynomial(a.minpoly()));
    }
    let a = SparseFieldMatrix::from_triplets(1, 2, [(0, 0, T::one()), (0, 1, T::one())]);
    let b = SparseFieldMatrix::from_triplets(2, 1, [(0, 0, T::one()), (1, 0, -T::one())]);
    assert_eq!(routes.on(&a).matmul(&b), SparseFieldMatrix::zeros(1, 1));

    for rank in [2, 3] {
        let a = field_matrix_with_rank_from_seed(&F::zero(), 3, 3, rank, 23);
        let ta = mapped(&a);
        let x = FieldVec::from(a.row(1).to_vec());
        let rhs = field_matrix_from_seed(&F::zero(), 3, 2, 41);
        assert_eq!(
            routes.on(&ta).solve_batch(&mapped(&rhs)),
            a.solve_batch(&rhs).as_ref().map(&mapped)
        );
        assert_eq!(routes.on(&ta).inv(), a.inv().as_ref().map(&mapped));
        assert_eq!(
            routes.on(&ta).solve(&x.map(|&v| embed(v))),
            a.solve(&x).map(|y| y.map(|&v| embed(v)))
        );
        assert_eq!(routes.on(&ta).charpoly(), polynomial(a.charpoly()));
        assert_eq!(routes.on(&ta).minpoly(), polynomial(a.minpoly()));
    }
}

// z² = y and y³ = A give the power basis 1, z, y, zy, y², zy².
fn compare_quadratic_over_cubic<const P: u64, const A: u64>(routes: Routes) {
    compare(routes, embed_quadratic_over_cubic::<P, A>);
}

fn embed_quadratic_over_cubic<const P: u64, const A: u64>(
    x: ConstQuotient<6, Flat6<P, A>>,
) -> QuadraticExt<QuadraticOverCubic<P, A>> {
    let [a, b, c, d, e, f] = *x.coefficients();
    QuadraticExt::new(CubicExt::new(a, c, e), CubicExt::new(b, d, f))
}

fn sparse_tower_products(route: TowerPresentation) {
    let routes = Routes::AUTOMATIC.with_tower(route);
    type F = ConstQuotient<6, Flat6<31, 3>>;
    let embed = embed_quadratic_over_cubic::<31, 3>;
    let mapped = |m: &FieldMatrix<F>| matrix(m.rows(), m.cols(), |i, j| embed(m.get(i, j)));
    for weights in [vec![8; 65], vec![32; 65], vec![0, 1, 63, 64, 65, 195, 0]] {
        let n = 65.max(*weights.iter().max().unwrap());
        let a = matrix(weights.len(), n, |i, j| {
            if (i + j) % n < weights[i] {
                F::new(std::array::from_fn(|k| {
                    Fp::new(1 + ((i + 3 * j + k * k) % 30) as u64)
                }))
            } else {
                F::zero()
            }
        });
        let mv = mapped(&a).to_sparse();
        let mm = mv.clone();
        let packing = match route {
            TowerPresentation::Native => (SparseProductPacking::Native, 0),
            _ => {
                let kind = if n == 195 {
                    SparseProductPacking::MixedConvolution
                } else {
                    SparseProductPacking::Convolution
                };
                (kind, mv.nnz() * 2 * size_of::<u64>())
            }
        };
        for seed in [17, 41] {
            let b = field_matrix_from_seed(&F::zero(), n, 16, seed);
            let expected = mapped(&gemm_with_panel_threshold(&a, &b, PanelThreshold::Generic));
            let b = mapped(&b);
            let column = |m: &FieldMatrix<_>| {
                FieldVec::from((0..m.rows()).map(|i| m.get(i, 0)).collect::<Vec<_>>())
            };
            assert_eq!(routes.on(&mv).matvec(&column(&b)), column(&expected));
            assert_eq!(routes.on(&mm).matmat(&b), expected);
            assert_eq!(
                (mv.product_packing(), mm.product_packing()),
                (packing, packing)
            );
        }
    }
}

fn non_binomial_quadratic_over_quadratic(routes: Routes) {
    type T = ConstQuotient<2, Outer5>;
    type F = ConstQuotient<4, Flat5>;
    let z = T::indeterminate();
    compare(routes, |a: F| {
        a.coefficients().iter().rev().fold(T::zero(), |v, &c| {
            v * z + T::new([Y::new(c, Fp::zero()), Y::zero()])
        })
    });
}

// In Fq12Small, (z² - 1)⁶ = 3. Modulo 7 the expanded monic
// polynomial has coefficient 1 at every positive even power.
struct Flat7;
impl ConstQuotientConfig<12> for Flat7 {
    type BaseField = Fp<7>;
    const MODULUS: [Fp<7>; 12] = {
        let mut c = [Fp::new(0); 12];
        c[0] = Fp::new(5);
        let mut i = 2;
        while i < 12 {
            c[i] = Fp::new(1);
            i += 2;
        }
        c
    };
}

struct CubicOuter;
impl ExtConfig for CubicOuter {
    type BaseField = common::Fq2Small;
    const NON_RESIDUE: Self::BaseField = common::Fp7Ext6::NON_RESIDUE;
    fn cubic_flat(shape: FlatShape) -> Option<FlatPresentation<CubicExt<Self>, impl FiniteField>> {
        ConstQuotient::<6, Flat6<7, 3>>::for_tower(
            shape,
            CubicExt::new(
                Self::BaseField::zero(),
                Self::BaseField::one(),
                Self::BaseField::zero(),
            ),
        )
    }
}

fn cubic_over_quadratic(routes: Routes) {
    compare(routes, |x: ConstQuotient<6, Flat6<7, 3>>| {
        let [a, b, c, d, e, f] = *x.coefficients();
        CubicExt::<CubicOuter>::new(
            QuadraticExt::new(a, d),
            QuadraticExt::new(b, e),
            QuadraticExt::new(c, f),
        )
    });
}

struct DepthThree;
impl ExtConfig for DepthThree {
    type BaseField = Fq6Small;
    const NON_RESIDUE: Fq6Small = common::Fp7Ext12::NON_RESIDUE;
    fn quadratic_flat(
        shape: FlatShape,
    ) -> Option<FlatPresentation<QuadraticExt<Self>, impl FiniteField>> {
        let plan = ConstQuotient::<12, Flat7>::for_tower(
            shape,
            QuadraticExt::new(Fq6Small::zero(), Fq6Small::one()),
        );
        record_selection(plan.is_some());
        plan
    }
}

fn depth_three_binomial_tower(routes: Routes) {
    type Fq12Small = QuadraticExt<DepthThree>;
    type F = ConstQuotient<12, Flat7>;
    let z = Fq12Small::new(Fq6Small::zero(), Fq6Small::one());
    compare(routes, |a: F| {
        a.coefficients()
            .iter()
            .rev()
            .fold(Fq12Small::zero(), |v, c| {
                let digit = (0..c.value()).fold(Fq12Small::zero(), |s, _| s + Fq12Small::one());
                v * z + digit
            })
    });
}

struct GoldBase;
impl ExtConfig for GoldBase {
    type BaseField = GoldilocksFp;
    const NON_RESIDUE: GoldilocksFp = GoldilocksFp::new(7);
}
type GoldY = QuadraticExt<GoldBase>;
struct GoldOuter;
impl ExtConfig for GoldOuter {
    type BaseField = GoldY;
    const NON_RESIDUE: GoldY = GoldY::new(GoldilocksFp::new(0), GoldilocksFp::new(1));
}

fn goldilocks_tower_without_field_identity(routes: Routes) {
    type T = QuadraticExt<GoldOuter>;
    let z = T::new(GoldY::zero(), GoldY::one());
    let a = matrix(1, 65, |_, j| if j % 2 == 0 { z } else { T::one() });
    let b = FieldMatrix::new(65, 1, z);
    let expected = (0..65).fold(T::zero(), |s, j| s + a.get(0, j) * z);
    assert_eq!(reference::gemm(routes, &a, &b).get(0, 0), expected);
    let sparse = SparseFieldMatrix::from_dense(&a);
    assert_eq!(
        routes.on(&sparse).matvec(&FieldVec::from(vec![z; 65]))[0],
        expected
    );
}

#[path = "support/core_tuning.rs"]
mod support;
use gf2_core::tuning::{self, CoreSelectors, CoreTuning};

macro_rules! expect_route {
    ($flat:expr, $op:expr) => {{
        SELECTIONS.set((0, 0));
        let _value = $op;
        assert_eq!(
            SELECTIONS.get(),
            (1, usize::from($flat)),
            "{}",
            stringify!($op)
        );
    }};
}

fn check_entries(n: usize, flat: bool) {
    type T = QuadraticExt<QuadraticOverCubic<31, 3>>;
    let a = FieldMatrix::<T>::identity(n);
    let b = FieldVec::from(vec![T::one(); n]);
    let csr = a.to_sparse();
    expect_route!(flat, gemm(&a, &a));
    expect_route!(flat, a.clone().ple());
    expect_route!(flat, a.rank());
    expect_route!(flat, a.rref());
    expect_route!(flat, a.rref_with_transform());
    expect_route!(flat, a.inv());
    expect_route!(flat, a.solve(&b));
    expect_route!(flat, a.solve_batch(&a));
    expect_route!(flat, a.charpoly());
    expect_route!(flat, a.minpoly());
    expect_route!(flat, csr.matvec(&b));
    expect_route!(flat, csr.matmat(&a));
    expect_route!(flat, csr.matmul(&csr));
    expect_route!(flat, csr.rref());
}

fn check_reference_entries<T: ConstField>(routes: Routes, n: usize, flat: bool) {
    let a = FieldMatrix::<T>::identity(n);
    let b = FieldVec::from(vec![T::one(); n]);
    let csr = a.to_sparse();
    let dense = routes.on(&a);
    let sparse = routes.on(&csr);
    expect_route!(flat, routes.on(&a) * &a);
    expect_route!(flat, dense.ple());
    expect_route!(flat, routes.own(a.clone()).ple());
    expect_route!(flat, dense.rank());
    expect_route!(flat, dense.rref());
    expect_route!(flat, dense.rref_with_transform());
    expect_route!(flat, dense.inv());
    expect_route!(flat, dense.solve(&b));
    expect_route!(flat, dense.solve_batch(&a));
    expect_route!(flat, dense.charpoly());
    expect_route!(flat, dense.minpoly());
    expect_route!(flat, sparse.matvec(&b));
    expect_route!(flat, sparse.matmat(&a));
    expect_route!(flat, sparse.matmul(&csr));
    expect_route!(flat, sparse.rref());
}

#[test]
fn automatic_view_agrees_with_ordinary_entries() {
    type T = QuadraticExt<QuadraticOverCubic<31, 3>>;
    let routes = Routes::AUTOMATIC;
    let a = field_matrix_with_rank_from_seed(&T::zero(), 8, 8, 8, 33);
    let b = FieldVec::from(a.row(1).to_vec());
    let csr = a.to_sparse();
    let view = routes.on(&a);
    let sparse = routes.on(&csr);
    assert_eq!(routes.on(&a) * &a, gemm(&a, &a));
    assert_eq!(view.ple().into_factors(), a.clone().ple().into_factors());
    assert_eq!(
        routes.own(a.clone()).ple().into_factors(),
        a.clone().ple().into_factors()
    );
    assert_eq!(view.rank(), a.rank());
    assert_eq!(view.rref(), a.rref());
    assert_eq!(view.rref_with_transform(), a.rref_with_transform());
    assert_eq!(view.inv(), a.inv());
    assert_eq!(view.solve(&b), a.solve(&b));
    assert_eq!(view.solve_batch(&a), a.solve_batch(&a));
    assert_eq!(view.charpoly(), a.charpoly());
    assert_eq!(view.minpoly(), a.minpoly());
    assert_eq!(sparse.matvec(&b), csr.matvec(&b));
    assert_eq!(sparse.matmat(&a), csr.matmat(&a));
    assert_eq!(sparse.matmul(&csr), csr.matmul(&csr));
    assert_eq!(sparse.rref(), csr.rref());
}

#[test]
fn structural_tower_dispatch() {
    for n in [0, 1, 2] {
        check_entries(n, false);
    }
    type Tower = QuadraticExt<QuadraticOverCubic<31, 3>>;
    let scalar = FieldMatrix::<Tower>::identity(1).to_sparse();
    expect_route!(false, scalar.matmat(&FieldMatrix::new(1, 16, Tower::one())));
    for n in [8, 16] {
        let a = FieldMatrix::<QuadraticExt<QuadraticOverCubic<31, 3>>>::identity(n);
        expect_route!(false, gemm(&a, &a));
        expect_route!(false, a.clone().ple());
        expect_route!(false, a.rref_with_transform());
        if n == 8 {
            expect_route!(false, a.rref());
            expect_route!(false, a.inv());
            expect_route!(
                false,
                a.solve(&FieldVec::from(vec![QuadraticExt::one(); n]))
            );
        }
    }
    for n in [8, 16, 63, 64, 65] {
        let csr = field_sparse_from_seed(
            &QuadraticExt::<QuadraticOverCubic<31, 3>>::zero(),
            n,
            n,
            4,
            17,
        );
        if n == 8 {
            let rhs = FieldVec::from(vec![QuadraticExt::one(); n]);
            expect_route!(true, csr.matvec(&rhs));
        }
        expect_route!(false, csr.rref());
    }
    for n in [8, 16, 256] {
        let csr = field_sparse_from_seed(&Tower::zero(), n, n, 4, 17);
        expect_route!(true, csr.matmul(&csr));
    }
    let thin = field_sparse_from_seed(&Tower::zero(), 32, 512, 4, 17);
    expect_route!(false, thin.rref());
    for width in [4, 16] {
        let csr = field_sparse_from_seed(&Tower::zero(), 256, 512, width, 17);
        expect_route!(true, csr.rref());
    }
    let a = field_matrix_from_seed(&Tower::zero(), 63, 64, 17);
    let b = field_matrix_from_seed(&Tower::zero(), 64, 65, 41);
    let expected = gemm_with_panel_threshold(&a, &b, PanelThreshold::Generic);
    SELECTIONS.set((0, 0));
    assert_eq!(gemm(&a, &b), expected);
    assert_eq!(SELECTIONS.get(), (1, 1));
}

#[cfg(feature = "parallel")]
#[test]
fn serial_quadratic_panels_keep_the_dense_tower_basis() {
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(1)
        .build()
        .unwrap();
    let (gemm_selection, matvec_selection) = pool.install(|| {
        let a = FieldMatrix::<ConstQuotient<2, Outer5>>::identity(256);
        SELECTIONS.set((0, 0));
        assert_eq!(gemm(&a, &a), a);
        let gemm_selection = SELECTIONS.replace((0, 0));
        let x = FieldVec::from(vec![ConstQuotient::one(); a.rows()]);
        assert_eq!(a.to_sparse().matvec(&x), x);
        (gemm_selection, SELECTIONS.replace((0, 0)))
    });
    assert_eq!(gemm_selection, (1, 0));
    assert_eq!(matvec_selection, (1, 0));
}

fn suite(route: TowerPresentation) {
    let mut selectors = CoreSelectors::CONSERVATIVE;
    let ple = &selectors.ple;
    // Force recursive panels inside the 63-, 64- and 65-column cases.
    selectors.ple = tuning::PleSelectors::try_new(
        Some(8),
        ple.blocked_back_sub_min_dim(),
        ple.scalar_base_max_cols(),
        ple.panel_byte_lane_max_cols(),
        ple.panel_u16_lane_max_cols(),
    )
    .unwrap();

    tuning::install(support::prepared_core(CoreTuning::from_selectors(
        selectors,
    )))
    .unwrap();
    #[cfg(feature = "parallel")]
    for workers in [1, 3] {
        rayon::ThreadPoolBuilder::new()
            .num_threads(workers)
            .build()
            .unwrap()
            .install(|| suite_in_pool(route));
    }
    #[cfg(not(feature = "parallel"))]
    suite_in_pool(route);
}

fn suite_in_pool(route: TowerPresentation) {
    let routes = Routes::AUTOMATIC.with_tower(route);
    sparse_tower_products(route);
    if route != TowerPresentation::Automatic {
        for n in [0, 1, 2, 63, 64, 65] {
            check_reference_entries::<QuadraticExt<QuadraticOverCubic<31, 3>>>(
                routes,
                n,
                route == TowerPresentation::Flat,
            );
        }
        check_reference_entries::<ConstQuotient<2, Outer5>>(
            routes,
            2,
            route == TowerPresentation::Flat,
        );
        check_reference_entries::<QuadraticExt<DepthThree>>(
            routes,
            2,
            route == TowerPresentation::Flat,
        );
    }
    compare_quadratic_over_cubic::<13, 2>(routes);
    compare_quadratic_over_cubic::<31, 3>(routes);
    non_binomial_quadratic_over_quadratic(routes);
    cubic_over_quadratic(routes);
    depth_three_binomial_tower(routes);
    goldilocks_tower_without_field_identity(routes);
}
support::fresh_tuning_test!(
    conservative_tower_dispatch,
    {
        tuning::install(support::prepared_core(CoreTuning::from_selectors(
            CoreSelectors::CONSERVATIVE,
        )))
        .unwrap();
        structural_tower_dispatch();
        automatic_view_agrees_with_ordinary_entries();
    },
    automatic,
    { suite(TowerPresentation::Automatic) },
    forced_flat,
    { suite(TowerPresentation::Flat) },
    forced_native,
    { suite(TowerPresentation::Native) }
);

#[test]
fn flat_owned_panels_preserve_scoped_kernel_and_fold() {
    use gf2_core::field::matrix::observe_gemm;
    use gf2_core::reference::{BytePrimeKernel, KaratsubaFold};

    // u² = -1 and z² = 1 + u give z⁴ + z² - 1 = 0 in characteristic three.
    struct Base;
    impl ExtConfig for Base {
        type BaseField = Fp<3>;
        const NON_RESIDUE: Fp<3> = Fp::new(2);
    }
    struct Flat;
    impl ConstQuotientConfig<4> for Flat {
        type BaseField = Fp<3>;
        const MODULUS: [Fp<3>; 4] = [Fp::new(2), Fp::new(0), Fp::new(1), Fp::new(0)];
    }
    struct Tower;
    impl ExtConfig for Tower {
        type BaseField = QuadraticExt<Base>;
        const NON_RESIDUE: Self::BaseField = QuadraticExt::new(Fp::new(1), Fp::new(1));
        fn quadratic_flat(
            shape: FlatShape,
        ) -> Option<FlatPresentation<QuadraticExt<Self>, impl FiniteField>> {
            let plan = ConstQuotient::<4, Flat>::for_tower(
                shape,
                QuadraticExt::new(Self::BaseField::zero(), Self::BaseField::one()),
            );
            record_selection(plan.is_some());
            plan
        }
    }

    let a = field_matrix_from_seed(&QuadraticExt::<Tower>::zero(), 63, 64, 7);
    let b = field_matrix_from_seed(&QuadraticExt::<Tower>::zero(), 64, 65, 41);
    let oracle = gemm_with_panel_threshold(&a, &b, PanelThreshold::Generic);
    let flat = Routes::AUTOMATIC.with_tower(TowerPresentation::Flat);
    let general = flat
        .with_karatsuba_fold(KaratsubaFold::General)
        .with_byte_prime_kernel(BytePrimeKernel::PortableRegisterBlock);
    for (routes, signed) in [(flat, true), (general, false), (flat, true)] {
        SELECTIONS.set((0, 0));
        let (product, observed) = observe_gemm(|| routes.on(&a) * &b);
        assert_eq!(SELECTIONS.get(), (1, 1));
        assert_eq!(product, oracle);
        assert_eq!(observed.signed_fold(), Some(signed));
        #[cfg(not(feature = "simd"))]
        assert_eq!(observed.byte_register_block(), Some(!signed));
    }
}

#[test]
fn triangular_views_preserve_both_schedules() {
    use gf2_core::field::triangular;
    use gf2_core::reference::BytePrimeKernel;

    let a = FieldMatrix::<Fp<7>>::identity(65);
    let b = field_matrix_from_seed(&Fp::<7>::zero(), 65, 63, 41);
    let block = Routes::AUTOMATIC.with_byte_prime_kernel(BytePrimeKernel::PortableRegisterBlock);
    macro_rules! compare_solve {
        ($name:ident $(, $size:expr)?) => {{
            let mut ordinary = b.clone();
            triangular::$name(a.submat(.., ..), ordinary.submat_mut(.., ..) $(, $size)?);
            for routes in [Routes::AUTOMATIC, block] {
                let mut reference = b.clone();
                reference::$name(routes, a.submat(.., ..), reference.submat_mut(.., ..) $(, $size)?);
                assert_eq!(ordinary, reference);
            }
        }};
    }
    compare_solve!(trsm_upper);
    compare_solve!(trsm_lower);
    compare_solve!(trsm_upper_blocked, 16);
    compare_solve!(trsm_lower_blocked, 16);
}

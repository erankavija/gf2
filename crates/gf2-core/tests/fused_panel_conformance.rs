//! Shared fused-route contract for the extension carriers.

#[path = "support/carrier_families.rs"]
mod carrier_families;
#[path = "support/panel_products.rs"]
mod panel_products;

use carrier_families::Gf243;
use gf2_core::field::matrix::{
    fused_gemm_axpy_route, last_gemm_axpy_dispatch_route, reset_last_gemm_axpy_dispatch_route,
    run_gemm_axpy_dispatch_for_test, FieldMatrix, GemmAxpyRoute,
};
use gf2_core::field::panel_gemm::{
    fused_panel_route, last_panel_observation, reset_panel_observation, structural_min_volume,
    PanelCarrier, PanelRoute,
};
use gf2_core::field::{ConstField, FieldPoly};
use gf2_core::gfp::Fp;
use gf2_core::gfpn::{
    ConstQuotient, ConstQuotientConfig, CubicExt, ExtConfig, QuadraticExt, QuotientField,
};
use gf2_core::reference::{panel_gemm_into_view, Gf256Product, Routes};

struct Beta3;
impl ExtConfig for Beta3 {
    type BaseField = Fp<7>;
    const NON_RESIDUE: Fp<7> = Fp::new(3);
}
struct Modulus;
impl ConstQuotientConfig<2> for Modulus {
    type BaseField = Fp<7>;
    const MODULUS: [Fp<7>; 2] = [Fp::new(3), Fp::new(6)];
}

const P62: u64 = 4_611_686_018_427_387_847;
/// $2^{63} - 25$, served by the Montgomery whole-product kernel.
const P63: u64 = 9_223_372_036_854_775_783;
const M61: u64 = (1u64 << 61) - 1;
const M31: u64 = (1u64 << 31) - 1;

/// Canonical Mersenne storage has no whole-product kernel; $t^2 + 1$ is
/// irreducible because $M_{61} \equiv 3 \pmod 4$.
struct ScalarBaseModulus;
impl ConstQuotientConfig<2> for ScalarBaseModulus {
    type BaseField = Fp<M61>;
    const MODULUS: [Fp<M61>; 2] = [Fp::new(1), Fp::new(0)];
}

/// $t^2 + 1$, irreducible because $P_{63} \equiv 3 \pmod 4$.
struct P63Modulus;
impl ConstQuotientConfig<2> for P63Modulus {
    type BaseField = Fp<P63>;
    const MODULUS: [Fp<P63>; 2] = [Fp::new(1), Fp::new(0)];
}

struct P62Modulus;
impl ConstQuotientConfig<2> for P62Modulus {
    type BaseField = Fp<P62>;
    const MODULUS: [Fp<P62>; 2] = [Fp::new(2), Fp::new(1)];
}

struct Small31Modulus;
impl ConstQuotientConfig<2> for Small31Modulus {
    type BaseField = Fp<31>;
    const MODULUS: [Fp<31>; 2] = [Fp::new(3), Fp::new(29)];
}

struct Mersenne31Modulus;
impl ConstQuotientConfig<2> for Mersenne31Modulus {
    type BaseField = Fp<M31>;
    const MODULUS: [Fp<M31>; 2] = [Fp::new(1), Fp::new(0)];
}

use panel_products::enough_points;

fn panel_thresholds<F: PanelCarrier>(sample: &F) -> Vec<PanelThreshold> {
    let mut thresholds = vec![PanelThreshold::MinVolume(0)];
    if enough_points(sample) {
        thresholds.push(PanelThreshold::Karatsuba);
        thresholds.push(PanelThreshold::EvaluationInterpolation);
    }
    thresholds
}

fn expected_panels<F: PanelCarrier>(
    sample: &F,
    threshold: PanelThreshold,
    m: usize,
    k: usize,
    n: usize,
) -> PanelRoute {
    panel_products::expected_route(
        gf2_core::reference::Routes::AUTOMATIC,
        sample,
        threshold,
        (m, k, n),
    )
}

fn expected_structural_route<F: PanelCarrier>(
    sample: &F,
    m: usize,
    k: usize,
    n: usize,
) -> GemmAxpyRoute {
    let base = F::Base::gemm_capability(gf2_core::reference::Routes::AUTOMATIC, m, k, n);
    if (base.lane_width > 1 || base.classical || base.panels)
        && m * k * n >= structural_min_volume::<F::Base>(sample.relative_degree(), m, k, n)
    {
        GemmAxpyRoute::WholeGemm
    } else {
        GemmAxpyRoute::PerCell
    }
}

fn check_structural_route<F: PanelCarrier>(zero: F) {
    let a = FieldMatrix::new(64, 64, zero.one_like());
    let b = a.clone();
    let mut out = FieldMatrix::new(64, 64, zero.clone());
    reset_last_gemm_axpy_dispatch_route();
    reset_panel_observation();
    run_gemm_axpy_dispatch_for_test(&a, &b, &mut out);
    let expected = expected_structural_route(&zero, 64, 64, 64);
    assert_eq!(last_gemm_axpy_dispatch_route(), Some(expected));
    assert_eq!(
        last_panel_observation(),
        (expected == GemmAxpyRoute::WholeGemm).then_some(expected_panels(
            &zero,
            PanelThreshold::Structural,
            64,
            64,
            64,
        )),
    );
    let mut generic = FieldMatrix::new(64, 64, zero.clone());
    gemm_axpy_into_view_with_panel_threshold(
        zero.one_like(),
        &a.submat(.., ..),
        &b.submat(.., ..),
        zero,
        generic.submat_mut(.., ..),
        PanelThreshold::Generic,
    );
    assert_coefficients(&out, &generic);
}

#[test]
fn fused_panel_quadratic_route() {
    check_structural_route(QuadraticExt::<Beta3>::zero());
}
#[test]
fn fused_panel_cubic_route() {
    check_structural_route(CubicExt::<Beta3>::zero());
}
#[test]
fn fused_panel_const_quotient_route() {
    check_structural_route(ConstQuotient::<2, Modulus>::zero());
}
#[test]
fn fused_panel_runtime_quotient_route() {
    let field = QuotientField::new(
        Fp::<7>::zero(),
        FieldPoly::new(vec![Fp::new(3), Fp::new(6), Fp::new(1)]),
    )
    .unwrap();
    check_structural_route(field.element(vec![]).unwrap());
}

fn structural_output_cols<F: PanelCarrier>(sample: &F) -> usize {
    let mut n = 1usize;
    loop {
        if n >= structural_min_volume::<F::Base>(sample.relative_degree(), 1, 1, n) {
            return n;
        }
        n *= 2;
    }
}

fn run_entry<F: PanelCarrier>(
    entry: usize,
    sample: &F,
    a: &FieldMatrix<F>,
    b: &FieldMatrix<F>,
    initial: &FieldMatrix<F>,
    threshold: PanelThreshold,
    expected_route: GemmAxpyRoute,
) -> FieldMatrix<F> {
    let one = sample.one_like();
    let mut out = initial.clone();
    reset_last_gemm_axpy_dispatch_route();
    reset_panel_observation();
    match entry {
        0 => gemm_axpy_into_view_with_panel_threshold(
            one.clone(),
            &a.submat(.., ..),
            &b.submat(.., ..),
            one.clone(),
            out.submat_mut(.., ..),
            threshold,
        ),
        1 => gemm_into_view_with_panel_threshold(a, b, out.submat_mut(.., ..), threshold),
        _ => gemm_axpy_into_view_diag_with_panel_threshold(
            UnitDiag::Stored,
            one.clone(),
            a,
            UnitDiag::Stored,
            b,
            one,
            out.submat_mut(.., ..),
            threshold,
        ),
    }
    assert_eq!(last_gemm_axpy_dispatch_route(), Some(expected_route));
    assert_eq!(
        last_panel_observation(),
        (expected_route == GemmAxpyRoute::WholeGemm).then_some(expected_panels(
            sample,
            threshold,
            a.rows(),
            a.cols(),
            b.cols(),
        ))
    );
    out
}

fn compare_structural_and_generic<F: PanelCarrier>(sample: F) {
    let n = structural_output_cols(&sample);
    let expected_route = expected_structural_route(&sample, 1, 1, n);
    let one = sample.one_like();
    let a = FieldMatrix::new(1, 1, one.clone());
    let b = FieldMatrix::new(1, n, one.clone());
    let initial = FieldMatrix::new(1, n, one.clone());
    let shape_route = fused_gemm_axpy_route(&sample, 1, 1, n, PanelThreshold::Structural);
    assert_eq!(shape_route, expected_route);

    for entry in 0..3 {
        let structural = run_entry(
            entry,
            &sample,
            &a,
            &b,
            &initial,
            PanelThreshold::Structural,
            expected_route,
        );
        let generic = run_entry(
            entry,
            &sample,
            &a,
            &b,
            &initial,
            PanelThreshold::Generic,
            GemmAxpyRoute::PerCell,
        );
        assert_coefficients(&structural, &generic);
    }
}

#[test]
fn fused_panel_structural_route_requires_a_kernel_backed_base() {
    let scalar = ConstQuotient::<2, ScalarBaseModulus>::zero();
    assert_eq!(
        fused_gemm_axpy_route(&scalar, 1024, 32, 1024, PanelThreshold::Structural),
        GemmAxpyRoute::PerCell
    );
    compare_structural_and_generic(scalar);
    let p63 = ConstQuotient::<2, P63Modulus>::zero();
    assert_eq!(
        fused_gemm_axpy_route(&p63, 1024, 32, 1024, PanelThreshold::Structural),
        GemmAxpyRoute::WholeGemm
    );
    compare_structural_and_generic(p63);
    compare_structural_and_generic(ConstQuotient::<2, Modulus>::zero());
    compare_structural_and_generic(ConstQuotient::<2, Small31Modulus>::zero());
    compare_structural_and_generic(ConstQuotient::<2, Mersenne31Modulus>::zero());
    compare_structural_and_generic(ConstQuotient::<2, P62Modulus>::zero());
}

#[test]
fn fused_panel_min_volume_forces_a_scalar_base() {
    let zero = ConstQuotient::<2, ScalarBaseModulus>::zero();
    let n = structural_output_cols(&zero);
    let one = zero.one_like();
    let a = FieldMatrix::new(1, 1, one);
    let b = FieldMatrix::new(1, n, one);
    let initial = FieldMatrix::new(1, n, one);
    for entry in 0..3 {
        let panels = run_entry(
            entry,
            &zero,
            &a,
            &b,
            &initial,
            PanelThreshold::MinVolume(0),
            GemmAxpyRoute::WholeGemm,
        );
        let generic = run_entry(
            entry,
            &zero,
            &a,
            &b,
            &initial,
            PanelThreshold::Generic,
            GemmAxpyRoute::PerCell,
        );
        assert_coefficients(&panels, &generic);
    }
}

use gf2_core::field::matrix::{
    gemm_axpy_into_view_diag_with_panel_threshold, gemm_axpy_into_view_with_panel_threshold,
    gemm_into_view_with_panel_threshold, UnitDiag,
};
use gf2_core::field::panel_gemm::PanelThreshold;
use gf2_core::field::FiniteField;

const BOUNDARIES: [usize; 5] = [0, 1, 63, 64, 65];

fn fixture<F: FiniteField>(
    rows: usize,
    cols: usize,
    element: &impl Fn(u64) -> F,
) -> FieldMatrix<F> {
    let mut out = FieldMatrix::new(rows, cols, element(0).zero_like());
    for r in 0..rows {
        for c in 0..cols {
            out.set(r, c, element((13 * r + 19 * c + r * c + 11) as u64));
        }
    }
    out
}

fn assert_coefficients<F: PanelCarrier>(got: &FieldMatrix<F>, expected: &FieldMatrix<F>) {
    assert_eq!(got.shape(), expected.shape());
    for r in 0..got.rows() {
        for c in 0..got.cols() {
            let got = got.get(r, c);
            let expected = expected.get(r, c);
            for i in 0..got.relative_degree() {
                assert_eq!(
                    got.coefficient(i),
                    expected.coefficient(i),
                    "cell ({r},{c}), coefficient {i}"
                );
            }
        }
    }
}

// Reuse the generic unscaled product across scalar pairs: the reference
// scatter is independent of the panel implementation and checks the whole
// parent, including every cell outside the offset destination view.
fn conformance<F: PanelCarrier>(m: usize, element: impl Fn(u64) -> F) {
    conformance_shapes(m, element, &BOUNDARIES);
}

fn conformance_shapes<F: PanelCarrier>(m: usize, element: impl Fn(u64) -> F, boundaries: &[usize]) {
    conformance_rectangular(
        gf2_core::reference::Routes::AUTOMATIC,
        m,
        element,
        boundaries,
        boundaries,
    );
}

fn conformance_rectangular<F: PanelCarrier>(
    routes: gf2_core::reference::Routes,
    m: usize,
    element: impl Fn(u64) -> F,
    inner: &[usize],
    columns: &[usize],
) {
    let zero = element(0).zero_like();
    let one = zero.one_like();
    let scalars = [zero.clone(), one.clone(), -one.clone(), element(3)];
    assert!(
        scalars[3].inv().is_some(),
        "the general scalar must be a unit"
    );
    let mut part = Default::default();
    for &k in inner {
        for &n in columns {
            let mut a_parent = fixture(m + 3, k + 5, &element);
            if m > 0 {
                a_parent.row_mut(m)[2..k + 2].fill(zero.clone());
            }
            let b_parent = fixture(k + 4, n + 3, &element);
            let before = fixture(m + 4, n + 5, &element);
            let a = a_parent.submat(1..m + 1, 2..k + 2);
            let b = b_parent.submat(2..k + 2, 1..n + 1);
            for diagonals in [
                None,
                Some((UnitDiag::Stored, UnitDiag::Stored)),
                Some((UnitDiag::Implicit, UnitDiag::Stored)),
                Some((UnitDiag::Stored, UnitDiag::Implicit)),
                Some((UnitDiag::Implicit, UnitDiag::Implicit)),
            ] {
                let mut product = FieldMatrix::new(m, n, zero.clone());
                match diagonals {
                    None => gemm_axpy_into_view_with_panel_threshold(
                        one.clone(),
                        &a,
                        &b,
                        zero.clone(),
                        product.submat_mut(.., ..),
                        PanelThreshold::Generic,
                    ),
                    Some((da, db)) => gemm_axpy_into_view_diag_with_panel_threshold(
                        da,
                        one.clone(),
                        &a,
                        db,
                        &b,
                        zero.clone(),
                        product.submat_mut(.., ..),
                        PanelThreshold::Generic,
                    ),
                }
                for alpha in &scalars {
                    for beta in &scalars {
                        let mut expected = before.clone();
                        for r in 0..m {
                            for c in 0..n {
                                expected.set(
                                    r + 2,
                                    c + 3,
                                    alpha.clone() * product.get(r, c)
                                        + beta.clone() * before.get(r + 2, c + 3),
                                );
                            }
                        }
                        for threshold in panel_thresholds(&zero) {
                            let mut got = before.clone();
                            reset_panel_observation();
                            reset_last_gemm_axpy_dispatch_route();
                            match diagonals {
                                None => gf2_core::reference::panel_gemm_axpy_into_view(
                                    routes,
                                    alpha.clone(),
                                    &a,
                                    &b,
                                    beta.clone(),
                                    got.submat_mut(2..m + 2, 3..n + 3),
                                    threshold,
                                ),
                                Some((da, db)) => {
                                    gf2_core::reference::panel_gemm_axpy_into_view_diag(
                                        routes,
                                        da,
                                        alpha.clone(),
                                        &a,
                                        db,
                                        &b,
                                        beta.clone(),
                                        got.submat_mut(2..m + 2, 3..n + 3),
                                        threshold,
                                    )
                                }
                            }
                            if diagonals.is_none() && k == n && alpha == &one && beta == &one {
                                let mut lent = before.clone();
                                let used = F::try_panel_gemm_with_workspace(
                                    routes,
                                    (alpha, beta),
                                    &a,
                                    &b,
                                    &mut lent.submat_mut(2..m + 2, 3..n + 3),
                                    threshold,
                                    true,
                                    &mut part,
                                );
                                assert_eq!(used, m > 0 && k > 0 && n > 0);
                                assert_coefficients(&lent, if used { &expected } else { &before });
                            }
                            assert_coefficients(&got, &expected);
                            if m > 0 && k > 0 && n > 0 {
                                assert_eq!(
                                    last_gemm_axpy_dispatch_route(),
                                    Some(GemmAxpyRoute::WholeGemm)
                                );
                                assert_eq!(
                                    last_panel_observation(),
                                    Some(panel_products::expected_route(
                                        routes,
                                        &zero,
                                        threshold,
                                        (m, k, n)
                                    ))
                                );
                            } else {
                                assert_eq!(last_panel_observation(), None);
                            }
                        }
                    }
                }
                if diagonals.is_none() {
                    for threshold in panel_thresholds(&zero) {
                        let mut got = before.clone();
                        gf2_core::reference::panel_gemm_into_view(
                            routes,
                            &a,
                            &b,
                            got.submat_mut(2..m + 2, 3..n + 3),
                            threshold,
                        );
                        let mut expected = before.clone();
                        for r in 0..m {
                            for c in 0..n {
                                expected.set(r + 2, c + 3, product.get(r, c));
                            }
                        }
                        assert_coefficients(&got, &expected);
                    }
                }
            }
        }
    }
}

fn runtime_field() -> QuotientField<Fp<7>> {
    QuotientField::new(
        Fp::new(0),
        FieldPoly::new(vec![Fp::new(3), Fp::new(6), Fp::new(1)]),
    )
    .unwrap()
}

fn other_runtime_field() -> QuotientField<Fp<7>> {
    QuotientField::new(
        Fp::<7>::zero(),
        FieldPoly::new(vec![Fp::new(1), Fp::new(0), Fp::new(1)]),
    )
    .unwrap()
}

#[test]
fn fused_panel_view_product_overwrites_a_different_runtime_field() {
    let field = runtime_field();
    let other = other_runtime_field();
    let element = |s| field.element(vec![Fp::new(s), Fp::new(s + 1)]).unwrap();
    let a = fixture(3, 5, &element);
    let b = fixture(5, 4, &element);
    let before = FieldMatrix::new(7, 9, other.element(vec![Fp::new(2)]).unwrap());
    let mut expected = before.clone();
    gemm_into_view_with_panel_threshold(
        &a,
        &b,
        expected.submat_mut(2..5, 3..7),
        PanelThreshold::Generic,
    );
    for threshold in panel_thresholds(&element(0)) {
        let mut got = before.clone();
        gemm_into_view_with_panel_threshold(&a, &b, got.submat_mut(2..5, 3..7), threshold);
        assert_eq!(got, expected);
    }
}

#[test]
fn fused_panel_runtime_field_checks_match_for_overwrite_and_fused_updates() {
    let field = runtime_field();
    let other = other_runtime_field();
    let zero = field.element(vec![]).unwrap();
    let foreign = other.element(vec![]).unwrap();
    let a = FieldMatrix::new(2, 2, zero.one_like());
    let b = FieldMatrix::new(2, 2, foreign.one_like());
    let mut mixed = a.clone();
    mixed.set(1, 1, foreign.one_like());
    for threshold in [PanelThreshold::Generic, PanelThreshold::MinVolume(0)] {
        assert!(std::panic::catch_unwind(|| {
            let mut out = a.clone();
            gemm_into_view_with_panel_threshold(&a, &b, out.submat_mut(.., ..), threshold);
        })
        .is_err());
        for entry in [0, 2] {
            for (alpha, beta, initial) in [
                (zero.one_like(), zero.clone(), mixed.clone()),
                (zero.clone(), zero.clone(), b.clone()),
                (foreign.clone(), zero.clone(), a.clone()),
                (zero.clone(), foreign.clone(), a.clone()),
            ] {
                assert!(std::panic::catch_unwind(|| {
                    let mut out = initial;
                    if entry == 0 {
                        gemm_axpy_into_view_with_panel_threshold(
                            alpha,
                            &a.submat(.., ..),
                            &a.submat(.., ..),
                            beta,
                            out.submat_mut(.., ..),
                            threshold,
                        );
                    } else {
                        gemm_axpy_into_view_diag_with_panel_threshold(
                            UnitDiag::Stored,
                            alpha,
                            &a,
                            UnitDiag::Stored,
                            &a,
                            beta,
                            out.submat_mut(.., ..),
                            threshold,
                        );
                    }
                })
                .is_err());
            }
        }
    }
}

macro_rules! carrier_boundaries {
    ($module:ident, $element:expr) => {
        carrier_boundaries!($module, $element,
            m63 = (63, &BOUNDARIES),
            m64 = (64, &BOUNDARIES),
            m65 = (65, &BOUNDARIES),
        );
    };
    ($module:ident, $element:expr, $($case:ident = ($m:literal, $inner:expr)),+ $(,)?) => {
        mod $module {
            use super::*;
            #[test]
            fn m0() {
                conformance(0, $element);
            }
            #[cfg(feature = "parallel")]
            #[test]
            fn worker_counts() {
                panel_products::each_pool(|| {
                    for &m in &BOUNDARIES {
                        conformance_shapes(m, $element, &[5]);
                    }
                });
            }
            #[test]
            fn m1() {
                conformance(1, $element);
            }
            $(
                #[test]
                fn $case() {
                    conformance_rectangular(gf2_core::reference::Routes::AUTOMATIC,$m, $element, $inner, &BOUNDARIES);
                }
            )+
        }
    };
}
carrier_boundaries!(quadratic, |s| QuadraticExt::<Beta3>::new(
    Fp::new(s),
    Fp::new(s + 1)
));
carrier_boundaries!(cubic, |s| CubicExt::<Beta3>::new(
    Fp::new(s),
    Fp::new(s + 1),
    Fp::new(s + 2)
));
carrier_boundaries!(constant, |s| ConstQuotient::<2, Modulus>::new([
    Fp::new(s),
    Fp::new(s + 1)
]));
// Run the large inner dimensions separately so each case covers one of them.
carrier_boundaries!(
    runtime,
    {
        let field = runtime_field();
        move |s| field.element(vec![Fp::new(s), Fp::new(s + 1)]).unwrap()
    },
    m63 = (63, &BOUNDARIES[..3]),
    m63_k64 = (63, &BOUNDARIES[3..4]),
    m63_k65 = (63, &BOUNDARIES[4..]),
    m64 = (64, &BOUNDARIES[..3]),
    m64_k64 = (64, &BOUNDARIES[3..4]),
    m64_k65 = (64, &BOUNDARIES[4..]),
    m65 = (65, &BOUNDARIES),
);
carrier_boundaries!(
    degree_five,
    |s| ConstQuotient::<5, Gf243>::new(std::array::from_fn(|i| Fp::new(s + i as u64))),
    m63_k63 = (63, &BOUNDARIES[..3]),
    m63_k64 = (63, &BOUNDARIES[3..4]),
    m63_k65 = (63, &BOUNDARIES[4..]),
    m64_k63 = (64, &BOUNDARIES[..3]),
    m64_k64 = (64, &BOUNDARIES[3..4]),
    m64_k65 = (64, &BOUNDARIES[4..]),
    m65_k63 = (65, &BOUNDARIES[..3]),
    m65_k64 = (65, &BOUNDARIES[3..4]),
    m65_k65 = (65, &BOUNDARIES[4..]),
);

fn threshold_contract<F: PanelCarrier>(zero: F) {
    let a = FieldMatrix::new(64, 64, zero.one_like());
    let mut out = a.clone();
    for threshold in [
        PanelThreshold::Structural,
        PanelThreshold::Generic,
        PanelThreshold::MinVolume(64 * 64 * 64),
        PanelThreshold::MinVolume(64 * 64 * 64 + 1),
        PanelThreshold::Karatsuba,
        PanelThreshold::EvaluationInterpolation,
    ] {
        let expected = fused_panel_route(&zero, 64, 64, 64, threshold);
        for entry in 0..3 {
            reset_panel_observation();
            reset_last_gemm_axpy_dispatch_route();
            match entry {
                0 => gemm_axpy_into_view_with_panel_threshold(
                    zero.one_like(),
                    &a.submat(.., ..),
                    &a.submat(.., ..),
                    zero.clone(),
                    out.submat_mut(.., ..),
                    threshold,
                ),
                1 => gemm_into_view_with_panel_threshold(&a, &a, out.submat_mut(.., ..), threshold),
                _ => gemm_axpy_into_view_diag_with_panel_threshold(
                    UnitDiag::Implicit,
                    zero.one_like(),
                    &a,
                    UnitDiag::Implicit,
                    &a,
                    zero.clone(),
                    out.submat_mut(.., ..),
                    threshold,
                ),
            }
            assert_eq!(
                last_panel_observation().unwrap_or(PanelRoute::Generic),
                expected
            );
            assert_eq!(
                last_gemm_axpy_dispatch_route(),
                Some(if expected == PanelRoute::Generic {
                    GemmAxpyRoute::PerCell
                } else {
                    GemmAxpyRoute::WholeGemm
                })
            );
        }
    }
}

#[test]
fn all_fused_entries_share_owned_threshold_and_override() {
    threshold_contract(QuadraticExt::<Beta3>::zero());
    threshold_contract(CubicExt::<Beta3>::zero());
    threshold_contract(ConstQuotient::<2, Modulus>::zero());
    threshold_contract(runtime_field().element(vec![]).unwrap());
}

#[test]
fn forced_generic_scalar_pairs_match_panels() {
    fn check<F: PanelCarrier>(element: impl Fn(u64) -> F) {
        let zero = element(0).zero_like();
        let one = zero.one_like();
        let a = fixture(5, 7, &element);
        let b = fixture(7, 6, &element);
        for alpha in [zero.clone(), one.clone(), -one.clone(), element(3)] {
            for beta in [zero.clone(), one.clone(), -one.clone(), element(4)] {
                for entry in 0..3 {
                    let run = |threshold| {
                        let mut out = fixture(5, 6, &element);
                        match entry {
                            0 => gemm_axpy_into_view_with_panel_threshold(
                                alpha.clone(),
                                &a.submat(.., ..),
                                &b.submat(.., ..),
                                beta.clone(),
                                out.submat_mut(.., ..),
                                threshold,
                            ),
                            1 => gemm_into_view_with_panel_threshold(
                                &a,
                                &b,
                                out.submat_mut(.., ..),
                                threshold,
                            ),
                            _ => gemm_axpy_into_view_diag_with_panel_threshold(
                                UnitDiag::Implicit,
                                alpha.clone(),
                                &a,
                                UnitDiag::Implicit,
                                &b,
                                beta.clone(),
                                out.submat_mut(.., ..),
                                threshold,
                            ),
                        }
                        out
                    };
                    assert_coefficients(
                        &run(PanelThreshold::Generic),
                        &run(PanelThreshold::MinVolume(0)),
                    );
                }
            }
        }
    }
    check(|s| QuadraticExt::<Beta3>::new(Fp::new(s), Fp::new(s + 1)));
    check(|s| CubicExt::<Beta3>::new(Fp::new(s), Fp::new(s + 1), Fp::new(s + 2)));
    check(|s| ConstQuotient::<2, Modulus>::new([Fp::new(s), Fp::new(s + 1)]));
    let field = runtime_field();
    check(|s| field.element(vec![Fp::new(s), Fp::new(s + 1)]).unwrap());
}

use gf2_core::field::matrix::{gemm_axpy_route, observe_gemm, GemmTileSite};
use gf2_core::matrix_like::MatrixLike;

// The read surface deliberately cannot materialise a transpose. Counting its
// reads also detects a second operand pass before the coefficient gather.
struct GatherOnly<'a, F: FiniteField> {
    inner: &'a FieldMatrix<F>,
    reads: std::cell::Cell<usize>,
    reject_diagonal: bool,
}
impl<F: FiniteField> MatrixLike<F> for GatherOnly<'_, F> {
    type Owned = FieldMatrix<F>;
    fn rows(&self) -> usize {
        self.inner.rows()
    }
    fn cols(&self) -> usize {
        self.inner.cols()
    }
    fn get(&self, r: usize, c: usize) -> F {
        assert!(
            !self.reject_diagonal || r != c,
            "implicit diagonal storage was read"
        );
        self.reads.set(self.reads.get() + 1);
        self.inner.get(r, c)
    }
    fn transpose(&self) -> Self::Owned {
        panic!("panel gather must not materialise an operand")
    }
}

#[test]
fn panel_gather_reads_operands_once_and_skips_implicit_diagonal_storage() {
    type F = ConstQuotient<2, Modulus>;
    let a = fixture(3, 5, &|s| F::new([Fp::new(s), Fp::new(s + 1)]));
    let b = fixture(5, 4, &|s| F::new([Fp::new(s), Fp::new(s + 1)]));
    let mut out = FieldMatrix::new(3, 4, F::zero());
    let ga = GatherOnly {
        inner: &a,
        reads: std::cell::Cell::new(0),
        reject_diagonal: false,
    };
    let gb = GatherOnly {
        inner: &b,
        reads: std::cell::Cell::new(0),
        reject_diagonal: false,
    };
    gemm_into_view_with_panel_threshold(
        &ga,
        &gb,
        out.submat_mut(.., ..),
        PanelThreshold::MinVolume(0),
    );
    // Three template reads: zero, route decision, panel workspace template.
    assert_eq!(ga.reads.get(), 3 * 5 + 3);
    assert_eq!(gb.reads.get(), 5 * 4);
    for da in [UnitDiag::Stored, UnitDiag::Implicit] {
        for db in [UnitDiag::Stored, UnitDiag::Implicit] {
            let ga = GatherOnly {
                inner: &a,
                reads: std::cell::Cell::new(0),
                reject_diagonal: da == UnitDiag::Implicit,
            };
            let gb = GatherOnly {
                inner: &b,
                reads: std::cell::Cell::new(0),
                reject_diagonal: db == UnitDiag::Implicit,
            };
            gemm_axpy_into_view_diag_with_panel_threshold(
                da,
                F::one(),
                &ga,
                db,
                &gb,
                F::zero(),
                out.submat_mut(.., ..),
                PanelThreshold::MinVolume(0),
            );
            assert_eq!(
                ga.reads.get(),
                if da == UnitDiag::Implicit {
                    3 * 5 - 3
                } else {
                    3 * 5 + 2
                }
            );
            assert_eq!(
                gb.reads.get(),
                if db == UnitDiag::Implicit {
                    5 * 4 - 4
                } else {
                    5 * 4
                }
            );
        }
    }
}

const CLASSICAL: Routes = Routes::AUTOMATIC.with_gf256_product(Gf256Product::Classical);
const PER_CELL: Routes = Routes::AUTOMATIC.with_gf256_product(Gf256Product::PerCell);

// A single scalar oracle covers contiguous rows inside strided parents,
// including runtime destinations whose previous field must be ignored.
fn check_overwrite<F: FiniteField>(routes: Routes, element: impl Fn(u64) -> F, sentinel: F) {
    for (m, k, n) in [
        (0, 3, 5),
        (3, 0, 5),
        (3, 5, 0),
        (1, 1, 1),
        (64, 1, 65),
        (1, 65, 64),
        (64, 65, 1),
        (3, 7, 9),
        (16, 16, 16),
        (5, 63, 65),
        (7, 64, 63),
        (9, 65, 64),
    ] {
        let left = fixture(m + 2, k + 3, &element);
        let right = fixture(k + 3, n + 2, &element);
        let a = left.submat(1..1 + m, 2..2 + k);
        let b = right.submat(2..2 + k, 1..1 + n);
        let mut out = FieldMatrix::new(m + 4, n + 6, sentinel.clone());
        let mut expected = out.clone();
        let zero = if k == 0 {
            sentinel.zero_like()
        } else {
            element(0).zero_like()
        };
        for i in 0..m {
            for j in 0..n {
                let mut value = zero.clone();
                for t in 0..k {
                    value += a.get(i, t) * b.get(t, j);
                }
                expected.set(i + 2, j + 3, value);
            }
        }
        panel_gemm_into_view(
            routes,
            &a,
            &b,
            out.submat_mut(2..2 + m, 3..3 + n),
            PanelThreshold::Structural,
        );
        assert_eq!(out, expected, "{m}×{k}×{n}");
    }
}

#[test]
fn view_overwrite_preserves_strides_tails_and_runtime_fields() {
    use gf2_core::gf2m::{Gf256, Gf2mField, Poly11d};
    check_overwrite(Routes::AUTOMATIC, Fp::<7>::new, Fp::one());
    check_overwrite(Routes::AUTOMATIC, Fp::<65521>::new, Fp::one());
    check_overwrite(Routes::AUTOMATIC, Fp::<2147483647>::new, Fp::one());
    check_overwrite(
        Routes::AUTOMATIC,
        Fp::<{ (1u64 << 61) - 1 }>::new,
        Fp::one(),
    );
    check_overwrite(
        Routes::AUTOMATIC,
        |s| Gf256::<Poly11d>::new(s as u8),
        Gf256::one(),
    );
    let field = Gf2mField::gf256();
    let foreign = Gf2mField::gf65536().one();
    for routes in [PER_CELL, CLASSICAL] {
        check_overwrite(routes, |s| field.element(s & 255), foreign.clone());
    }
}

fn nonpanel_routes<F: FiniteField>(zero: F) {
    for size in [1, 16, 65] {
        let a = FieldMatrix::new(size, size, zero.one_like());
        let mut out = FieldMatrix::new(size, size, zero.clone());
        for threshold in [
            PanelThreshold::Structural,
            PanelThreshold::Generic,
            PanelThreshold::MinVolume(0),
        ] {
            reset_panel_observation();
            reset_last_gemm_axpy_dispatch_route();
            gemm_axpy_into_view_with_panel_threshold(
                zero.one_like(),
                &a.submat(.., ..),
                &a.submat(.., ..),
                zero.clone(),
                out.submat_mut(.., ..),
                threshold,
            );
            let capability =
                zero.gemm_capability_for(gf2_core::reference::Routes::AUTOMATIC, size, size, size);
            let expected = if capability.classical {
                gemm_axpy_route(size, size, size)
            } else {
                GemmAxpyRoute::PerCell
            };
            assert_eq!(last_gemm_axpy_dispatch_route(), Some(expected));
            assert_eq!(last_panel_observation(), None);
            let expected = if capability.row_major || capability.overwrite_transposed {
                gemm_axpy_route(size, size, size)
            } else {
                expected
            };
            reset_last_gemm_axpy_dispatch_route();
            let ((), observation) = observe_gemm(|| {
                gemm_into_view_with_panel_threshold(&a, &a, out.submat_mut(.., ..), threshold);
            });
            assert_eq!(last_gemm_axpy_dispatch_route(), Some(expected));
            assert_eq!(
                observation
                    .tiles()
                    .iter()
                    .any(|o| o.site == GemmTileSite::MatrixGemmIntoView),
                expected == GemmAxpyRoute::PerCell
            );
            assert_eq!(last_panel_observation(), None);
            let ((), observation) = observe_gemm(|| {
                gemm_axpy_into_view_diag_with_panel_threshold(
                    UnitDiag::Implicit,
                    zero.one_like(),
                    &a,
                    UnitDiag::Implicit,
                    &a,
                    zero.clone(),
                    out.submat_mut(.., ..),
                    threshold,
                );
            });
            assert!(observation
                .tiles()
                .iter()
                .any(|o| o.site == GemmTileSite::MatrixGemmAxpyIntoViewDiag));
            assert_eq!(last_panel_observation(), None);
        }
    }
}

#[test]
fn prime_field_views_follow_operand_capability() {
    nonpanel_routes(Fp::<251>::zero());
    nonpanel_routes(Fp::<65521>::zero());
    nonpanel_routes(Fp::<2_147_483_647>::zero());
    nonpanel_routes(Fp::<4_611_686_018_427_387_847>::zero());
}

#[test]
fn binary_field_routes_follow_operand_capability() {
    use gf2_core::gf2m::Gf2mField;
    nonpanel_routes(Gf2mField::gf256().zero());
    nonpanel_routes(gf2_core::gf2m::Gf256::<gf2_core::gf2m::Poly11d>::zero());
}

#[test]
fn recursive_ple_schur_update_and_triangular_solve_match_generic_products() {
    use gf2_core::field::matrix::gemm_with_panel_threshold;
    use gf2_core::field::triangular::trsm_lower;

    type F = ConstQuotient<2, Modulus>;
    let n = 65;
    let element = |s| F::new([Fp::new(s), Fp::new(s + 1)]);
    let mut lower = fixture(n, n, &element);
    let mut upper = fixture(n, n, &element);
    for r in 0..n {
        lower.set(r, r, F::one());
        upper.set(r, r, F::one());
        for c in r + 1..n {
            lower.set(r, c, F::zero());
            upper.set(c, r, F::zero());
        }
    }
    let product = gemm_with_panel_threshold(&lower, &upper, PanelThreshold::Generic);
    let split = n / 2;
    let expects_panels = |cols| {
        expected_structural_route(&F::zero(), n - split, split, cols) == GemmAxpyRoute::WholeGemm
    };
    reset_panel_observation();
    let factors = product.clone().ple();
    let rank = factors.rank();
    let (permutation, l, e) = factors.into_factors();
    assert_eq!(
        last_panel_observation().is_some(),
        expects_panels(n - split)
    );
    assert_eq!(rank, n);
    assert_eq!(
        permutation.apply(&gemm_with_panel_threshold(&l, &e, PanelThreshold::Generic)),
        product
    );
    let mut rhs = product;
    reset_panel_observation();
    trsm_lower(lower.submat(.., ..), rhs.submat_mut(.., ..));
    assert_eq!(last_panel_observation().is_some(), expects_panels(n));
    assert_eq!(rhs, upper);
}

#[test]
fn fused_panel_quiet_extension_solve_does_not_publish_observations() {
    type F = ConstQuotient<2, P63Modulus>;
    let a = FieldMatrix::<F>::identity(128);
    let b = fixture(128, 128, &|s| F::new([Fp::new(s), Fp::new(s + 1)]));
    reset_panel_observation();
    assert_eq!(a.solve_batch(&b), Some(b.clone()));
    assert_eq!(
        last_panel_observation().is_some(),
        expected_structural_route(&F::zero(), 64, 64, b.cols()) == GemmAxpyRoute::WholeGemm,
    );
    reset_panel_observation();
    reset_last_gemm_axpy_dispatch_route();
    let (quiet, observation) = observe_gemm(|| a.solve_batch_quiet_for_test(&b));
    assert_eq!(quiet, Some(b));
    assert_eq!(last_panel_observation(), None);
    assert_eq!(last_gemm_axpy_dispatch_route(), None);
    assert!(observation.tiles().is_empty());
}

struct TowerCubic;
impl ExtConfig for TowerCubic {
    type BaseField = QuadraticExt<Beta3>;
    const NON_RESIDUE: Self::BaseField = QuadraticExt::new(Fp::new(0), Fp::new(1));
}
struct Quartic62;
impl ConstQuotientConfig<4> for Quartic62 {
    type BaseField = Fp<P62>;
    const MODULUS: [Fp<P62>; 4] = [Fp::new(2), Fp::new(1), Fp::new(0), Fp::new(0)];
}

#[test]
fn both_fused_algorithms_fold_over_the_immediate_extension_base() {
    let base = |s| QuadraticExt::<Beta3>::new(Fp::new(s), Fp::new(s + 1));
    conformance_shapes(
        3,
        |s| CubicExt::<TowerCubic>::new(base(s), base(s + 2), base(s + 4)),
        &[0, 1, 5],
    );
}

#[test]
fn fused_algorithms_match_for_quartic_and_insufficient_prime_points() {
    conformance_shapes(
        3,
        |s| ConstQuotient::<4, Quartic62>::new(std::array::from_fn(|i| Fp::new(s + i as u64))),
        &[0, 1, 5],
    );
    conformance_shapes(
        3,
        |s| ConstQuotient::<5, Gf243>::new(std::array::from_fn(|i| Fp::new(s + i as u64))),
        &[0, 1, 5],
    );
}

fn wide_fused_products(route: gf2_core::reference::MontgomeryKernel) {
    let routes = panel_products::wide(route);
    conformance_rectangular(
        routes,
        3,
        |s| ConstQuotient::<2, P62Modulus>::new([Fp::new(s), Fp::new(s + 1)]),
        &[0, 1, 5],
        &[0, 1, 5],
    );
    conformance_rectangular(
        routes,
        3,
        |s| ConstQuotient::<4, Quartic62>::new(std::array::from_fn(|i| Fp::new(s + i as u64))),
        &[0, 1, 5],
        &[0, 1, 5],
    );
}

#[test]
fn shape_specific_gemm_does_not_opt_into_blocked_trsm() {
    use gf2_core::field::triangular::{
        last_effective_trsm_panel_rows, reset_last_effective_trsm_panel_rows,
    };
    let routes = panel_products::wide(gf2_core::reference::MontgomeryKernel::Digits);
    let rhs = FieldMatrix::<Fp<P62>>::identity(96);
    let factors = routes.on(&rhs).ple();
    reset_last_effective_trsm_panel_rows();
    let solution = routes
        .on(&factors)
        .solve_batch(&rhs)
        .expect("identity is invertible");
    assert_eq!(last_effective_trsm_panel_rows(), None);
    assert_eq!(solution, rhs);
}

#[test]
fn fused_digit_montgomery() {
    wide_fused_products(gf2_core::reference::MontgomeryKernel::Digits);
}

#[test]
fn fused_integer_montgomery() {
    wide_fused_products(gf2_core::reference::MontgomeryKernel::Integer);
}

fn check_view_hook<F: ConstField>(routes: Routes, expected: GemmAxpyRoute) {
    let a = FieldMatrix::<F>::identity(16);
    let mut out = FieldMatrix::new(16, 16, F::one());
    reset_last_gemm_axpy_dispatch_route();
    panel_gemm_into_view(
        routes,
        &a,
        &a,
        out.submat_mut(.., ..),
        PanelThreshold::Structural,
    );
    assert_eq!(out, a);
    assert_eq!(last_gemm_axpy_dispatch_route(), Some(expected));
}

#[test]
fn view_hook_portable_prime() {
    check_view_hook::<Fp<65521>>(Routes::AUTOMATIC, GemmAxpyRoute::WholeGemm);
}

#[test]
fn view_hook_portable_binary() {
    use gf2_core::gf2m::{DvbT2Degree16, Gf2mWide};
    check_view_hook::<Gf2mWide<1, DvbT2Degree16>>(Routes::AUTOMATIC, GemmAxpyRoute::WholeGemm);
}

#[test]
fn view_hook_declined_padding_respects_classical_override() {
    use gf2_core::gf2m::{Gf2mWide, Poly11d};
    for (routes, expected) in [
        (PER_CELL, GemmAxpyRoute::PerCell),
        (CLASSICAL, GemmAxpyRoute::WholeGemm),
    ] {
        check_view_hook::<Gf2mWide<1, Poly11d>>(routes, expected);
    }
}

#[test]
fn view_hook_default_byte_tables() {
    use gf2_core::gf2m::{Gf2mWide, Poly11d};
    check_view_hook::<Gf2mWide<1, Poly11d>>(Routes::AUTOMATIC, GemmAxpyRoute::WholeGemm);
}

#[test]
fn view_hook_runtime_byte_tables() {
    use gf2_core::gf2m::Gf2mField;
    let field = Gf2mField::gf256();
    let a = FieldMatrix::new(16, 16, field.one());
    let mut out = FieldMatrix::new(16, 16, field.one());
    let mut check = |routes, expected| {
        reset_last_gemm_axpy_dispatch_route();
        panel_gemm_into_view(
            routes,
            &a,
            &a,
            out.submat_mut(.., ..),
            PanelThreshold::Structural,
        );
        assert_eq!(out, FieldMatrix::new(16, 16, field.zero()));
        assert_eq!(last_gemm_axpy_dispatch_route(), Some(expected));
    };
    check(PER_CELL, GemmAxpyRoute::PerCell);
    check(CLASSICAL, GemmAxpyRoute::WholeGemm);
    check(Routes::AUTOMATIC, GemmAxpyRoute::WholeGemm);
}

#[test]
fn contiguous_overwrite_replaces_the_old_field_and_preserves_neighbors() {
    use gf2_core::gf2m::Gf2mField;
    let f = Gf2mField::gf256();
    let other = Gf2mField::gf65536();
    for (m, k, n, pad) in [(16, 16, 16, 0), (1, 65, 64, 3), (16, 0, 16, 0)] {
        let a = FieldMatrix::new(m, k, f.one());
        let b = FieldMatrix::new(k, n, f.one());
        for routes in [CLASSICAL, PER_CELL] {
            let mut out = FieldMatrix::new(m + 4, n + 2 * pad, other.one());
            let mut expected = out.clone();
            for i in 2..m + 2 {
                for j in pad..n + pad {
                    expected.set(
                        i,
                        j,
                        if k == 0 {
                            other.zero()
                        } else {
                            f.element((k % 2) as u64)
                        },
                    );
                }
            }
            {
                let mut outer = out.submat_mut(1..m + 3, ..);
                panel_gemm_into_view(
                    routes,
                    &a,
                    &b,
                    outer.submat_mut(1..m + 1, pad..pad + n),
                    PanelThreshold::Structural,
                );
            }
            assert_eq!(out, expected);
        }
    }
}

#[test]
fn contiguous_overwrite_recomputes_all_cells_after_a_decline() {
    use gf2_core::gf2m::Gf2mField;
    let f = Gf2mField::gf256();
    let equal = Gf2mField::gf256();
    assert!(!f.one().shares_handle(&equal.one()));
    let a = FieldMatrix::new(16, 17, f.one());
    let b = FieldMatrix::new(17, 16, equal.one());
    let mut out = FieldMatrix::new(16, 16, Gf2mField::gf65536().one());
    reset_last_gemm_axpy_dispatch_route();
    panel_gemm_into_view(
        CLASSICAL,
        &a,
        &b,
        out.submat_mut(.., ..),
        PanelThreshold::Structural,
    );

    assert_eq!(
        last_gemm_axpy_dispatch_route(),
        Some(GemmAxpyRoute::PerCell)
    );
    assert_eq!(out, FieldMatrix::new(16, 16, f.one()));
}

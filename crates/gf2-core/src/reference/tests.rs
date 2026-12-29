//! Execution checks use the same inputs as the public product conformance suites.

use super::*;
use crate::field::matrix::{
    gemm as ordinary, gemm_into_view_with_panel_threshold, gemm_with_panel_threshold, observe_gemm,
};
use crate::field::panel_gemm::{
    last_panel_observation, reset_panel_observation, PanelRoute, PanelThreshold,
};
use crate::field::ConstField;
use crate::gfp::Fp;
use crate::gfpn::{ConstQuotient, ConstQuotientConfig, CubicExt, ExtConfig, QuadraticExt};
use crate::tuning::{self, CoreSelectors, CoreTuning};
use crate::{carrier_families as carriers, core_tuning as support};

mod bit_backend;
mod bit_products;
#[path = "../../tests/support/byte_products.rs"]
mod byte_products;
mod krylov;
mod packing;
#[cfg(feature = "parallel")]
mod panel_schedule;
mod ple_windows;
#[cfg(feature = "simd")]
mod prime_products;
mod skinny_products;
#[path = "../../tests/support/tower_fields.rs"]
mod tower_fields;
#[path = "../../tests/support/tower_presentations.rs"]
#[allow(dead_code)]
mod tower_presentations;

const GENERAL: Routes = Routes::AUTOMATIC.with_karatsuba_fold(KaratsubaFold::General);
const BLOCK: Routes =
    Routes::AUTOMATIC.with_byte_prime_kernel(BytePrimeKernel::PortableRegisterBlock);

fn check_scalar_byte<const P: u64>(routes: Routes) {
    for [a, b] in carriers::prime_products::<P>() {
        let nonempty = a.rows() * a.cols() * b.cols() != 0;
        let (expected, observed) = observe_gemm(|| ordinary(&a, &b));
        assert_eq!(observed.byte_register_block, nonempty.then_some(false));
        let (product, observed) = observe_gemm(|| gemm(routes, &a, &b));
        assert_eq!(product, expected);
        assert_eq!(
            observed.byte_register_block,
            nonempty.then_some(routes == BLOCK)
        );
    }
}

fn gf251_product_conformance() {
    if !byte_products::byte_vectors() {
        check_scalar_byte::<251>(Routes::AUTOMATIC);
    }
}

fn check_byte_products() {
    if byte_products::byte_vectors() {
        return;
    }
    check_scalar_byte::<3>(Routes::AUTOMATIC);
    check_scalar_byte::<5>(Routes::AUTOMATIC);
    check_scalar_byte::<17>(Routes::AUTOMATIC);
    for routes in [Routes::AUTOMATIC, BLOCK] {
        check_scalar_byte::<7>(routes);
        check_scalar_byte::<251>(routes);
    }
    let zero = ConstQuotient::<2, carriers::Gf49A>::zero();
    let element = carriers::const_quotient(carriers::coordinate::<7>);
    for n in carriers::ORDERS {
        let a = carriers::random(n, 7, &zero, &element);
        let b = carriers::random(n, 8, &zero, &element);
        let predicted = panel_route(BLOCK, &zero, n, n, n, PanelThreshold::Structural);
        reset_panel_observation();
        let (_, observed) = observe_gemm(|| BLOCK.on(&a) * &b);
        assert_eq!(
            last_panel_observation().unwrap_or(PanelRoute::Generic),
            predicted
        );
        assert_eq!(
            observed.byte_register_block,
            (predicted != PanelRoute::Generic).then_some(true)
        );
    }
}

fn check_signed<F: ConstField>(a: &FieldMatrix<F>, b: &FieldMatrix<F>) {
    let oracle = gemm_with_panel_threshold(a, b, PanelThreshold::Generic);
    let (result, observed) = observe_gemm(|| ordinary(a, b));
    assert_eq!(result, oracle);
    assert_eq!(observed.signed_fold, Some(true));
    let (result, observed) = observe_gemm(|| GENERAL.on(a) * b);
    assert_eq!(result, oracle);
    assert_eq!(observed.signed_fold, Some(false));
}

#[test]
fn owned_products() {
    check_byte_products();
    let [a, b] = carriers::binary_product();
    // In characteristic two, the signed fold uses addition for both signs.
    check_signed(&a, &b);
    let [a, b] = tower_fields::signed_product();
    check_signed(&a, &b);
    let (_, observed) =
        observe_gemm(|| gemm_with_panel_threshold(&a, &b, PanelThreshold::EvaluationInterpolation));
    assert_eq!(observed.signed_fold, Some(false));
    let mut out = FieldMatrix::new(a.rows(), b.cols(), tower_fields::Fq2Fp7NegOne::zero());
    let (_, observed) = observe_gemm(|| {
        gemm_into_view_with_panel_threshold(
            &a,
            &b,
            out.submat_mut(.., ..),
            PanelThreshold::Karatsuba,
        )
    });
    assert_eq!(observed.signed_fold, Some(false));
    let unsigned = FieldMatrix::<ConstQuotient<2, carriers::Gf49A>>::identity(64);
    let (_, observed) = observe_gemm(|| ordinary(&unsigned, &unsigned));
    assert_eq!(observed.signed_fold, Some(false));
}

#[test]
fn flat_owned_panels_preserve_scoped_kernel_and_fold() {
    let [a, b] = tower_presentations::flat_owned_product();
    for (routes, signed) in tower_presentations::flat_product_routes() {
        let (_, observed) = observe_gemm(|| routes.on(&a) * &b);
        assert_eq!(observed.signed_fold, Some(signed));
        #[cfg(not(feature = "simd"))]
        assert_eq!(observed.byte_register_block, Some(!signed));
    }
}

#[cfg(feature = "parallel")]
#[test]
fn parallel_panel_batch_forwards_routes() {
    use crate::field::panel_gemm::{PanelProduct, PanelProductBatch};
    let [a, b] = tower_fields::batch_product();
    let mut pairs = [(&a, &b), (&b, &a)].map(|(a, b)| PanelProduct::new(a, b));
    let product: PanelProductBatch<_> = parallel_base_products;
    for (routes, signed) in [(Routes::AUTOMATIC, true), (GENERAL, false)] {
        let (_, observed) = observe_gemm(|| product(routes, &mut pairs, true, None));
        assert_eq!(observed.signed_fold, Some(signed));
    }
}

support::fresh_tuning_test!(conservative_owned_products, {
    tuning::install(support::prepared_core(CoreTuning::from_selectors(
        CoreSelectors::CONSERVATIVE,
    )))
    .unwrap();
    owned_products();
});

#[cfg(feature = "parallel")]
#[test]
fn scoped_serial_cap_and_generic_finish() {
    let [a, b] = carriers::degree_five_product(65, 64, 63);
    let routes = GENERAL
        .with_panel_schedule(
            PanelSchedule::AUTOMATIC
                .with_recursive_grain(Extent::Exactly(NonZeroUsize::MIN))
                .with_min_transform_bytes(Extent::Exactly(NonZeroUsize::MIN)),
        )
        .with_panel_batch_cap(PanelBatchCap::AtMost(NonZeroUsize::MIN));
    let (_, observed) = observe_gemm(|| routes.on(&a) * &b);
    assert_eq!(observed.signed_fold, Some(false));
}

#[test]
fn dense_transposed_matvec_uses_the_forced_tile() {
    use crate::field::resources::ResourcePolicy;
    use crate::gf2m::Gf2mField;

    let field = Gf2mField::gf256();
    let other = Gf2mField::gf256().with_resources(ResourcePolicy::Prohibit);
    let a = bit_products::random(17, 7, 149, |x| field.element(x % 256));
    for rhs in [&field, &other] {
        let x: FieldVec<_> = (0..17).map(|i| rhs.element(i)).collect();
        let routes = Routes::AUTOMATIC.with_transpose_tile(bit_products::exactly(3));
        let (actual, seen) = observe_gemm(|| routes.on(&a).matvec_transpose(&x));
        assert_eq!(actual, a.matvec_transpose(&x));
        assert_eq!(seen.transpose_tile, Some(3));
    }
}

#[cfg(feature = "test-support")]
#[test]
fn quiet_axpy_uses_the_forced_tile_without_recording_dispatch() {
    let a = bit_products::random(7, 9, 149, Fp::<31>::new);
    let b = bit_products::random(9, 5, 151, Fp::<31>::new);
    let mut out = FieldMatrix::new(7, 5, Fp::new(1));
    let (_, recorded) = observe_gemm(|| matrix::run_gemm_axpy_dispatch_for_test(&a, &b, &mut out));
    assert!(!recorded.tiles().is_empty());
    let expected = out.clone();
    out.as_data_mut_slice().fill(Fp::new(1));
    let routes = Routes::AUTOMATIC.with_transpose_tile(bit_products::exactly(3));
    let (_, quiet) = observe_gemm(|| run_gemm_axpy_quiet_for_test(routes, &a, &b, &mut out));
    assert_eq!(out, expected);
    assert!(quiet.tiles().is_empty());
    assert_eq!(quiet.transpose_tile, Some(3));
}

fn check_quotient_axpy(vector: bool) {
    type F = ConstQuotient<2, carriers::Gf961>;
    let mut a = bit_products::random(
        2,
        17,
        179,
        carriers::const_quotient::<2, carriers::Gf961>(Fp::new),
    );
    let factor = F::new([Fp::new(2), Fp::new(0)]);
    let mut expected = a.clone();
    expected.axpy_row(1, 0, factor);
    let routes = Routes::AUTOMATIC.with_byte_panels(bit_products::exactly(3));
    let seen = if vector {
        let rhs = a.row(0).to_vec().into();
        let mut dst = a.row(1).to_vec().into();
        let (_, seen) = observe_gemm(|| axpy(routes, &mut dst, &factor, &rhs));
        assert_eq!(dst.as_slice(), expected.row(1));
        seen
    } else {
        let (_, seen) = observe_gemm(|| axpy_row(routes, &mut a, 1, 0, factor));
        assert_eq!(a, expected);
        seen
    };
    assert_eq!(seen.byte_panel_cols, Some(3));
}

#[test]
fn vector_axpy_uses_the_forced_byte_panels() {
    check_quotient_axpy(true);
}

#[test]
fn row_axpy_uses_the_forced_byte_panels() {
    check_quotient_axpy(false);
}

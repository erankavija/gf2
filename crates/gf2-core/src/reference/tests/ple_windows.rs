//! Column windows that forced decompositions take, with the ordinary results.

use super::bit_products::{exactly, random};
use super::*;
use crate::field::ple::{
    last_effective_ple_base_route, max_effective_panel_dispatch_cols,
    reset_last_effective_ple_base_route, reset_max_effective_panel_dispatch_cols, PleBaseRoute,
};
use crate::field::PlePanelLane;

const ORDER: usize = 192;

fn shaped(shape: PleShape) -> Routes {
    Routes::AUTOMATIC.with_ple(shape)
}

/// The scalar base and the widest panel kernel window of one decomposition,
/// whose factors equal the ordinary ones.
fn windows<const P: u64>(
    routes: Routes,
    a: &FieldMatrix<Fp<P>>,
) -> ((usize, PleBaseRoute), Option<usize>) {
    let expected = a.clone().ple();
    reset_last_effective_ple_base_route();
    reset_max_effective_panel_dispatch_cols();
    assert_eq!(routes.on(a).ple(), expected, "GF({P}) {routes:?}");
    (
        last_effective_ple_base_route().unwrap(),
        max_effective_panel_dispatch_cols(),
    )
}

fn check_windows<const P: u64>() {
    let a = random(ORDER, ORDER, 109, Fp::<P>::new);
    let any = PleShape::AUTOMATIC;
    let ((_, base), _) = windows(shaped(any.with_scalar_base(exactly(1))), &a);
    assert_eq!(base, PleBaseRoute::BlockRecursive);
    let (scalar, panel) = windows(shaped(any.with_scalar_base(exactly(ORDER))), &a);
    assert_eq!(scalar, (ORDER, PleBaseRoute::ScalarBase));
    assert_eq!(panel, None);

    let lane = <Fp<P> as FiniteField>::simd_ple_panel_lane(
        Gf256Product::Automatic,
        a.as_data_slice().first(),
    );
    let (_, ordinary) = windows(Routes::AUTOMATIC, &a);
    let Some(ordinary) = ordinary else {
        return;
    };
    let (_, panel) = windows(shaped(any.with_panel_base(exactly(8))), &a);
    assert!(panel.is_some_and(|cols| cols <= 8 && cols < ordinary));
    // A lane narrower than the panel base bounds the walk, and the other lane
    // leaves this carrier alone.
    let byte = any.with_byte_lane(BytePanelLane::MaxCols(NonZeroUsize::new(16).unwrap()));
    let u16 = any.with_u16_lane(exactly(16));
    let (own, other) = match lane.unwrap() {
        PlePanelLane::Byte => (byte, u16),
        PlePanelLane::U16 => (u16, byte),
    };
    let own = own.with_panel_base(exactly(128));
    let (_, panel) = windows(shaped(own), &a);
    assert!(panel.is_some_and(|cols| cols <= 16 && cols < ordinary));
    assert_eq!(windows(shaped(other), &a).1, Some(ordinary));
}

#[cfg(feature = "simd")]
fn check_binary64<const P: u64>() {
    let order = tuning::active().prime_route().resident_min_order();
    let disabled = shaped(PleShape::AUTOMATIC.with_byte_lane(BytePanelLane::Disabled));
    let available = gf2_kernels_simd::fp_medium_f64::detect().is_some()
        && Fp::<P>::simd_ple_panel_lane(Gf256Product::Automatic, None) == Some(PlePanelLane::Byte);
    for n in [order - 1, order] {
        let a = random(n, n, 113, Fp::<P>::new);
        let expected = (a.clone().ple(), a.rref(), a.inv());
        for routes in [disabled, Routes::AUTOMATIC] {
            let on = routes.on(&a);
            let (ple, p) = observe_gemm(|| on.ple());
            let (rref, r) = observe_gemm(|| on.rref());
            let (inv, i) = observe_gemm(|| on.inv());
            assert_eq!((ple, rref, inv), expected, "GF({P}) {routes:?}");
            for seen in [p, r, i] {
                assert_eq!(
                    seen.resident_factor,
                    available && n == order && routes == disabled,
                    "GF({P}) {n} {routes:?}"
                );
            }
        }
    }
}

/// No profile is installed: the choice alone selects the binary64 strips.
#[cfg(feature = "simd")]
#[test]
fn byte_primes_factor_in_binary64_without_their_panel_lane() {
    assert_eq!(*tuning::active(), CoreTuning::CONSERVATIVE);
    check_binary64::<7>();
    check_binary64::<251>();
}

#[test]
fn decompositions_take_the_forced_windows() {
    check_windows::<7>();
    check_windows::<251>();
    check_windows::<65521>();
    check_windows::<4_294_967_291>();
}

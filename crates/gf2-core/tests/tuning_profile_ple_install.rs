//! Per-call panel width and PLE reconstruction.

use gf2_core::field::matrix::gemm;
use gf2_core::field::ple::PlePanelRoute;
use gf2_core::field::test_random_matrix::random_fp;
use gf2_core::field::PlePanelLane;
use gf2_core::reference::{self, Extent, PleShape, Routes};

#[test]
fn narrow_panels_recurse() {
    let width: usize = 32;
    let routes = Routes::AUTOMATIC
        .with_ple(PleShape::AUTOMATIC.with_panel_base(Extent::Exactly(width.try_into().unwrap())));
    let ple_panel_route = |lane, win| reference::ple_panel_route(routes, lane, win);
    let conservative_panel =
        gf2_kernels_simd::fp_small_panel::KC.min(gf2_kernels_simd::fp_medium_ple::KC_U16);
    assert_eq!(
        ple_panel_route(Some(PlePanelLane::Byte), width),
        PlePanelRoute::PanelBase,
        "the widest window the panel base handles directly is the forced width"
    );
    assert_eq!(
        ple_panel_route(Some(PlePanelLane::Byte), width + 1),
        PlePanelRoute::SubPanelRecursion
    );

    assert_eq!(
        ple_panel_route(Some(PlePanelLane::Byte), conservative_panel),
        PlePanelRoute::SubPanelRecursion,
        "the conservative panel width now splits into sub-panels"
    );

    // A window wider than the forced panel width drives the sub-panel
    // recursion on hosts whose `Fp<251>` exposes a SIMD panel lane, and the
    // recursive trsm + gemm split elsewhere; both reconstruct their input.
    let a = random_fp::<251>(96, 96, 0x9E01);
    let factors = routes.on(&a).ple();
    let rank = factors.rank();
    let (p, l, e) = factors.into_factors();
    assert_eq!(l.cols(), rank);
    assert_eq!(e.rows(), rank);
    assert_eq!(p.apply(&gemm(&l, &e)), a, "P · L · E != A");
}

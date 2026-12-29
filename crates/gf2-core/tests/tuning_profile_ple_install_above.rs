//! Per-call panel width and PLE reconstruction.

use gf2_core::field::matrix::gemm;
use gf2_core::field::ple::PlePanelRoute;
use gf2_core::field::test_random_matrix::random_fp;
use gf2_core::field::PlePanelLane;
use gf2_core::reference::{self, Extent, PleShape, Routes};

#[test]
fn unbounded_panel_avoids_subpanel_recursion() {
    let width: usize = usize::MAX;
    let routes = Routes::AUTOMATIC
        .with_ple(PleShape::AUTOMATIC.with_panel_base(Extent::Exactly(width.try_into().unwrap())));
    let ple_panel_route = |lane, win| reference::ple_panel_route(routes, lane, win);
    let conservative_panel =
        gf2_kernels_simd::fp_small_panel::KC.min(gf2_kernels_simd::fp_medium_ple::KC_U16);
    assert_eq!(
        ple_panel_route(Some(PlePanelLane::Byte), conservative_panel + 1),
        PlePanelRoute::PanelBase,
        "a window above the conservative width no longer splits into sub-panels"
    );
    // With width = usize::MAX no window takes the sub-panel
    // walk; a window this wide also exceeds the byte lane's own width, so it
    // takes the recursive split.
    assert_eq!(
        ple_panel_route(Some(PlePanelLane::Byte), usize::MAX),
        PlePanelRoute::RecursiveSplit
    );

    // A window wider than the conservative panel width takes the panel-base
    // and recursive-split arms instead of the sub-panel recursion.
    let a = random_fp::<251>(300, 300, 0x9F01);
    let factors = routes.on(&a).ple();
    let rank = factors.rank();
    let (p, l, e) = factors.into_factors();
    assert_eq!(l.cols(), rank);
    assert_eq!(e.rows(), rank);
    assert_eq!(p.apply(&gemm(&l, &e)), a, "P · L · E != A");
}

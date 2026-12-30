//! A narrowed u16 lane leaves the byte width unchanged.

use gf2_core::field::matrix::gemm;
use gf2_core::field::ple::PlePanelRoute;
use gf2_core::field::test_random_matrix::random_fp;
use gf2_core::field::{FiniteField, PlePanelLane};
use gf2_core::gfp::Fp;
use gf2_core::reference::{self, Extent, Gf256Product, PleShape, Routes};

#[test]
fn narrowed_u16_lane_bounds_the_panel_window() {
    let u16_width: usize = 32;
    let panel_base =
        gf2_kernels_simd::fp_small_panel::KC.min(gf2_kernels_simd::fp_medium_ple::KC_U16);
    let routes = Routes::AUTOMATIC.with_ple(
        PleShape::AUTOMATIC
            .with_u16_lane(Extent::Exactly(u16_width.try_into().unwrap()))
            .with_scalar_base(Extent::Exactly((u16_width + 1).try_into().unwrap())),
    );
    let ple_panel_route = |lane, win| reference::ple_panel_route(routes, lane, win);
    assert!(u16_width < panel_base);
    assert_eq!(
        ple_panel_route(Some(PlePanelLane::U16), u16_width),
        PlePanelRoute::PanelBase,
        "the widest window the u16-lane kernel takes in one shot is the field value"
    );
    assert_eq!(
        ple_panel_route(Some(PlePanelLane::U16), u16_width + 1),
        PlePanelRoute::RecursiveSplit,
        "a window above the u16 lane's width takes the halving split, not the kernel"
    );
    assert_eq!(
        ple_panel_route(Some(PlePanelLane::U16), panel_base + 1),
        PlePanelRoute::SubPanelRecursion,
        "above the panel base width the walk uses lane-sized sub-panels"
    );

    assert_eq!(
        ple_panel_route(Some(PlePanelLane::Byte), u16_width + 1),
        PlePanelRoute::PanelBase,
        "the window the u16 lane declines still reaches the byte-lane kernel"
    );

    // A carrier that registers no panel kernel reaches no panel arm at any
    // width, whatever the lane fields hold.
    assert_eq!(
        ple_panel_route(None, u16_width),
        PlePanelRoute::RecursiveSplit
    );

    // `Fp<65521>` registers the u16 lane on a host with the `simd` feature and
    // AVX2, and no lane otherwise; the expectation follows that gate.
    let lane = <Fp<65521> as FiniteField>::simd_ple_panel_lane(Gf256Product::Automatic, None);
    assert!(lane.is_none() || lane == Some(PlePanelLane::U16));
    assert_eq!(
        ple_panel_route(lane, u16_width / 2),
        if lane.is_some() {
            PlePanelRoute::PanelBase
        } else {
            PlePanelRoute::RecursiveSplit
        }
    );
    assert_eq!(
        ple_panel_route(lane, u16_width + 1),
        PlePanelRoute::RecursiveSplit,
        "above the forced width the halving split takes the window on every host"
    );

    let a = random_fp::<65521>(96, panel_base + 1, 0xC701);
    let factors = routes.on(&a).ple();
    let rank = factors.rank();
    let (p, l, e) = factors.into_factors();
    assert_eq!(l.cols(), rank);
    assert_eq!(e.rows(), rank);
    assert_eq!(p.apply(&gemm(&l, &e)), a, "P · L · E != A");
}

//! A narrowed byte panel lane leaves the u16 width unchanged.

#[path = "support/core_tuning.rs"]
mod support;

use gf2_core::field::matrix::gemm;
use gf2_core::field::ple::{
    max_effective_panel_dispatch_cols, reset_max_effective_panel_dispatch_cols, PlePanelRoute,
};
use gf2_core::field::test_random_matrix::random_fp;
use gf2_core::field::{FiniteField, PlePanelLane};
use gf2_core::gfp::Fp;
use gf2_core::reference::{self, BytePanelLane, Extent, Gf256Product, PleShape, Routes};
use gf2_core::tuning;

fn panel_base() -> usize {
    gf2_kernels_simd::fp_small_panel::KC.min(gf2_kernels_simd::fp_medium_ple::KC_U16)
}

fn check_byte_walk(routes: Routes, width: usize) {
    let n = gf2_kernels_simd::fp_small_panel::KC - 1;
    reset_max_effective_panel_dispatch_cols();
    let a = random_fp::<251>(n, n, 0xB703);
    let (p, l, e) = routes.on(&a).ple().into_factors();
    assert_eq!(p.apply(&gemm(&l, &e)), a);
    let lane = Fp::<251>::simd_ple_panel_lane(Gf256Product::Automatic, None);
    assert_eq!(max_effective_panel_dispatch_cols(), lane.map(|_| width));
}

support::fresh_tuning_test!(
    forced_byte_lane_width_bounds_the_byte_lane_panel_window,
    {
        let byte: usize = 64;
        let panel_base = panel_base();
        let routes = Routes::AUTOMATIC.with_ple(
            PleShape::AUTOMATIC.with_byte_lane(BytePanelLane::MaxCols(byte.try_into().unwrap())),
        );
        let ple_panel_route = |lane, win| reference::ple_panel_route(routes, lane, win);
        assert!(byte < panel_base);
        assert_eq!(
            ple_panel_route(Some(PlePanelLane::Byte), byte),
            PlePanelRoute::PanelBase,
            "the widest window the byte-lane kernel takes in one shot is the field value"
        );
        assert_eq!(
            ple_panel_route(Some(PlePanelLane::Byte), byte + 1),
            PlePanelRoute::RecursiveSplit,
            "a window above the byte lane's width takes the halving split, not the kernel"
        );
        assert_eq!(
            ple_panel_route(Some(PlePanelLane::Byte), panel_base + 1),
            PlePanelRoute::SubPanelRecursion,
            "above the panel base width the walk uses lane-sized sub-panels"
        );

        let u16_width = gf2_kernels_simd::fp_medium_ple::KC_U16;
        assert!(u16_width > byte);
        assert_eq!(
            ple_panel_route(Some(PlePanelLane::U16), byte + 1),
            PlePanelRoute::PanelBase,
            "the window the byte lane declines still reaches the u16-lane kernel"
        );
        assert_eq!(
            ple_panel_route(Some(PlePanelLane::U16), u16_width),
            PlePanelRoute::PanelBase
        );

        // A carrier that registers no panel kernel reaches no panel arm at any
        // width, whatever the lane fields hold.
        assert_eq!(ple_panel_route(None, byte), PlePanelRoute::RecursiveSplit);
        assert_eq!(ple_panel_route(None, 1), PlePanelRoute::RecursiveSplit);

        // `Fp<251>` registers the byte lane on a host with the `simd` feature and
        // AVX2, and no lane otherwise; the expectation follows that gate.
        let lane = <Fp<251> as FiniteField>::simd_ple_panel_lane(Gf256Product::Automatic, None);
        assert!(lane.is_none() || lane == Some(PlePanelLane::Byte));
        assert_eq!(
            ple_panel_route(lane, byte / 2),
            if lane.is_some() {
                PlePanelRoute::PanelBase
            } else {
                PlePanelRoute::RecursiveSplit
            }
        );
        assert_eq!(
            ple_panel_route(lane, byte + 1),
            PlePanelRoute::RecursiveSplit,
            "above the forced width the halving split takes the window on every host"
        );

        // A wide, ragged window reaches the forced lane ceiling on the walk.
        reset_max_effective_panel_dispatch_cols();
        let a = random_fp::<251>(96, 257, 0xB702);
        let factors = routes.on(&a).ple();
        let rank = factors.rank();
        let (p, l, e) = factors.into_factors();
        assert_eq!(l.cols(), rank);
        assert_eq!(e.rows(), rank);
        assert_eq!(p.apply(&gemm(&l, &e)), a, "P · L · E != A (wide)");
        match max_effective_panel_dispatch_cols() {
            Some(widest) => {
                assert!(lane.is_some(), "panel dispatch observed without a lane");
                assert_eq!(widest, byte);
            }
            None => assert!(
                lane.is_none(),
                "a byte-lane carrier must reach the panel kernel on this shape"
            ),
        }

        let a = random_fp::<251>(96, 96, 0xB701);
        let factors = routes.on(&a).ple();
        let rank = factors.rank();
        let (p, l, e) = factors.into_factors();
        assert_eq!(l.cols(), rank);
        assert_eq!(e.rows(), rank);
        assert_eq!(p.apply(&gemm(&l, &e)), a, "P · L · E != A");
    },
    unrelated_profile_preserves_the_byte_walk,
    {
        use gf2_kernels_simd::{
            fp_small_f32::{detect, N_R},
            fp_small_panel::{KC, NR},
        };
        let width = if detect().is_some() {
            KC * NR / size_of::<[f32; N_R]>()
        } else {
            panel_base()
        };
        tuning::install(
            support::prepared_core_json(r#"{"gemm":{"panel_workspace_retention_bytes":3}}"#)
                .unwrap(),
        )
        .unwrap();
        check_byte_walk(Routes::AUTOMATIC, width);
    },
    explicit_panel_base_overrides_the_byte_walk,
    {
        let width = panel_base();
        let routes = Routes::AUTOMATIC.with_ple(
            PleShape::AUTOMATIC.with_panel_base(Extent::Exactly(width.try_into().unwrap())),
        );
        check_byte_walk(routes, width);
    }
);

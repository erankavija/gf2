//! PLE route observation under an installed tuning profile whose panel width
//! sits below the conservative default.
//! `tuning::install` resolves once per process, so the above-default half of
//! the boundary lives in `tuning_profile_ple_install_above.rs`.

#[path = "support/core_tuning.rs"]
mod support;

use gf2_core::field::matrix::gemm;
use gf2_core::field::ple::{ple_panel_route, PlePanelRoute};
use gf2_core::field::test_random_matrix::random_fp;
use gf2_core::field::PlePanelLane;
use gf2_core::tuning::{self, CoreTuning};

support::fresh_tuning_test!(installed_ple_profile_lowers_the_panel_boundary, {
    let text = r#"
    {
        "ple": {
          "panel_base_max_cols": 32
        }
      }"#;
    let profile = support::prepared_core_json(text).expect("test profile is valid");
    assert_eq!(tuning::install(profile), Ok(()));
    let active_tuning = tuning::active();
    let ple = active_tuning.ple();
    assert_eq!(ple.panel_base_max_cols(), 32);

    let panel_base_max_cols = ple.panel_base_max_cols();
    assert_eq!(
        ple_panel_route(Some(PlePanelLane::Byte), panel_base_max_cols),
        PlePanelRoute::PanelBase,
        "the widest window the panel base handles directly is the field value"
    );
    assert_eq!(
        ple_panel_route(Some(PlePanelLane::Byte), panel_base_max_cols + 1),
        PlePanelRoute::SubPanelRecursion
    );
    let conservative_panel = CoreTuning::CONSERVATIVE.ple().panel_base_max_cols();
    assert_eq!(
        ple_panel_route(Some(PlePanelLane::Byte), conservative_panel),
        PlePanelRoute::SubPanelRecursion,
        "the conservative panel width now splits into sub-panels"
    );

    // A window wider than the installed panel width drives the sub-panel
    // recursion on hosts whose `Fp<251>` exposes a SIMD panel lane, and the
    // recursive trsm + gemm split elsewhere; both reconstruct their input.
    let a = random_fp::<251>(96, 96, 0x9E01);
    let factors = a.clone().ple();
    let rank = factors.rank();
    let (p, l, e) = factors.into_factors();
    assert_eq!(l.cols(), rank);
    assert_eq!(e.rows(), rank);
    assert_eq!(p.apply(&gemm(&l, &e)), a, "P · L · E != A");
});

//! PLE route observation under an installed tuning profile that pushes the
//! panel width to `usize::MAX`, an ordinary admissible value that disables the
//! sub-panel recursion for every finite operand. The below-default half of the
//! boundary lives in `tuning_profile_ple_install.rs`.

#[path = "support/core_tuning.rs"]
mod support;

use gf2_core::field::matrix::gemm;
use gf2_core::field::ple::{ple_panel_route, PlePanelRoute};
use gf2_core::field::test_random_matrix::random_fp;
use gf2_core::field::PlePanelLane;
use gf2_core::tuning::{self, CoreTuning};

support::fresh_tuning_test!(
    installed_ple_profile_raises_the_panel_boundary_to_the_usize_ceiling,
    {
        let text = r#"
    {
        "ple": {
          "panel_base_max_cols": 18446744073709551615
        }
      }"#;
        let profile = support::prepared_core_json(text).expect("test profile is valid");
        assert_eq!(tuning::install(profile), Ok(()));
        let active_tuning = tuning::active();
        let ple = active_tuning.ple();
        assert_eq!(ple.panel_base_max_cols(), usize::MAX);

        let conservative_panel = CoreTuning::CONSERVATIVE.ple().panel_base_max_cols();
        assert_eq!(
            ple_panel_route(Some(PlePanelLane::Byte), conservative_panel + 1),
            PlePanelRoute::PanelBase,
            "a window above the conservative width no longer splits into sub-panels"
        );
        // With panel_base_max_cols = usize::MAX no window takes the sub-panel
        // walk; a window this wide also exceeds the byte lane's own width, so it
        // takes the recursive split.
        assert_eq!(
            ple_panel_route(Some(PlePanelLane::Byte), usize::MAX),
            PlePanelRoute::RecursiveSplit
        );

        // A window wider than the conservative panel width takes the panel-base
        // and recursive-split arms instead of the sub-panel recursion.
        let a = random_fp::<251>(300, 300, 0x9F01);
        let factors = a.clone().ple();
        let rank = factors.rank();
        let (p, l, e) = factors.into_factors();
        assert_eq!(l.cols(), rank);
        assert_eq!(e.rows(), rank);
        assert_eq!(p.apply(&gemm(&l, &e)), a, "P · L · E != A");
    }
);

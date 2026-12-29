//! Installation of a core tuning profile.

#[path = "support/core_tuning.rs"]
mod support;

use gf2_core::tuning::{self, CoreTuning};

support::fresh_tuning_test!(installs_profile_before_active_resolution, {
    let text = r#"
        {"gemm": {"panel_workspace_retention_bytes": 16}, "bit_matrix": {"transpose_macro_tile_blocks": 7}}"#;
    let profile = support::prepared_core_json(text).unwrap();
    assert_eq!(tuning::install(profile), Ok(()));
    assert_eq!(
        tuning::active().gemm().panel_workspace_retention_bytes(),
        Some(16)
    );
    assert_eq!(
        tuning::active().bit_matrix().transpose_macro_tile_blocks(),
        Some(7)
    );
    assert!(tuning::install(support::prepared_core(CoreTuning::CONSERVATIVE)).is_err());
});

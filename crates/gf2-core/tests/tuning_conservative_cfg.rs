//! Installed thresholds leave compile-time and structural choices unchanged.

#![cfg(feature = "test-support")]

#[path = "support/core_tuning.rs"]
mod support;

use gf2_core::field::matrix::structural_gemm_tiles;
use gf2_core::field::vec::selected_dot_chunk_len;
use gf2_core::matrix::matvec_route;
use gf2_core::tuning;

support::fresh_tuning_test!(compiled_choices_survive_threshold_overrides, {
    let choices = || {
        (
            structural_gemm_tiles::<gf2_core::gfp::Fp<7>>(65, 192, 129),
            selected_dot_chunk_len(),
            [0, 1, 7, 8, 9, 63, 64, 65].map(matvec_route),
        )
    };
    let before = choices();
    let profile = support::prepared_core_json(
        r#"{"gemm":{"panel_workspace_retention_bytes":19},"bit_matrix":{"transpose_macro_tile_blocks":3}}"#,
    )
    .unwrap();
    tuning::install(profile).unwrap();
    assert_eq!(
        tuning::active().gemm().panel_workspace_retention_bytes(),
        Some(19)
    );
    assert_eq!(
        tuning::active().bit_matrix().transpose_macro_tile_blocks(),
        Some(3)
    );
    assert_eq!(choices(), before);
});

//! The compiled GEMM tile pair is the conservative table's and ignores a
//! runtime profile.

#![cfg(feature = "test-support")]

#[path = "support/core_tuning.rs"]
mod support;

use gf2_core::field::matrix::selected_gemm_tiles;
use gf2_core::tuning::{self, CoreTuning};

support::fresh_tuning_test!(conservative_gemm_tiles_are_unconditional, {
    let conservative = (
        CoreTuning::CONSERVATIVE.gemm().row_tile(),
        CoreTuning::CONSERVATIVE.gemm().col_tile(),
    );
    assert_eq!(
        selected_gemm_tiles(),
        conservative,
        "the build must select the conservative pair"
    );

    let selected_before_install = selected_gemm_tiles();
    let profile = support::prepared_core_json(r#"{"gemm":{"row_tile":16,"col_tile":32}}"#)
        .expect("finite runtime profile is valid");
    tuning::install(profile).expect("fresh process has no installed profile");
    assert_eq!(
        (
            tuning::active().gemm().row_tile(),
            tuning::active().gemm().col_tile(),
        ),
        (16, 32),
    );
    assert_eq!(selected_gemm_tiles(), selected_before_install);
});

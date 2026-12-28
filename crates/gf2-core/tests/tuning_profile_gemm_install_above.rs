//! GEMM AXPY route observation under an installed profile whose volume
//! boundary is above the conservative default.

#[path = "support/core_tuning.rs"]
mod support;

use gf2_core::field::matrix::{
    gemm_axpy_route, gemm_into_view_with_panel_threshold, last_gemm_axpy_dispatch_route,
    reset_last_gemm_axpy_dispatch_route, run_gemm_axpy_dispatch_for_test, FieldMatrix,
    GemmAxpyRoute,
};
use gf2_core::gfp::Fp;
use gf2_core::tuning::{self, CoreTuning};

support::fresh_tuning_test!(installed_gemm_profile_raises_axpy_volume_boundary, {
    let profile = support::prepared_core_json(
        r#"
        {"gemm": {"axpy_fast_path_min_volume": 8192}}"#,
    )
    .expect("test profile is valid");
    assert_eq!(tuning::install(profile), Ok(()));
    let active_tuning = tuning::active();
    let gemm = active_tuning.gemm();
    assert_eq!(gemm.axpy_fast_path_min_volume(), 8192);

    let conservative_boundary = CoreTuning::CONSERVATIVE.gemm().axpy_fast_path_min_volume();
    assert_eq!(conservative_boundary, 16 * 16 * 16);
    assert_eq!(
        gemm_axpy_route(16, 16, 16),
        GemmAxpyRoute::PerCell,
        "the conservative boundary must no longer select the whole-GEMM route"
    );

    let a = FieldMatrix::<Fp<7>>::identity(16);
    for (n, expected) in [
        (31, GemmAxpyRoute::PerCell),
        (32, GemmAxpyRoute::WholeGemm),
        (33, GemmAxpyRoute::WholeGemm),
    ] {
        assert_eq!(gemm_axpy_route(16, 16, n), expected);

        let b = FieldMatrix::new(16, n, Fp::<7>::new(3));
        let mut out = FieldMatrix::zeros(16, n);
        reset_last_gemm_axpy_dispatch_route();
        run_gemm_axpy_dispatch_for_test(&a, &b, &mut out);
        assert_eq!(out, b);
        assert_eq!(last_gemm_axpy_dispatch_route(), Some(expected));

        let mut out = FieldMatrix::zeros(16, n);
        reset_last_gemm_axpy_dispatch_route();
        gemm_into_view_with_panel_threshold(
            &a,
            &b,
            out.submat_mut(.., ..),
            gf2_core::field::panel_gemm::PanelThreshold::Structural,
        );
        assert_eq!(out, b);
        assert_eq!(last_gemm_axpy_dispatch_route(), Some(expected));
    }

    let high_bit = usize::MAX / 2 + 1;
    assert_eq!(gemm_axpy_route(2, high_bit, 1), GemmAxpyRoute::WholeGemm);
    assert_eq!(gemm_axpy_route(2, 1, high_bit), GemmAxpyRoute::WholeGemm);
    assert_eq!(gemm_axpy_route(0, 2, high_bit), GemmAxpyRoute::PerCell);
    assert_eq!(gemm_axpy_route(2, 0, high_bit), GemmAxpyRoute::PerCell);
    assert_eq!(gemm_axpy_route(2, high_bit, 0), GemmAxpyRoute::PerCell);
});

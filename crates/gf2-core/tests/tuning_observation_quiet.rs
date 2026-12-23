//! Observation-free specialization of the complete solve subtree.

#![cfg(all(feature = "test-support", feature = "tuning-profile"))]

#[path = "support/core_tuning.rs"]
mod support;

use gf2_core::field::matrix::{
    last_gemm_axpy_dispatch_route, observe_gemm, reset_last_gemm_axpy_dispatch_route, FieldMatrix,
    GemmAxpyRoute, GemmTileSite,
};
use gf2_core::field::ple::{
    last_effective_ple_base_route, max_effective_panel_dispatch_cols,
    reset_last_effective_ple_base_route, reset_max_effective_panel_dispatch_cols, PleBaseRoute,
};
use gf2_core::field::triangular::{
    last_effective_triangular_route, last_effective_trsm_panel_rows,
    reset_last_effective_triangular_route, reset_last_effective_trsm_panel_rows, TriangularRoute,
};
use gf2_core::field::FiniteField;
use gf2_core::gfp::Fp;
use gf2_core::reference::{Routes, TriangularLeaf};
use gf2_core::tuning;
use std::num::NonZeroUsize;

fn fixture(n: usize) -> FieldMatrix<Fp<251>> {
    let mut matrix = FieldMatrix::zeros(n, n);
    for row in 0..n {
        for col in 0..n {
            matrix.set(row, col, Fp::<251>::new((7 + 13 * row + 19 * col) as u64));
        }
    }
    matrix
}

support::fresh_tuning_test!(quiet_solve_matches_recorded_blocked_solve, {
    let profile = support::prepared_core_json(
        r#"{"triangular":{"trsm_blocked_min_dim":0,"trsm_panel_rows":8}}"#,
    )
    .expect("blocked solve profile is valid");
    tuning::install(profile).expect("fresh process has no installed profile");

    let a = FieldMatrix::<Fp<251>>::identity(17);
    let b = fixture(17);

    reset_last_gemm_axpy_dispatch_route();
    reset_last_effective_triangular_route();
    reset_last_effective_trsm_panel_rows();
    reset_max_effective_panel_dispatch_cols();
    reset_last_effective_ple_base_route();
    let leaf = NonZeroUsize::new(2).unwrap();
    let forced = Routes::AUTOMATIC.with_triangular_leaf(TriangularLeaf::MaxDim(leaf));
    let (recorded, observation) = observe_gemm(|| forced.on(&a).solve_batch(&b));
    let recorded = recorded.expect("identity coefficient matrix is invertible");

    assert_eq!(
        last_effective_triangular_route(),
        Some((2, TriangularRoute::Recursive)),
        "the recorded solve must publish its completed top-level triangular route"
    );
    assert_eq!(
        last_effective_ple_base_route(),
        Some((1, PleBaseRoute::BlockRecursive)),
        "the recorded solve must publish its PLE preparation's top-level base route"
    );
    if <Fp<251> as FiniteField>::gemm_capability(Routes::AUTOMATIC, 0, 0, 0).classical {
        assert_eq!(
            last_effective_trsm_panel_rows(),
            Some(8),
            "the capable recorded solve must publish the installed blocked panel width"
        );
    } else {
        assert_eq!(
            last_effective_trsm_panel_rows(),
            None,
            "the fallback recorded solve must stay on recursive TRSM"
        );
    }
    if <Fp<251> as FiniteField>::simd_ple_panel_lane(None).is_some() {
        assert_eq!(
            max_effective_panel_dispatch_cols(),
            Some(17),
            "the capable recorded solve must publish its full-width PLE panel"
        );
    } else {
        assert_eq!(
            max_effective_panel_dispatch_cols(),
            None,
            "the fallback recorded solve has no PLE panel dispatch to publish"
        );
    }
    assert_eq!(
        last_gemm_axpy_dispatch_route(),
        Some(GemmAxpyRoute::PerCell),
        "the recorded solve's sub-threshold updates must publish their effective fallback route"
    );
    assert!(
        observation
            .tiles()
            .iter()
            .any(|observation| observation.site == GemmTileSite::MatrixGemmAxpyIntoView),
        "the recorded solve must publish the tile consumed by its GEMM updates"
    );

    reset_last_gemm_axpy_dispatch_route();
    reset_last_effective_triangular_route();
    reset_last_effective_trsm_panel_rows();
    reset_max_effective_panel_dispatch_cols();
    reset_last_effective_ple_base_route();
    let (quiet, observation) = observe_gemm(|| forced.on(&a).solve_batch_quiet_for_test(&b));
    let quiet = quiet.expect("quiet specialization preserves invertibility");

    assert_eq!(quiet, recorded);
    assert!(observation.tiles().is_empty());
    assert_eq!(last_gemm_axpy_dispatch_route(), None);
    assert_eq!(last_effective_triangular_route(), None);
    assert_eq!(last_effective_trsm_panel_rows(), None);
    assert_eq!(max_effective_panel_dispatch_cols(), None);
    assert_eq!(last_effective_ple_base_route(), None);

    reset_last_effective_ple_base_route();
    let recorded_ple = forced.on(&b).ple();
    let rank = recorded_ple.rank();
    assert_eq!(
        last_effective_ple_base_route(),
        Some((1, PleBaseRoute::BlockRecursive))
    );
    reset_last_effective_ple_base_route();
    reset_last_gemm_axpy_dispatch_route();
    reset_last_effective_triangular_route();
    reset_max_effective_panel_dispatch_cols();
    let (quiet_ple, observation) = observe_gemm(|| forced.on(&b).ple_quiet_for_test());
    assert_eq!(quiet_ple.rank(), rank);
    assert_eq!(quiet_ple.into_factors(), recorded_ple.into_factors());
    assert_eq!(last_effective_ple_base_route(), None);
    assert!(observation.tiles().is_empty());
    assert_eq!(last_gemm_axpy_dispatch_route(), None);
    assert_eq!(last_effective_triangular_route(), None);
    assert_eq!(max_effective_panel_dispatch_cols(), None);
});

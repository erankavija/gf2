//! Packed triangular solves and products under per-call and installed choices.

#[path = "support/core_tuning.rs"]
mod support;

use gf2_core::field::matrix::{gemm_axpy_route, FieldMatrix, GemmAxpyRoute};
use gf2_core::field::triangular::{
    last_effective_triangular_route, reset_last_effective_triangular_route,
    take_packed_triangular_runs, TriangularRoute,
};
use gf2_core::field::FiniteField;
use gf2_core::gf2m::{take_last_gf256_gemm_route, Gf2mElement, Gf2mField};
use gf2_core::reference::{
    trmm_lower, trmm_upper, trsm_lower, trsm_upper, Extent, FusedAdmission, Gf256Product, Routes,
    SkinnyOutput,
};
use gf2_core::tuning;
use std::num::NonZeroUsize;

fn forced(volume: usize) -> Routes {
    Routes::AUTOMATIC.with_fused_admission(FusedAdmission::MinVolume(
        NonZeroUsize::new(volume).unwrap(),
    ))
}

/// Runs each solve and product of order `n` over GF(2^8) and
/// compares it with the scalar one. Returns the packed runs, route and use of a packed update.
fn runs_under(
    routes: Routes,
    n: usize,
    cols: usize,
) -> [(usize, Option<TriangularRoute>, bool); 4] {
    let [field, scalar] = [false, true].map(|s| Gf2mField::gf256().with_scalar_dispatch(s));
    let fill = |field: &Gf2mField, cols: usize| {
        let entry = |i: usize| field.element((i / cols * 31 + i % cols * 17) as u64 % 254 + 2);
        FieldMatrix::from_row_major(n, cols, (0..n * cols).map(entry).collect())
    };
    [trsm_upper, trsm_lower, trmm_upper, trmm_lower].map(|run| {
        let mut expected = fill(&scalar, cols);
        run(
            Routes::AUTOMATIC,
            fill(&scalar, n).submat(.., ..),
            expected.submat_mut(.., ..),
        );
        let mut x = fill(&field, cols);
        take_packed_triangular_runs();
        reset_last_effective_triangular_route();
        take_last_gf256_gemm_route();
        run(routes, fill(&field, n).submat(.., ..), x.submat_mut(.., ..));
        let values = |m: FieldMatrix<Gf2mElement>| {
            m.into_row_major()
                .iter()
                .map(|v| v.value())
                .collect::<Vec<_>>()
        };
        assert_eq!(values(x), values(expected), "{n}x{cols}");
        let route = last_effective_triangular_route().map(|(_, route)| route);
        (
            take_packed_triangular_runs(),
            route,
            take_last_gf256_gemm_route().is_some(),
        )
    })
}

fn packs_bytes() -> bool {
    Gf2mElement::simd_ple_panel_lane(Gf256Product::Automatic, Some(&Gf2mField::gf256().one()))
        .is_some()
}

fn check_overrides(body: &str, axpy: GemmAxpyRoute) {
    tuning::install(support::prepared_core_json(body).unwrap()).unwrap();
    assert_eq!(gemm_axpy_route(32, 32, 64), axpy);
    let lane = packs_bytes();
    for (n, cols, pays) in [(8, 3, false), (8, 32, true)] {
        for (packed, _, _) in runs_under(Routes::AUTOMATIC, n, cols) {
            assert_eq!(packed, usize::from(lane && pays));
        }
    }
    // Separate the installed child choice from the outer packing rule.
    for (packed, _, product) in runs_under(Routes::AUTOMATIC, 64, 64) {
        assert_eq!(packed, usize::from(lane));
        assert_eq!(product, lane && axpy == GemmAxpyRoute::WholeGemm);
    }
    // Only the outer 64³ operation meets 200000. Its largest update is 32×32×64.
    for (packed, _, product) in runs_under(forced(200_000), 64, 64) {
        assert_eq!(packed, usize::from(lane));
        assert!(!product);
    }
    for (packed, _, _) in runs_under(forced(200_000), 32, 64) {
        assert_eq!(packed, 0);
    }
    for (packed, _, product) in runs_under(forced(1), 64, 64) {
        assert_eq!(packed, usize::from(lane));
        assert_eq!(product, lane);
    }
}

support::fresh_tuning_test!(
    forced_skinny_updates_keep_the_recursion,
    {
        for admission in [Routes::AUTOMATIC, forced(1)] {
            let routes = admission.with_skinny_output(SkinnyOutput::Force {
                tile_cols: Extent::Automatic,
                slab_bytes: Extent::Automatic,
            });
            // Without updates the route has nothing to select.
            for (packed, _, _) in runs_under(routes, 8, 64) {
                assert_eq!(packed, usize::from(packs_bytes()));
            }
            for cols in [1, 3, 64] {
                for (packed, route, _) in runs_under(routes, 17, cols) {
                    assert_eq!(packed, 0, "{cols} columns");
                    if packs_bytes() {
                        assert_eq!(route, Some(TriangularRoute::Recursive), "{cols} columns");
                    }
                }
            }
        }
    },
    packed_updates_under_low_axpy_volume,
    {
        check_overrides(
            r#"{"gemm":{"axpy_fast_path_min_volume":1}}"#,
            GemmAxpyRoute::WholeGemm,
        );
    },
    packed_updates_under_high_axpy_volume,
    {
        check_overrides(
            r#"{"gemm":{"axpy_fast_path_min_volume":200000}}"#,
            GemmAxpyRoute::PerCell,
        );
    }
);

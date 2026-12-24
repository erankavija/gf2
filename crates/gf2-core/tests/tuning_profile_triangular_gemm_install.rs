//! Installed `gemm` settings select between packed rows and the recursion in
//! triangular solves and products.

#[path = "support/core_tuning.rs"]
mod support;

use gf2_core::field::matrix::FieldMatrix;
use gf2_core::field::triangular::{
    last_effective_triangular_route, reset_last_effective_triangular_route,
    take_packed_triangular_runs, trmm_lower, trmm_upper, trsm_lower, trsm_upper, TriangularRoute,
};
use gf2_core::field::FiniteField;
use gf2_core::gf2m::{take_last_gf256_gemm_route, Gf2mElement, Gf2mField};
use gf2_core::tuning;

/// Installs `body`, runs each solve and product of order `n` over GF(2^8) and
/// compares it with the scalar one. Returns the packed runs and the route.
fn runs_under(body: &str, n: usize, cols: usize) -> Vec<(usize, Option<TriangularRoute>)> {
    let _ = tuning::install(support::prepared_core_json(body).expect("test profile is valid"));
    let [field, scalar] = [false, true].map(|s| Gf2mField::gf256().with_scalar_dispatch(s));
    let fill = |field: &Gf2mField, cols: usize| {
        let entry = |i: usize| field.element((i / cols * 31 + i % cols * 17) as u64 % 254 + 2);
        FieldMatrix::from_row_major(n, cols, (0..n * cols).map(entry).collect())
    };
    [trsm_upper, trsm_lower, trmm_upper, trmm_lower]
        .map(|run| {
            let mut expected = fill(&scalar, cols);
            run(fill(&scalar, n).submat(.., ..), expected.submat_mut(.., ..));
            let mut x = fill(&field, cols);
            take_packed_triangular_runs();
            reset_last_effective_triangular_route();
            run(fill(&field, n).submat(.., ..), x.submat_mut(.., ..));
            let values = |m: FieldMatrix<Gf2mElement>| {
                m.into_row_major()
                    .iter()
                    .map(|v| v.value())
                    .collect::<Vec<_>>()
            };
            assert_eq!(values(x), values(expected), "{n}x{cols}");
            let route = last_effective_triangular_route().map(|(_, route)| route);
            (take_packed_triangular_runs(), route)
        })
        .to_vec()
}

fn packs_bytes() -> bool {
    Gf2mElement::simd_ple_panel_lane(Some(&Gf2mField::gf256().one())).is_some()
}

support::fresh_tuning_test!(
    forced_skinny_updates_keep_the_recursion,
    {
        let body = r#"{"gemm":{"skinny_output_route":2}}"#;
        // Without updates the route has nothing to select.
        for (packed, _) in runs_under(body, 8, 64) {
            assert_eq!(packed, usize::from(packs_bytes()));
        }
        for cols in [1, 3, 64] {
            for (packed, route) in runs_under(body, 17, cols) {
                assert_eq!(packed, 0, "{cols} columns");
                if packs_bytes() {
                    assert_eq!(route, Some(TriangularRoute::Recursive), "{cols} columns");
                }
            }
        }
    },
    volume_threshold_selects_each_packed_update,
    {
        // The whole operation reaches the threshold and none of its updates does.
        let body = r#"{"gemm":{"axpy_fast_path_min_volume":200000}}"#;
        take_last_gf256_gemm_route();
        for (packed, _) in runs_under(body, 64, 64) {
            assert_eq!(packed, usize::from(packs_bytes()));
        }
        assert_eq!(take_last_gf256_gemm_route(), None);
        for (packed, _) in runs_under(body, 32, 64) {
            assert_eq!(packed, 0);
        }
    }
);

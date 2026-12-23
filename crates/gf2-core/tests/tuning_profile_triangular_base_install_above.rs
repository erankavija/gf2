//! Triangular base-case route observation above the conservative boundary.

#[path = "support/core_tuning.rs"]
mod support;

use gf2_core::field::matrix::{FieldMatrix, MatView, MatViewMut};
use gf2_core::field::triangular::{
    last_effective_triangular_route, reset_last_effective_triangular_route,
    take_packed_triangular_runs, triangular_route, trmm_lower, trmm_upper, trsm_lower,
    trsm_lower_blocked, trsm_upper, trsm_upper_blocked, trtri_upper, TriangularRoute,
};
use gf2_core::field::FiniteField;
use gf2_core::gf2m::{take_last_gf256_gemm_route, Gf2mElement, Gf2mField};
use gf2_core::gfp::Fp;
use gf2_core::tuning::{self, CoreTuning};

type F = Fp<7>;

fn assert_trsm_observes(m: usize, threshold: usize, expected: TriangularRoute) {
    reset_last_effective_triangular_route();
    let a = FieldMatrix::<F>::identity(m);
    let mut b = FieldMatrix::<F>::identity(m);
    trsm_upper(a.submat(.., ..), b.submat_mut(.., ..));
    assert_eq!(
        last_effective_triangular_route(),
        Some((threshold, expected))
    );
}

fn assert_trmm_observes(m: usize, threshold: usize, expected: TriangularRoute) {
    reset_last_effective_triangular_route();
    let a = FieldMatrix::<F>::identity(m);
    let mut b = FieldMatrix::<F>::identity(m);
    trmm_upper(a.submat(.., ..), b.submat_mut(.., ..));
    assert_eq!(
        last_effective_triangular_route(),
        Some((threshold, expected))
    );
}

fn assert_trtri_observes(m: usize, threshold: usize, expected: TriangularRoute) {
    reset_last_effective_triangular_route();
    let mut a = FieldMatrix::<F>::identity(m);
    trtri_upper(a.submat_mut(.., ..));
    assert_eq!(
        last_effective_triangular_route(),
        Some((threshold, expected))
    );
}

/// Runtime-field operations, whose defaults for one column, a few and packed
/// rows of many differ. An installed size selects the recursion in all three.
/// Among packed rows, only the recursion runs a product.
fn assert_columns_observe(m: usize, threshold: usize, expected: TriangularRoute) {
    let field = Gf2mField::gf256();
    let fill = |cols: usize| {
        let entry = |i: usize| field.element((i / cols * 31 + i % cols * 17) as u64 % 254 + 2);
        FieldMatrix::from_row_major(m, cols, (0..m * cols).map(entry).collect())
    };
    let (a, all) = (fill(m), fill(65));
    for run in [trsm_upper, trsm_lower, trmm_upper, trmm_lower] {
        let mut whole = all.clone();
        run(a.submat(.., ..), whole.submat_mut(.., ..));
        for cols in [1, 3, 64] {
            let mut some = all.submat(.., 0..cols).to_owned();
            reset_last_effective_triangular_route();
            take_last_gf256_gemm_route();
            run(a.submat(.., ..), some.submat_mut(.., ..));
            if cols == 64 {
                let recursive = expected == TriangularRoute::Recursive;
                let product = take_last_gf256_gemm_route().is_some();
                assert_eq!(product, packs_bytes() && recursive, "order {m}");
            }
            assert_eq!(
                last_effective_triangular_route(),
                Some((threshold, expected)),
                "{cols} columns"
            );
            assert_eq!(some, whole.submat(.., 0..cols).to_owned());
        }
    }
}

/// Blocks of the installed size run whole, and larger ones are divided by a
/// product. The update between the blocks stays below the product's volume.
fn assert_blocked_solves_follow(threshold: usize) {
    type Solve = fn(MatView<'_, Gf2mElement>, MatViewMut<'_, Gf2mElement>);
    type Blocked = fn(MatView<'_, Gf2mElement>, MatViewMut<'_, Gf2mElement>, usize);
    let field = Gf2mField::gf256();
    let fill = |rows: usize, cols: usize| {
        let entry = |i: usize| field.element((i / cols * 31 + i % cols * 17) as u64 % 254 + 2);
        FieldMatrix::from_row_major(rows, cols, (0..rows * cols).map(entry).collect())
    };
    for (block, divided) in [(threshold, false), (threshold + 1, true)] {
        let n = block + 1;
        let a = fill(n, n);
        for (solve, blocked) in [
            (trsm_lower as Solve, trsm_lower_blocked as Blocked),
            (trsm_upper, trsm_upper_blocked),
        ] {
            let mut expected = fill(n, 64);
            solve(a.submat(.., ..), expected.submat_mut(.., ..));
            let mut x = fill(n, 64);
            take_last_gf256_gemm_route();
            take_packed_triangular_runs();
            blocked(a.submat(.., ..), x.submat_mut(.., ..), block);
            let product = take_last_gf256_gemm_route().is_some();
            assert_eq!(product, packs_bytes() && divided, "blocks of {block}");
            assert_eq!(take_packed_triangular_runs(), usize::from(packs_bytes()));
            assert_eq!(x, expected, "blocks of {block}");
        }
    }
}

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
    },
    installed_triangular_profile_raises_base_case_boundary_in_production_entries,
    {
        let profile = support::prepared_core_json(
            r#"
        {"triangular": {"base_case_max_dim": 16}}"#,
        )
        .expect("test profile is valid");
        assert_eq!(tuning::install(profile), Ok(()));

        let threshold = tuning::active().triangular().base_case_max_dim();
        assert_eq!(threshold, 16);
        assert_eq!(triangular_route(threshold), TriangularRoute::BaseCase);
        assert_eq!(triangular_route(threshold + 1), TriangularRoute::Recursive);
        assert_eq!(
            triangular_route(CoreTuning::CONSERVATIVE.triangular().base_case_max_dim() + 1),
            TriangularRoute::BaseCase,
            "the installed threshold must move the conservative boundary"
        );
        reset_last_effective_triangular_route();
        let _ = triangular_route(threshold);
        let _ = triangular_route(threshold + 1);
        assert_eq!(last_effective_triangular_route(), None);

        assert_trsm_observes(threshold, threshold, TriangularRoute::BaseCase);
        assert_trsm_observes(threshold + 1, threshold, TriangularRoute::Recursive);
        assert_trmm_observes(threshold, threshold, TriangularRoute::BaseCase);
        assert_trmm_observes(threshold + 1, threshold, TriangularRoute::Recursive);
        assert_trtri_observes(threshold, threshold, TriangularRoute::BaseCase);
        assert_trtri_observes(threshold + 1, threshold, TriangularRoute::Recursive);
        assert_columns_observe(threshold, threshold, TriangularRoute::BaseCase);
        assert_columns_observe(threshold + 1, threshold, TriangularRoute::Recursive);
        assert_blocked_solves_follow(threshold);
    }
);

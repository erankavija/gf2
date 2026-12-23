//! Triangular base-case route observation above the conservative boundary.

#[path = "support/core_tuning.rs"]
mod support;

use gf2_core::field::matrix::FieldMatrix;
use gf2_core::field::triangular::{
    last_effective_triangular_route, reset_last_effective_triangular_route, triangular_route,
    trmm_lower, trmm_upper, trsm_lower, trsm_upper, trtri_upper, TriangularRoute,
};
use gf2_core::gf2m::Gf2mField;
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

/// One right-hand side over a runtime field, whose default is direct at every
/// dimension. The first of two columns takes the general route.
fn assert_columns_observe(m: usize, threshold: usize, expected: TriangularRoute) {
    let field = Gf2mField::gf256();
    let fill = |cols: usize| {
        let entry = |i: usize| field.element((i / cols * 31 + i % cols * 17) as u64 % 254 + 2);
        FieldMatrix::from_row_major(m, cols, (0..m * cols).map(entry).collect())
    };
    let (a, two) = (fill(m), fill(2));
    for run in [trsm_upper, trsm_lower, trmm_upper, trmm_lower] {
        let (mut one, mut two) = (two.submat(.., 0..1).to_owned(), two.clone());
        run(a.submat(.., ..), two.submat_mut(.., ..));
        reset_last_effective_triangular_route();
        run(a.submat(.., ..), one.submat_mut(.., ..));
        assert_eq!(
            last_effective_triangular_route(),
            Some((threshold, expected))
        );
        assert_eq!(one, two.submat(.., 0..1).to_owned());
    }
}

support::fresh_tuning_test!(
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
    }
);

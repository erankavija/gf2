//! Triangular base-case route observation below the conservative boundary.

#[path = "support/core_tuning.rs"]
mod support;

use gf2_core::field::matrix::FieldMatrix;
use gf2_core::field::triangular::{
    last_effective_triangular_route, reset_last_effective_triangular_route, triangular_route,
    trmm_upper, trsm_upper, trtri_upper, TriangularRoute,
};
use gf2_core::field::{FiniteField, PlePanelLane};
use gf2_core::gf2m::{Gf2mWide, Gf2mWideConfig};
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

struct Quartic;
impl Gf2mWideConfig<1> for Quartic {
    const M: usize = 4;
    const MODULUS: [u64; 1] = [3];
}

fn quartic_leaf() -> (usize, TriangularRoute) {
    let a = FieldMatrix::<Gf2mWide<1, Quartic>>::identity(9);
    let mut b = a.clone();
    reset_last_effective_triangular_route();
    trsm_upper(a.submat(.., ..), b.submat_mut(.., ..));
    assert_eq!(a, b);
    last_effective_triangular_route().unwrap()
}

support::fresh_tuning_test!(
    omitted_triangular_base_retains_quartic_leaf,
    {
        let profile = support::prepared_core_json(r#"{"ple":{"scalar_base_max_cols":3}}"#).unwrap();
        tuning::install(profile).unwrap();
        let (threshold, route) = quartic_leaf();
        if Gf2mWide::<1, Quartic>::simd_ple_panel_lane(None) == Some(PlePanelLane::Byte) {
            assert!(threshold >= 9);
            assert_eq!(route, TriangularRoute::BaseCase);
        } else {
            assert_eq!(
                threshold,
                CoreTuning::CONSERVATIVE.triangular().base_case_max_dim()
            );
            assert_eq!(route, TriangularRoute::Recursive);
        }
    },
    installed_triangular_profile_lowers_base_case_boundary_in_production_entries,
    {
        let profile = support::prepared_core_json(
            r#"
        {"triangular": {"base_case_max_dim": 2}}"#,
        )
        .expect("test profile is valid");
        assert_eq!(tuning::install(profile), Ok(()));

        let threshold = tuning::active().triangular().base_case_max_dim();
        assert_eq!(threshold, 2);
        assert_eq!(quartic_leaf(), (threshold, TriangularRoute::Recursive));
        assert_eq!(triangular_route(threshold), TriangularRoute::BaseCase);
        assert_eq!(triangular_route(threshold + 1), TriangularRoute::Recursive);
        assert_eq!(
            triangular_route(CoreTuning::CONSERVATIVE.triangular().base_case_max_dim()),
            TriangularRoute::Recursive,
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
    }
);

//! The interpolation crossover is structural: profiles cannot name it, and
//! installed polynomial settings move only the nested evaluation and
//! division routes beneath it.

use gf2_core::field::poly::{
    batch_evaluate_auto_route, batch_evaluate_route, div_rem_auto_route, BatchEvaluateRoute,
    DivRemAutoRoute, FieldPoly,
};
use gf2_core::field::poly_interpolate::{
    interpolate, interpolate_auto, interpolate_auto_two_adic, interpolate_fast,
    interpolate_fast_auto, interpolate_route, InterpolateRoute,
};
#[path = "support/core_tuning.rs"]
mod support;

use gf2_core::gfp::Fp;
use gf2_core::tuning;

type FP = Fp<65537>;

fn points(n: usize) -> Vec<(FP, FP)> {
    (0..n as u64)
        .map(|i| (FP::new(i + 1), FP::new(((i * 7) % 65537) + 1)))
        .collect()
}

/// Checks both dispatchers against the barycentric oracle at every count up
/// to `max`, and the route each one reports.
fn check_entries(max: usize) {
    for n in 0..=max {
        let pts = points(n);
        let expected = interpolate(&pts).unwrap();
        let tree = n >= 2;
        assert_eq!(
            interpolate_route(n) == InterpolateRoute::SubproductTree,
            tree,
            "{n}"
        );
        for l in [
            interpolate_auto(&pts).unwrap(),
            interpolate_auto_two_adic(&pts).unwrap(),
            interpolate_fast(&pts).unwrap(),
            interpolate_fast_auto(&pts).unwrap(),
        ] {
            assert_eq!(l, expected, "{n}");
            assert!(pts.iter().all(|(x, y)| l.eval(x) == *y));
        }
    }
}

#[test]
fn profiles_reject_an_interpolation_threshold() {
    let error = support::prepared_core_json(r#"{"polynomial":{"interpolate_fast_min_points":3}}"#)
        .expect_err("the interpolation crossover is structural");
    assert!(error.contains("interpolate_fast_min_points"), "{error}");
}

support::fresh_tuning_test!(
    omitted_profile_interpolation_routes,
    {
        check_entries(20);
    },
    installed_profile_moves_only_nested_routes,
    {
        let profile = support::prepared_core_json(
            r#"{"polynomial":{"karatsuba_min_degree":1,"karatsuba_max_out_len":0,
            "div_rem_fast_min_len":1,"subproduct_min_len":1}}"#,
        )
        .expect("test profile is valid");
        assert_eq!(tuning::install(profile), Ok(()));
        // M′ has n coefficients and is evaluated at the n sample points.
        assert_eq!(
            batch_evaluate_route(2, 2),
            BatchEvaluateRoute::SubproductTree
        );
        assert_eq!(
            batch_evaluate_auto_route(2, 2),
            BatchEvaluateRoute::SubproductTree
        );
        assert_eq!(div_rem_auto_route(2, 2), DivRemAutoRoute::Fast);
        check_entries(20);
        let large = points(65);
        let l = interpolate_auto_two_adic(&large).unwrap();
        assert!(l.len() <= large.len());
        assert_eq!(l, interpolate(&large).unwrap());
        assert_ne!(l, FieldPoly::new(vec![]));
    }
);

use gf2_core::alg::gauss::{invert_route, invert_scalar, InvertRoute};
use gf2_core::alg::rref::TableSchedule;
#[path = "support/core_tuning.rs"]
mod support;

use gf2_core::matrix::BitMatrix;
use gf2_core::tuning;

support::fresh_tuning_test!(installed_m4ri_threshold_moves_bit_inversion, {
    let text = r#"
    {
        "dense_inverse": {
          "m4ri_min_dim": 9
        }
      }"#;
    let profile = support::prepared_core_json(text).expect("test profile is valid");
    assert_eq!(tuning::install(profile), Ok(()));
    let active_tuning = tuning::active();
    let dense_inverse = active_tuning.dense_inverse();
    assert_eq!(dense_inverse.m4ri_min_dim(), 9);

    let m4ri_min_dim = dense_inverse.m4ri_min_dim();
    let below_m4ri = m4ri_min_dim - 1;
    assert_eq!(invert_route(below_m4ri), InvertRoute::Scalar);
    assert_eq!(invert_route(m4ri_min_dim), InvertRoute::M4ri);

    // The installed threshold is above the conservative one, so this size
    // takes the scalar arm only under the installed profile.
    let below_m4ri_id = BitMatrix::identity(below_m4ri);
    assert_eq!(
        below_m4ri_id.inv().unwrap(),
        invert_scalar(&below_m4ri_id).unwrap(),
        "n={below_m4ri} should dispatch to the scalar arm under the installed profile"
    );

    let at_m4ri_id = BitMatrix::identity(m4ri_min_dim);
    assert_eq!(
        at_m4ri_id.inv().unwrap(),
        at_m4ri_id
            .inv_with_schedule(TableSchedule::for_shape(m4ri_min_dim, 2 * m4ri_min_dim))
            .unwrap(),
        "n={m4ri_min_dim} should dispatch to the M4RM arm under the installed profile"
    );
});

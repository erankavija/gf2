//! Installed group geometry is consumed by the ordinary matrix product.

#[path = "support/core_tuning.rs"]
mod support;

use gf2_core::alg::m4rm::{
    m4rm_effective_schedule_observation, m4rm_schedule_route, M4rmEffectiveScheduleObservation,
};
use gf2_core::{tuning, BitMatrix};

support::fresh_tuning_test!(installed_m4rm_geometry_reaches_product, {
    let profile =
        support::prepared_core_json(r#"{"m4rm":{"table_width":5,"table_count":3,"row_block":7}}"#)
            .expect("valid M4RM geometry");
    assert_eq!(tuning::install(profile), Ok(()));
    let route = m4rm_schedule_route(131, 257);
    let lhs = BitMatrix::random_seeded(16, 131, 1);
    let rhs = BitMatrix::random_seeded(131, 257, 2);
    assert_eq!(&lhs * &rhs, lhs.mul_row_xor_for_test(&rhs));
    assert_eq!(
        m4rm_effective_schedule_observation(),
        M4rmEffectiveScheduleObservation::Completed(route)
    );
    assert_eq!(
        (route.table_width(), route.table_count(), route.row_block()),
        (5, 3, 7)
    );
});

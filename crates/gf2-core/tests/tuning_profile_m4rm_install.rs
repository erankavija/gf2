//! Installed group geometry is used by matrix products and binary matrix polynomials.

#[path = "support/core_tuning.rs"]
mod support;

use gf2_core::alg::m4rm::{
    m4rm_effective_schedule_observation, m4rm_schedule_route, M4rmEffectiveScheduleObservation,
};
use gf2_core::{tuning, BitMatrix};

fn install_geometry() {
    let profile =
        support::prepared_core_json(r#"{"m4rm":{"table_width":5,"table_count":3,"row_block":7}}"#)
            .expect("valid M4RM geometry");
    assert_eq!(tuning::install(profile), Ok(()));
}

support::fresh_tuning_test!(
    installed_m4rm_geometry_reaches_product,
    {
        install_geometry();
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
    },
    installed_m4rm_geometry_reaches_binary_polynomials,
    {
        use gf2_core::alg::m4rm::reset_m4rm_effective_schedule_observation;
        use gf2_core::BitPoly;

        install_geometry();
        let n = 128;
        let mut cycle = BitMatrix::zeros(n, n);
        for i in 0..n {
            cycle.set(i, (i + 1) % n, true);
        }
        let expected = BitPoly::from_exponents(&[0, n]);
        for polynomial in [BitMatrix::charpoly, BitMatrix::minpoly] {
            reset_m4rm_effective_schedule_observation();
            assert_eq!(polynomial(&cycle), expected);
            assert_eq!(
                m4rm_effective_schedule_observation(),
                M4rmEffectiveScheduleObservation::Completed(m4rm_schedule_route(n, n))
            );
        }
    }
);

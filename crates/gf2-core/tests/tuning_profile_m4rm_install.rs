//! Forced group geometry is used by matrix products and binary matrix polynomials.

use gf2_core::alg::m4rm::{m4rm_effective_schedule_observation, M4rmEffectiveScheduleObservation};
use gf2_core::reference::{m4rm_schedule, mul_row_xor, Extent, M4rmShape, Routes, SkinnyOutput};
use gf2_core::BitMatrix;

fn geometry() -> Routes {
    let exact = |n: usize| Extent::Exactly(n.try_into().unwrap());
    let shape = M4rmShape::AUTOMATIC
        .with_table_width(exact(5))
        .with_table_count(exact(3))
        .with_row_block(exact(7));
    Routes::AUTOMATIC
        .with_m4rm(shape)
        .with_skinny_output(SkinnyOutput::Baseline)
}

#[test]
fn forced_m4rm_geometry_reaches_product() {
    let routes = geometry();
    let route = m4rm_schedule(routes, 131, 257);
    let lhs = BitMatrix::random_seeded(16, 131, 1);
    let rhs = BitMatrix::random_seeded(131, 257, 2);
    assert_eq!(
        routes.on(&lhs) * &rhs,
        mul_row_xor(Routes::AUTOMATIC, &lhs, &rhs)
    );
    assert_eq!(
        m4rm_effective_schedule_observation(),
        M4rmEffectiveScheduleObservation::Completed(route)
    );
    assert_eq!(
        (route.table_width(), route.table_count(), route.row_block()),
        (5, 3, 7)
    );
}

#[test]
fn forced_m4rm_geometry_reaches_binary_polynomials() {
    use gf2_core::alg::m4rm::reset_m4rm_effective_schedule_observation;
    use gf2_core::BitPoly;

    let routes = geometry();
    let n = 128;
    // Identity closes every chain immediately. Only the terminal
    // product runs between reset and observation.
    let identity = BitMatrix::identity(n);
    for degree in [n, 1] {
        reset_m4rm_effective_schedule_observation();
        let on = routes.on(&identity);
        let polynomial = if degree == n {
            on.charpoly()
        } else {
            on.minpoly()
        };
        assert_eq!(polynomial, BitPoly::from_exponents(&[0, degree]));
        assert_eq!(
            m4rm_effective_schedule_observation(),
            M4rmEffectiveScheduleObservation::Completed(m4rm_schedule(routes, n, n))
        );
    }
}

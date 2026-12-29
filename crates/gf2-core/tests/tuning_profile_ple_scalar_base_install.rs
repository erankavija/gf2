//! Per-call scalar PLE leaf width at and above the boundary.

use gf2_core::field::matrix::gemm;
use gf2_core::field::ple::{
    last_effective_ple_base_route, ple_base_route, reset_last_effective_ple_base_route,
    PleBaseRoute,
};
use gf2_core::field::test_random_matrix::random_fp;
use gf2_core::reference::{Extent, PleShape, Routes};

/// Mersenne-31 sits above every PLE panel kernel's prime range, so its column
/// windows reach the scalar base and the halving split alone.
const MERSENNE_31: u64 = 2_147_483_647;

#[test]
fn widened_scalar_base_window() {
    let routes = Routes::AUTOMATIC.with_ple(
        PleShape::AUTOMATIC.with_scalar_base(Extent::Exactly(8usize.try_into().unwrap())),
    );
    assert_eq!(ple_base_route(1), PleBaseRoute::ScalarBase);
    assert_eq!(ple_base_route(2), PleBaseRoute::BlockRecursive);

    // Mersenne-31 registers no panel kernel on any host, so every window of
    // eight columns or fewer is eliminated directly by the scalar base.
    // Route reporting alone publishes no executed observation.
    reset_last_effective_ple_base_route();
    let _ = ple_base_route(48);
    assert_eq!(last_effective_ple_base_route(), None);

    // Each decomposition publishes its top-level route once, on both sides of
    // the forced boundary.
    let narrow = random_fp::<MERSENNE_31>(8, 8, 0xA700);
    let (np, nl, ne) = routes.on(&narrow).ple().into_factors();
    assert_eq!(np.apply(&gemm(&nl, &ne)), narrow);
    assert_eq!(
        last_effective_ple_base_route(),
        Some((8, PleBaseRoute::ScalarBase))
    );

    let adjacent = random_fp::<MERSENNE_31>(9, 9, 0xA704);
    let _ = routes.on(&adjacent).ple();
    assert_eq!(
        last_effective_ple_base_route(),
        Some((8, PleBaseRoute::BlockRecursive))
    );
    let a = random_fp::<MERSENNE_31>(48, 48, 0xA701);
    reset_last_effective_ple_base_route();
    let factors = routes.on(&a).ple();
    let rank = factors.rank();
    let (p, l, e) = factors.into_factors();
    assert_eq!(
        last_effective_ple_base_route(),
        Some((8, PleBaseRoute::BlockRecursive))
    );
    assert_eq!(l.cols(), rank);
    assert_eq!(e.rows(), rank);
    assert_eq!(p.apply(&gemm(&l, &e)), a, "P · L · E != A");

    // A rank-deficient input exercises the scalar base's pivot-column scatter
    // under the widened window.
    let deficient = gemm(
        &random_fp::<MERSENNE_31>(40, 12, 0xA702),
        &random_fp::<MERSENNE_31>(12, 40, 0xA703),
    );
    let factors = routes.on(&deficient).ple();
    let rank2 = factors.rank();
    let (p2, l2, e2) = factors.into_factors();
    assert!(rank2 > 0 && rank2 <= 12);
    assert_eq!(
        p2.apply(&gemm(&l2, &e2)),
        deficient,
        "P · L · E != A (rank-deficient)"
    );
}

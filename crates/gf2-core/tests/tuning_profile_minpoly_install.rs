//! An installed profile routes the minimal polynomial.

use gf2_core::field::charpoly::minpoly_route;
#[path = "support/core_tuning.rs"]
mod support;

use gf2_core::field::matrix::FieldMatrix;
use gf2_core::field::vec::FieldVec;
use gf2_core::gfp::Fp;
use gf2_core::tuning;

support::fresh_tuning_test!(installed_early_stop_bits_reach_the_krylov_sequence, {
    let bits = 1 << 20;
    let profile = support::prepared_core_json(
        r#"
        {"charpoly": {"minpoly_early_stop_bits": 1048576}}"#,
    )
    .expect("test profile is valid");
    assert_eq!(tuning::install(profile), Ok(()));
    assert_eq!(tuning::active().charpoly().minpoly_early_stop_bits(), bits);

    // δ = ⌈(⌊log₂ n⌋ + 1 + bits) / h⌉ with h = ⌊log₂ 7⌋ = 2.
    let n = 64;
    assert_eq!(
        minpoly_route::<Fp<7>>(n).early_stop_window,
        (6 + 1 + bits).div_ceil(2)
    );

    // Under the default window the sequence from e_0 offers x − 1 early;
    // the installed window is longer than the sequence, so nothing is offered.
    let mut a = FieldMatrix::<Fp<7>>::zeros(n, n);
    for i in 0..n {
        a.set(i, i, Fp::new(if i == n / 2 { 2 } else { 1 }));
    }
    let mut u = FieldVec::from(vec![Fp::<7>::new(0); n]);
    u.set(0, Fp::new(1));
    let v = FieldVec::from(vec![Fp::<7>::new(1); n]);
    assert_eq!(a.minpoly_krylov_offer(&u, &v), (None, false));
    assert_eq!(a.minpoly(), a.minpoly_generic_route());
});

//! A long offer window suppresses early termination of the Krylov sequence.

use gf2_core::field::matrix::FieldMatrix;
use gf2_core::field::vec::FieldVec;
use gf2_core::gfp::Fp;
use gf2_core::reference::{minpoly_generic, OfferWindow, Routes};

#[test]
fn a_long_window_reaches_the_krylov_sequence() {
    let n = 64;
    let routes =
        Routes::AUTOMATIC.with_krylov_offer(OfferWindow::After(std::num::NonZeroUsize::MAX));
    let mut a = FieldMatrix::<Fp<7>>::zeros(n, n);
    for i in 0..n {
        a.set(i, i, Fp::new(if i == n / 2 { 2 } else { 1 }));
    }
    let mut u = FieldVec::from(vec![Fp::<7>::new(0); n]);
    u.set(0, Fp::new(1));
    let v = FieldVec::from(vec![Fp::<7>::new(1); n]);
    assert_eq!(routes.on(&a).minpoly_krylov_offer(&u, &v), (None, false));
    assert_eq!(
        routes.on(&a).minpoly(),
        minpoly_generic(Routes::AUTOMATIC, &a)
    );
    assert_eq!(routes.on(&a).minpoly(), a.minpoly());
}

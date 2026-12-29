//! Krylov widths and offer windows of forced calls, with the ordinary results.

use super::bit_products::{exactly, random};
use super::*;
use crate::field::FieldVec;

fn after(zeros: usize) -> Routes {
    Routes::AUTOMATIC.with_krylov_offer(OfferWindow::After(NonZeroUsize::new(zeros).unwrap()))
}

#[cfg(feature = "simd")]
#[test]
fn characteristic_polynomials_take_the_forced_block_width() {
    let n = 64;
    let a = random(n, n, 127, Fp::<65521>::new);
    let expected = a.charpoly();
    for (width, blocks) in [
        (Extent::Automatic, None),
        (exactly(1), None),
        (exactly(2), Some(2)),
        (exactly(5), Some(5)),
        (exactly(n), None),
    ] {
        let routes = Routes::AUTOMATIC.with_krylov_width(width);
        let (p, seen) = observe_gemm(|| routes.on(&a).charpoly());
        assert_eq!(p, expected, "{width:?}");
        assert_eq!(seen.krylov_width, blocks, "{width:?}");
    }
}

/// The projections of a shift read the entries of `v`: a constant start looks
/// like degree one until the fourth term.
#[test]
fn krylov_sequences_offer_after_the_forced_window() {
    type F = Fp<7>;
    let n = 64;
    let mut a = FieldMatrix::<F>::zeros(n, n);
    for i in 1..n {
        a.set(i, i - 1, F::new(1));
    }
    let mut u = FieldVec::from(vec![F::new(0); n]);
    u.set(0, F::new(1));
    let mut v = vec![F::new(1); 3];
    v.extend_from_slice(random(1, n - 3, 131, F::new).row(0));
    v[3] = F::new(2);
    let v = FieldVec::from(v);
    let offer = |routes| a.minpoly_krylov_offer_dispatch(routes, &u, &v);
    let line = FieldPoly::new(vec![F::new(6), F::new(1)]);
    assert_eq!(offer(after(1)), (Some(line.clone()), false));
    assert_ne!(offer(Routes::AUTOMATIC).0, Some(line));
    assert_eq!(offer(after(usize::MAX)), (None, false));

    let random = random(n, n, 137, F::new);
    let word = super::bit_products::random(n, n, 137, Fp::<65521>::new);
    for zeros in [1, 2, 40, usize::MAX] {
        let on = after(zeros);
        for m in [&a, &random, &FieldMatrix::identity(n)] {
            assert_eq!(on.on(m).minpoly(), m.minpoly(), "{zeros}");
            assert_eq!(on.on(m).charpoly(), m.charpoly(), "{zeros}");
        }
        for width in [Extent::Automatic, exactly(4)] {
            let on = on.with_krylov_width(width);
            assert_eq!(
                on.on(&word).charpoly(),
                word.charpoly(),
                "{zeros} {width:?}"
            );
        }
    }
}

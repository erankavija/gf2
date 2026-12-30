//! Single-operation reference entries return the automatic results at the
//! word boundaries.

use gf2_core::field::matrix::FieldMatrix;
use gf2_core::field::FiniteField;
use gf2_core::gf2m::wide::{clmul_wide, clmul_wide_slice};
use gf2_core::gf2m::{Gf256, Poly11d};
use gf2_core::gfp::Fp;
use gf2_core::matrix::MatvecRoute;
use gf2_core::reference::{self, Routes};
use gf2_core::rng::splitmix64;
use gf2_core::{BitMatrix, BitPoly, BitVec};

const ORDERS: [usize; 5] = [0, 1, 63, 64, 65];

fn bits(n: usize, mut seed: u64) -> BitVec {
    let mut v = BitVec::zeros(n);
    for i in 0..n {
        v.set(i, splitmix64(&mut seed) & 1 == 1);
    }
    v
}

#[test]
fn bit_operations_match_the_automatic_routes() {
    for n in ORDERS {
        let a = BitMatrix::random_seeded(n, n, 3);
        let b = BitMatrix::random_seeded(n, n, 5);
        let x = bits(n, 7);
        for route in [MatvecRoute::Scalar, MatvecRoute::Simd] {
            assert_eq!(reference::matvec(route, &a, &x), a.matvec(&x), "{n}");
        }
        let product = &a * &b;
        assert_eq!(reference::mul_row_xor(Routes::AUTOMATIC, &a, &b), product);
        #[cfg(feature = "parallel")]
        assert_eq!(
            reference::m4rm_multiply_parallel(Routes::AUTOMATIC, &a, &b),
            product
        );
        for k in [0, 1, 63, 64, 65] {
            let (mut left, mut right) = (x.clone(), x.clone());
            left.shift_left(k);
            right.shift_right(k);
            let (mut forced_left, mut forced_right) = (x.clone(), x.clone());
            reference::shift_left_scalar(&mut forced_left, k);
            reference::shift_right_scalar(&mut forced_right, k);
            assert_eq!((forced_left, forced_right), (left, right), "{n} by {k}");
        }
        for m in ORDERS {
            let (p, q) = (BitPoly::from(&x), BitPoly::from(&bits(m, 11)));
            assert_eq!(reference::bitpoly_mul_portable(&p, &q), p.mul(&q));
        }
    }
}

#[test]
fn portable_wide_products_match_the_dispatched_words() {
    fn check<const N: usize, const M: usize>() {
        let mut seed = N as u64;
        let a: [u64; N] = std::array::from_fn(|_| splitmix64(&mut seed));
        let b: [u64; N] = std::array::from_fn(|_| splitmix64(&mut seed));
        let dirty: [u64; M] = std::array::from_fn(|_| splitmix64(&mut seed));
        let (mut out, mut sum, mut expected) = (dirty, dirty, dirty);
        reference::clmul_wide_portable(&a, &b, &mut out, false);
        assert_eq!(out, clmul_wide::<N, M>(&a, &b), "{N} words");
        reference::clmul_wide_portable(&a, &b, &mut sum, true);
        clmul_wide_slice(&a, &b, &mut expected);
        assert_eq!(sum, expected, "{N} words");
    }
    check::<0, 0>();
    check::<1, 2>();
    check::<2, 4>();
    check::<4, 8>();
    check::<9, 18>();
    check::<17, 34>();
}

#[test]
fn field_operations_match_the_automatic_routes() {
    fn check<F: FiniteField>(element: impl Fn(u64) -> F) {
        for n in ORDERS {
            let mut seed = 13;
            let cells: Vec<F> = (0..n * n)
                .map(|_| element(splitmix64(&mut seed) >> 32))
                .collect();
            let a = FieldMatrix::from_row_major(n, n, cells.into());
            let routes = Routes::AUTOMATIC;
            assert_eq!(reference::ple_scalar(a.clone()), a.clone().ple(), "{n}");
            assert_eq!(
                reference::charpoly_cubic_generic(routes, &a),
                a.charpoly(),
                "{n}"
            );
            assert_eq!(reference::minpoly_generic(routes, &a), a.minpoly(), "{n}");
        }
    }
    check(Fp::<7>::new);
    check(|v| Gf256::<Poly11d>::new(v as u8));
}

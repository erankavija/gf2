//! Winograd admission asks the byte product's own route at the shape being
//! split, so an installed `gemm.sliced_karatsuba_min_order` moves it. Each
//! case runs in a fresh process, because `tuning::install` is one-shot.

#[path = "support/core_tuning.rs"]
mod support;

use std::num::NonZeroUsize;

use gf2_core::field::matrix::{gemm, FieldMatrix};
use gf2_core::field::winograd::{gemm_winograd_observed, WinogradRoute};
use gf2_core::gf2m::{Gf256, Gf256GemmBlocking, Poly11d};
use gf2_core::tuning::{self, CoreSelectors, CoreTuning};

type Byte = Gf256<Poly11d>;

fn square(n: usize, salt: u64) -> FieldMatrix<Byte> {
    let mut matrix = FieldMatrix::zeros(n, n);
    for row in 0..n {
        for col in 0..n {
            let mixed = (salt ^ (row as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15))
                .wrapping_add((col as u64).wrapping_mul(0xC2B2_AE3D_27D4_EB4F));
            matrix.set(row, col, Byte::new((mixed >> 56) as u8));
        }
    }
    matrix
}

/// The byte blocking width rounded down to a multiple of 64, as the
/// bit-sliced schedule takes no other order.
fn blocking_order() -> usize {
    Gf256GemmBlocking::structural().width() / 64 * 64
}

/// The route of a square at [`blocking_order`], which the conservative
/// bit-sliced schedule declines, with its product checked.
fn route_at_blocking_order() -> WinogradRoute {
    let n = blocking_order();
    let (a, b) = (square(n, 1), square(n, 2));
    let (product, route) = gemm_winograd_observed(&a, &b);
    assert_eq!(product, gemm(&a, &b));
    route
}

/// Whether one level at `n` passes the half-L2 rule `h²·s ≥ L2/2`.
fn half_l2_admits(n: usize) -> bool {
    let h = n / 2;
    2 * h * h * size_of::<Byte>() >= tuning::host_caches().l2
}

support::fresh_tuning_test!(
    conservative_profile_peels_where_the_half_l2_rule_admits,
    {
        let n = blocking_order();
        let expected = if half_l2_admits(n) {
            WinogradRoute::Winograd
        } else {
            WinogradRoute::Classical
        };
        assert_eq!(route_at_blocking_order(), expected);
    },
    installed_karatsuba_order_keeps_the_square_whole,
    {
        let n = blocking_order();
        let mut selectors = CoreSelectors::CONSERVATIVE;
        selectors.gemm = selectors
            .gemm
            .with_sliced_karatsuba_min_order(NonZeroUsize::new(n / 2));
        tuning::install(support::prepared_core(CoreTuning::from_selectors(
            selectors,
        )))
        .unwrap();
        assert_eq!(route_at_blocking_order(), WinogradRoute::Classical);
    }
);

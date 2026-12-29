//! Kernels that forced products over Montgomery primes take, with the
//! ordinary results.

use super::bit_products::exactly;
use super::*;
use crate::gfp::simd_ops::PrimeGemmRoute;
use crate::tuning::MontgomeryGemmRoute;
use crate::tuning::{ExactTile, MontgomeryGemm};
use gf2_kernels_simd::fp_medium_f64::{detect, max_exact_digit_width};
use std::num::NonZeroU32;

const P25: u64 = 16_777_213;
const P62: u64 = (1 << 62) - 57;

fn routes(product: MontgomeryProduct) -> Routes {
    Routes::AUTOMATIC.with_montgomery(product)
}

fn kernel(kernel: MontgomeryKernel) -> MontgomeryProduct {
    MontgomeryProduct::AUTOMATIC.with_kernel(kernel)
}

fn from_bytes(bytes: usize) -> MontgomeryProduct {
    kernel(MontgomeryKernel::Admit(exactly(bytes)))
}

/// `Digits(count)` where the host has the digit kernels.
fn digits(count: u32) -> PrimeGemmRoute {
    if detect().is_some() {
        PrimeGemmRoute::Digits(count as usize)
    } else {
        PrimeGemmRoute::Deferred
    }
}

/// The executed route of an `m × k × n` product, which has the ordinary
/// result and the predicted route.
fn run<const P: u64>(routes: Routes, (m, k, n): (usize, usize, usize)) -> PrimeGemmRoute {
    let matrix = |rows: usize, cols: usize, factor: u64| {
        let data = (0..(rows * cols) as u64)
            .map(|i| Fp::<P>::new((P - 1).wrapping_sub(i.wrapping_mul(factor)) % P));
        FieldMatrix::from_row_major(rows, cols, data.collect())
    };
    let (a, b) = (
        matrix(m, k, 0x9e37_79b9_7f4a_7c15),
        matrix(k, n, 0xd1b5_4a32_d192_ed03),
    );
    let (product, observed) = observe_gemm(|| gemm(routes, &a, &b));
    assert_eq!(product, ordinary(&a, &b), "{m}x{k}x{n} {routes:?}");
    let predicted = prime_gemm_route::<Fp<P>>(routes, m, k, n);
    let executed = observed.prime_route().unwrap_or(PrimeGemmRoute::Deferred);
    assert_eq!(executed, predicted, "{m}x{k}x{n} {routes:?}");
    executed
}

fn check_kernels<const P: u64>() {
    let bits = (P - 1).ilog2() + 1;
    for shape @ (m, k, n) in [(1, 1, 1), (3, 64, 11), (4, 65, 12), (5, 63, 25)] {
        assert_eq!(
            run::<P>(routes(kernel(MontgomeryKernel::Integer)), shape),
            PrimeGemmRoute::Deferred
        );
        let forced = kernel(MontgomeryKernel::Digits);
        let exact = max_exact_digit_width(k).unwrap();
        assert_eq!(
            run::<P>(routes(forced), shape),
            digits(bits.div_ceil(exact))
        );
        for width in [8, 16, exact, exact + 1] {
            let product = forced.with_digit_width(exactly(width as usize));
            let expected = if width <= exact {
                digits(bits.div_ceil(width))
            } else {
                PrimeGemmRoute::Deferred
            };
            for tile in [ExactTile::FourByTwelve, ExactTile::OneByFour] {
                for group in [1, 3, usize::MAX] {
                    let product = product
                        .with_tile(DigitTile::Exactly(tile))
                        .with_panel_group(exactly(group));
                    assert_eq!(run::<P>(routes(product), shape), expected, "{product:?}");
                }
            }
        }
        // The footprint gate keeps the full-tile requirement of its tile.
        let bytes = 8 * m.min(n) * k;
        for tile in [ExactTile::FourByTwelve, ExactTile::OneByFour] {
            let (mr, nr) = tile.shape();
            for (minimum, reached) in [(1, true), (bytes, true), (bytes + 1, false)] {
                let route = run::<P>(
                    routes(from_bytes(minimum).with_tile(DigitTile::Exactly(tile))),
                    shape,
                );
                let admitted = detect().is_some() && reached && m >= mr && n >= nr;
                assert_eq!(
                    matches!(route, PrimeGemmRoute::Digits(_)),
                    admitted,
                    "{minimum} bytes, {tile:?}, {shape:?}"
                );
            }
        }
    }
}

#[test]
fn montgomery_products_take_the_forced_kernel() {
    check_kernels::<65_537>();
    check_kernels::<P25>();
    check_kernels::<4_294_967_291>();
    check_kernels::<P62>();
}

/// The gate admits one centered word per operand, which forced digits replace
/// by the full-length decomposition.
#[test]
fn the_footprint_gate_keeps_the_automatic_decomposition() {
    let shape = (4, 256, 12);
    assert_eq!(run::<P25>(routes(from_bytes(1)), shape), digits(1));
    let forced = routes(kernel(MontgomeryKernel::Digits));
    assert_eq!(run::<P25>(forced, shape), digits(2));
}

#[test]
fn forced_choices_resolve_each_option() {
    assert_eq!(
        MontgomeryProduct::AUTOMATIC.resolve(),
        MontgomeryGemm::default()
    );
    let forced = from_bytes(8)
        .with_tile(DigitTile::Exactly(ExactTile::OneByFour))
        .with_panel_group(exactly(9))
        .with_digit_width(exactly(10));
    assert_eq!(
        forced.resolve(),
        MontgomeryGemm {
            route: MontgomeryGemmRoute::Auto,
            min_operand_bytes: NonZeroUsize::new(8),
            tile: ExactTile::OneByFour,
            panel_group: NonZeroUsize::new(9),
            digit_width: NonZeroU32::new(10),
        }
    );
}

#[test]
fn extension_products_pass_the_kernel_to_their_base() {
    use tower_fields::Fq2Large;
    let element = |i: u64| Fq2Large::new(Fp::new(i * 97 % 65_537), Fp::new(i * 89 % 65_537));
    let data = |len: u64| (1..=len).map(element).collect();
    let a = FieldMatrix::from_row_major(5, 63, data(5 * 63));
    let b = FieldMatrix::from_row_major(63, 13, data(63 * 13));
    let expected = gemm_with_panel_threshold(&a, &b, PanelThreshold::Generic);
    for (kind, route) in [
        (MontgomeryKernel::Integer, None),
        (MontgomeryKernel::Digits, detect().map(|_| digits(1))),
    ] {
        let routes = routes(kernel(kind));
        let (product, observed) =
            observe_gemm(|| panel_gemm(routes, &a, &b, PanelThreshold::Karatsuba));
        assert_eq!(product, expected);
        assert_eq!(observed.prime_route(), route, "{kind:?}");
    }
}

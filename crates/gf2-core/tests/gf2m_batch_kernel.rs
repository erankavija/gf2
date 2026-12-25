//! The GF(2^m) batch kernels match scalar Barrett reduction.

use gf2_core::gf2m::barrett::{clmul, naive_reduce, BarrettReducer};
use gf2_core::gf2m::{Gf2mWideConfig, Poly11d};
use gf2_kernels_simd::gf2m_batch::detect;

const POLY_8: u64 = 0x100 | Poly11d::MODULUS[0];

fn scalar_products(a: &[u64], b: &[u64], poly: u64, degree: u32) -> Vec<u64> {
    a.iter()
        .zip(b)
        .map(|(&a, &b)| naive_reduce(clmul(a, b), poly.into(), degree))
        .collect()
}

fn primitive_polys() -> &'static [(u32, u64)] {
    &[
        (8, POLY_8),
        (16, 0b1_0001_0000_0000_1011), // x^16 + x^12 + x^3 + x + 1
        (32, 0b1_0000_0000_0100_0000_0000_0000_0000_0111), // x^32 + x^22 + x^2 + x + 1
    ]
}

#[test]
fn batch_mul_matches_scalar_for_each_supported_m() {
    let fns = gf2_kernels_simd::contract::require_detected("gf2m_batch::detect()", detect());

    for &(m, poly) in primitive_polys() {
        let mu = BarrettReducer::new(poly.into(), m).mu() as u64;
        let mask = (1u64 << m) - 1;
        let n = 33; // odd to exercise the tail handler

        let a: Vec<u64> = (0..n)
            .map(|i| {
                let v = gf2_core::rng::Lcg::new(0xA5A5_A5A5 ^ i as u64).next_u64();
                v & mask
            })
            .collect();
        let b: Vec<u64> = (0..n)
            .map(|i| {
                let v = gf2_core::rng::Lcg::new(0x5A5A_5A5A ^ i as u64).next_u64();
                v & mask
            })
            .collect();

        let mut got = vec![0u64; n];
        (fns.mul_fn)(&a, &b, &mut got, mu, poly, m);

        let expected = scalar_products(&a, &b, poly, m);

        assert_eq!(got, expected, "mismatch at m={m}, poly={poly:#x}");
    }
}

#[test]
fn batch_square_matches_scalar_for_each_supported_m() {
    let fns = gf2_kernels_simd::contract::require_detected("gf2m_batch::detect()", detect());

    for &(m, poly) in primitive_polys() {
        let mu = BarrettReducer::new(poly.into(), m).mu() as u64;
        let mask = (1u64 << m) - 1;
        let n = 17;

        let a: Vec<u64> = (0..n)
            .map(|i| gf2_core::rng::Lcg::new(0xC3C3_C3C3 ^ i as u64).next_u64() & mask)
            .collect();

        let mut got = vec![0u64; n];
        (fns.square_fn)(&a, &mut got, mu, poly, m);

        let expected = scalar_products(&a, &a, poly, m);

        assert_eq!(got, expected, "square mismatch at m={m}");
    }
}

#[test]
fn batch_mul_word_boundary_lengths() {
    let fns = gf2_kernels_simd::contract::require_detected("gf2m_batch::detect()", detect());

    // Lengths around the 4-element YMM-lane unroll.
    let lengths = [0usize, 1, 3, 4, 5, 7, 8, 9, 15, 16, 17, 31, 32, 33];
    let m: u32 = 8;
    let poly: u64 = POLY_8;
    let mu = BarrettReducer::new(poly.into(), m).mu() as u64;
    let mask = (1u64 << m) - 1;

    for &len in &lengths {
        let a: Vec<u64> = (0..len)
            .map(|i| (i as u64).wrapping_mul(0x9E37_79B9) & mask)
            .collect();
        let b: Vec<u64> = (0..len)
            .map(|i| (i as u64).wrapping_mul(0x6C62_272E) & mask)
            .collect();

        let mut got = vec![0u64; len];
        (fns.mul_fn)(&a, &b, &mut got, mu, poly, m);

        let expected = scalar_products(&a, &b, poly, m);

        assert_eq!(got, expected, "boundary mismatch at len={len}");
    }
}

#[test]
fn batch_mul_handles_zero_inputs() {
    let fns = gf2_kernels_simd::contract::require_detected("gf2m_batch::detect()", detect());

    let m: u32 = 8;
    let poly: u64 = POLY_8;
    let mu = BarrettReducer::new(poly.into(), m).mu() as u64;

    let a: Vec<u64> = vec![0, 1, 0, 0xAB, 0xCD, 0, 0xFF, 0];
    let b: Vec<u64> = vec![0xFF, 0, 1, 0, 0xAB, 0xCD, 0xEF, 0];
    let mut got = vec![0u64; a.len()];
    (fns.mul_fn)(&a, &b, &mut got, mu, poly, m);

    let expected = scalar_products(&a, &b, poly, m);
    assert_eq!(got, expected);
}

#[test]
fn naive_reduce_smoke() {
    let p: u64 = POLY_8;
    // (x+1) * (x+1) = x^2 + 1, no reduction required at m=8
    let prod: u128 = clmul(0b11, 0b11);
    assert_eq!(naive_reduce(prod, p.into(), 8), 0b101);
}

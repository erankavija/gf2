//! The GF(2^8) byte-region APIs against the field's own element arithmetic,
//! on the kernels the build and host dispatch: region lengths at the word and
//! vector boundaries, unaligned windows, every constant, both moduli, and
//! products across the cache-block edges.

use gf2_core::gf2m::{Gf256GemmBlocking, Gf2mField, Gf2mWideConfig, Poly11b};
use gf2_core::kernels::ops::{xor_bytes_inplace, xor_bytes_kernel};
use gf2_core::rng::Lcg;
use std::num::NonZeroUsize;

fn byte(rng: &mut Lcg) -> u8 {
    (rng.next_u64() >> 56) as u8
}

fn fields() -> [Gf2mField; 2] {
    [
        Gf2mField::gf256(),
        Gf2mField::new(8, 0x100 | Poly11b::MODULUS[0]),
    ]
}

fn product(field: &Gf2mField, a: u8, b: u8) -> u8 {
    (field.element(u64::from(a)) * field.element(u64::from(b))).value() as u8
}

const LENGTHS: [usize; 20] = [
    0, 1, 7, 8, 9, 15, 16, 17, 31, 32, 33, 63, 64, 65, 95, 96, 127, 128, 129, 4099,
];

#[test]
fn axpy_matches_element_arithmetic_at_every_boundary_length() {
    let mut rng = Lcg::new(1);
    for field in fields()
        .into_iter()
        .flat_map(|f| [f.clone().with_scalar_dispatch(true), f])
    {
        let axpy = field.resolve_gf256_axpy();
        for len in LENGTHS {
            for (x_offset, y_offset) in [(0, 0), (1, 0), (0, 3), (5, 7)] {
                let c = byte(&mut rng);
                let x: Vec<u8> = (0..len + x_offset).map(|_| byte(&mut rng)).collect();
                let y: Vec<u8> = (0..len + y_offset).map(|_| byte(&mut rng)).collect();
                let mut got = y.clone();
                field.gf256_axpy(c, &x[x_offset..], &mut got[y_offset..]);
                let mut reused = y.clone();
                axpy(c, &x[x_offset..], &mut reused[y_offset..]);
                assert_eq!(reused, got);
                assert_eq!(got[..y_offset], y[..y_offset]);
                for i in 0..len {
                    let expected = y[y_offset + i] ^ product(&field, c, x[x_offset + i]);
                    assert_eq!(got[y_offset + i], expected, "len {len} index {i}");
                }
            }
        }
    }
}

#[test]
fn axpy_and_scale_match_element_arithmetic_for_every_constant() {
    let x: Vec<u8> = (0..=255).collect();
    for field in fields() {
        for c in 0..=255u8 {
            let mut y = vec![0x5a; 256];
            field.gf256_axpy(c, &x, &mut y);
            let mut scaled = x.clone();
            field.gf256_scale(c, &mut scaled);
            for (v, &got) in y.iter().enumerate() {
                let p = product(&field, c, v as u8);
                assert_eq!(got, 0x5a ^ p);
                assert_eq!(scaled[v], p);
            }
        }
    }
}

#[test]
fn axpy_preserves_guards_at_every_destination_vector_phase() {
    let mut rng = Lcg::new(8);
    for field in fields() {
        let products: Vec<u8> = (0..=255).map(|x| product(&field, 0x8e, x)).collect();
        for len in (0..=65).chain([127, 128, 129, 4095, 4096, 4097]) {
            for phase in 0..32 {
                for x_offset in [0, 1, 31] {
                    let x: Vec<u8> = (0..len + 32).map(|_| byte(&mut rng)).collect();
                    let mut got: Vec<u8> = (0..len + 64).map(|_| byte(&mut rng)).collect();
                    let y_offset = (phase + 32 - got.as_ptr() as usize % 32) % 32;
                    let mut expected = got.clone();
                    for i in 0..len {
                        expected[y_offset + i] ^= products[usize::from(x[x_offset + i])];
                    }
                    field.gf256_axpy(
                        0x8e,
                        &x[x_offset..x_offset + len],
                        &mut got[y_offset..y_offset + len],
                    );
                    assert_eq!(got, expected, "len {len}, phase {phase}, x {x_offset}");
                }
            }
        }
    }
}

#[test]
fn gemm_matches_element_arithmetic_across_block_edges() {
    let mut rng = Lcg::new(2);
    for field in fields() {
        for (m, k, n) in [
            (0, 4, 5),
            (4, 0, 5),
            (4, 5, 0),
            (1, 1, 1),
            (3, 7, 31),
            (5, 33, 65),
            (7, 257, 3),
            (2, 3, 1025),
            (9, 260, 1057),
        ] {
            let a: Vec<u8> = (0..m * k).map(|_| byte(&mut rng)).collect();
            let b: Vec<u8> = (0..k * n).map(|_| byte(&mut rng)).collect();
            let mut c = vec![0xc3; m * n];
            field.gf256_gemm(m, k, n, &a, &b, &mut c);
            for i in 0..m {
                for j in 0..n {
                    let expected = (0..k).fold(0, |sum, p| {
                        sum ^ product(&field, a[i * k + p], b[p * n + j])
                    });
                    assert_eq!(c[i * n + j], expected, "{m}x{k}x{n} at {i},{j}");
                }
            }
        }
    }
}

#[test]
fn gemm_matches_scalar_with_every_right_operand_vector_phase() {
    let mut rng = Lcg::new(9);
    let odd_blocks = Gf256GemmBlocking::new(
        NonZeroUsize::new(7).unwrap(),
        NonZeroUsize::new(33).unwrap(),
        NonZeroUsize::new(11).unwrap(),
    );
    for field in fields() {
        for n in [32, 33, 63, 64, 65, 1024, 1025] {
            let (m, k) = (5, 17);
            let a: Vec<u8> = (0..m * k).map(|_| byte(&mut rng)).collect();
            let b: Vec<u8> = (0..k * n).map(|_| byte(&mut rng)).collect();
            let expected: Vec<u8> = (0..m * n)
                .map(|at| {
                    (0..k).fold(0, |sum, p| {
                        sum ^ product(&field, a[(at / n) * k + p], b[p * n + at % n])
                    })
                })
                .collect();
            for phase in 0..32 {
                let mut storage = vec![0; k * n + 64];
                let offset = (phase + 32 - storage.as_ptr() as usize % 32) % 32;
                storage[offset..offset + b.len()].copy_from_slice(&b);
                for blocking in [Gf256GemmBlocking::structural(), odd_blocks] {
                    let mut c = vec![0x5a; m * n + 2];
                    field.gf256_gemm_with(
                        m,
                        k,
                        n,
                        &a,
                        &storage[offset..offset + b.len()],
                        &mut c[1..1 + m * n],
                        blocking,
                    );
                    assert_eq!(&c[1..1 + m * n], &expected, "n {n}, phase {phase}");
                    assert_eq!((c[0], c[1 + m * n]), (0x5a, 0x5a));
                }
            }
        }
    }
}

#[test]
fn gemm_gives_one_product_under_every_blocking_and_tile() {
    let mut rng = Lcg::new(3);
    let blocking = |depth, width, tile| {
        Gf256GemmBlocking::new(
            NonZeroUsize::new(depth).unwrap(),
            NonZeroUsize::new(width).unwrap(),
            NonZeroUsize::new(tile).unwrap(),
        )
    };
    let structural = Gf256GemmBlocking::structural();
    for field in fields() {
        for (m, k, n) in [
            (5, 33, 65),
            (9, structural.depth() + 1, 70),
            (3, 7, structural.width() + 1),
            (4, structural.tile() + 3, structural.tile() * 2 + 5),
        ] {
            let a: Vec<u8> = (0..m * k).map(|_| byte(&mut rng)).collect();
            let b: Vec<u8> = (0..k * n).map(|_| byte(&mut rng)).collect();
            let b_t: Vec<u8> = (0..n * k).map(|i| b[(i % k) * n + i / k]).collect();
            let mut expected = vec![0; m * n];
            field.gf256_gemm(m, k, n, &a, &b, &mut expected);
            let mut transposed = vec![0x5a; m * n];
            field.gf256_gemm_transposed(m, k, n, &a, &b_t, &mut transposed);
            assert_eq!(transposed, expected, "{m}x{k}x{n} transposed");
            for blocking in [
                blocking(1, 1, 1),
                blocking(3, 33, 7),
                blocking(16, 32, 64),
                blocking(k, n, k.max(n) + 1),
            ] {
                let mut c = vec![0x5a; m * n];
                field.gf256_gemm_with(m, k, n, &a, &b, &mut c, blocking);
                assert_eq!(c, expected, "{m}x{k}x{n} under {blocking:?}");
                let mut c = vec![0x5a; m * n];
                field.gf256_gemm_transposed_with(m, k, n, &a, &b_t, &mut c, blocking);
                assert_eq!(c, expected, "{m}x{k}x{n} transposed under {blocking:?}");
            }
        }
    }
}

/// Shapes with an empty dimension, each paired with an extent past one or both
/// cache blocks of the product, so the blocked traversal steps over a block
/// edge of an empty operand.
const DEGENERATE_SHAPES: [(usize, usize, usize); 9] = [
    (0, 257, 5),
    (0, 3, 1025),
    (0, 257, 1025),
    (4, 0, 1025),
    (0, 0, 1025),
    (4, 257, 0),
    (0, 257, 0),
    (1025, 0, 0),
    (5, 0, 3),
];

#[test]
fn degenerate_products_write_the_empty_or_zero_matrix() {
    for field in fields() {
        for (m, k, n) in DEGENERATE_SHAPES {
            let a = vec![0x37u8; m * k];
            let b = vec![0x91u8; k * n];
            let mut c = vec![0xc3u8; m * n];
            field.gf256_gemm(m, k, n, &a, &b, &mut c);
            assert!(c.iter().all(|&v| v == 0), "{m}x{k}x{n}");
        }
    }
}

#[test]
fn xor_accepts_independently_offset_byte_regions() {
    let xor = xor_bytes_kernel();
    for len in LENGTHS {
        let src: Vec<_> = (0..=len).map(|i| i as u8).collect();
        let mut dst = vec![0x5a; len];
        let mut reused = dst.clone();
        xor_bytes_inplace(&mut dst, &src[1..]);
        xor(&mut reused, &src[1..]);
        assert_eq!(reused, dst);
        assert!(dst.iter().zip(&src[1..]).all(|(&y, &x)| y == 0x5a ^ x));
    }
}

#[test]
#[should_panic(expected = "region lengths differ")]
fn resolved_xor_rejects_regions_of_different_lengths() {
    xor_bytes_kernel()(&mut [0; 31], &[0; 32]);
}

#[test]
#[should_panic(expected = "region lengths differ")]
fn resolved_axpy_rejects_regions_of_different_lengths() {
    Gf2mField::gf256().resolve_gf256_axpy()(3, &[0; 33], &mut [0; 32]);
}

#[test]
#[should_panic(expected = "need a GF(2^8) field")]
fn resolving_axpy_rejects_other_degrees() {
    let _ = Gf2mField::gf65536().resolve_gf256_axpy();
}

#[test]
#[should_panic(expected = "need a GF(2^8) field")]
fn scale_rejects_other_degrees() {
    Gf2mField::gf65536().gf256_scale(1, &mut []);
}

#[test]
#[should_panic(expected = "region lengths differ")]
fn axpy_rejects_regions_of_different_lengths() {
    Gf2mField::gf256().gf256_axpy(3, &[0; 33], &mut [0; 32]);
}

#[test]
#[should_panic(expected = "c holds m * n bytes")]
fn gemm_rejects_a_short_output() {
    Gf2mField::gf256().gf256_gemm(2, 2, 2, &[0; 4], &[0; 4], &mut [0; 3]);
}

#[test]
#[should_panic(expected = "need a GF(2^8) field")]
fn the_byte_operations_reject_other_degrees() {
    Gf2mField::gf65536().gf256_axpy(3, &[0; 4], &mut [0; 4]);
}

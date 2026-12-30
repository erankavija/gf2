//! Block widths, padding and transpose tiles that forced choices set, with the
//! ordinary results.

use super::bit_products::{exactly, on_pool, random};
use super::*;
use crate::compute::{HostCaches, L2Geometry};
use crate::gf2m::{Gf256, Gf256GemmBlocking, Gf2mElement, Gf2mField, Gf2mWide, Poly11b};
use crate::rng::Lcg;
use tower_fields::Fq3Fp31Beta11;

const TILES: [usize; 6] = [1, 3, 16, 64, 4096, usize::MAX];

fn check_transpose_tiles() {
    fn check<F: FiniteField>(element: impl Fn(u64) -> F) {
        for (m, n) in [(1, 1), (7, 65), (130, 31)] {
            let a = random(m, n, 131, &element);
            let expected = a.transpose();
            for bytes in TILES {
                let routes = Routes::AUTOMATIC.with_transpose_tile(exactly(bytes));
                let (t, seen) = observe_gemm(|| routes.on(&a).transpose());
                assert_eq!(t, expected, "{m}x{n}, {bytes} bytes");
                assert_eq!(seen.transpose_tile, Some(bytes));
            }
        }
    }
    check(Fp::<65521>::new);
    check(Gf2mWide::<1, Poly11b>::from_u64);

    // The first product transposes its right operand, the second packs bytes.
    fn check_product<const P: u64>() {
        let a = random(9, 33, 137, Fp::<P>::new);
        let b = random(33, 17, 139, Fp::<P>::new);
        for bytes in TILES {
            let routes = Routes::AUTOMATIC.with_transpose_tile(exactly(bytes));
            let (product, seen) = observe_gemm(|| gemm(routes, &a, &b));
            assert_eq!(product, ordinary(&a, &b), "{bytes} bytes");
            assert_eq!(seen.transpose_tile, Some(bytes), "P = {P}");
        }
    }
    check_product::<65521>();
    check_product::<31>();
}

fn check_byte_panels() {
    let group = if byte_products::byte_vectors() { 4 } else { 1 };
    let n = 70;
    for cols in [1, 3, 4, 6, 64, usize::MAX] {
        let routes = Routes::AUTOMATIC.with_byte_panels(exactly(cols));
        let whole = if cols < group {
            cols
        } else {
            cols / group * group
        };
        let width = Some(whole.min(n));

        let a = random(5, 9, 149, Fp::<31>::new);
        let b = random(9, n, 151, Fp::<31>::new);
        let (product, seen) = observe_gemm(|| gemm(routes, &a, &b));
        assert_eq!(product, ordinary(&a, &b), "{cols} columns");
        assert_eq!(seen.byte_panel_cols, width, "{cols} columns");

        #[cfg(feature = "test-support")]
        {
            // The canonical helper detects the vector kernel independently
            // of production SIMD dispatch. It packs groups of four columns.
            let b_t = b.transpose();
            let mut out = vec![Fp::new(1); 5 * n];
            let (ran, seen) = observe_gemm(|| {
                crate::gfp::simd_ops::try_canonical_byte_lane_gemm(
                    routes,
                    a.as_data_slice(),
                    b_t.as_data_slice(),
                    5,
                    9,
                    n,
                    &mut out,
                )
            });
            if ran {
                assert_eq!(out, product.as_data_slice());
                let grouped = if cols < 4 { cols } else { cols / 4 * 4 };
                assert_eq!(seen.byte_panel_cols, Some(grouped.min(n)), "{cols} columns");
            }
        }

        // Compact evaluation multiplies the same residues.
        let element = |x: u64| {
            let limb = |t: u64| Fp::new((x >> (8 * t)) % 31);
            Fq3Fp31Beta11::new(limb(0), limb(1), limb(2))
        };
        let a = random(5, 9, 157, element);
        let b = random(9, n, 163, element);
        let threshold = PanelThreshold::EvaluationInterpolation;
        let (product, seen) = on_pool(1, || observe_gemm(|| panel_gemm(routes, &a, &b, threshold)));
        assert_eq!(product, ordinary(&a, &b), "{cols} columns");
        assert_eq!(seen.byte_panel_cols, width, "{cols} columns");
    }
}

/// Runs `product` unpadded and padded by one and two lines, on rows of 128
/// bytes, which fit the block kernels.
fn check_padded(product: impl Fn(Routes)) {
    let L2Geometry { line, sets, .. } = HostCaches::l2_geometry();
    let strip = crate::gf256_region(false).gemm_strip;
    let pads = line.is_multiple_of(strip) && 128usize.is_multiple_of(line) && sets > 8;
    for (padding, lines) in [
        (Gf256Padding::Unpadded, 0),
        (Gf256Padding::Lines(NonZeroUsize::new(1).unwrap()), 1),
        (Gf256Padding::Lines(NonZeroUsize::new(2).unwrap()), 2),
    ] {
        let routes = Routes::AUTOMATIC.with_gf256_padding(padding);
        let ((), seen) = observe_gemm(|| product(routes));
        if pads || lines == 0 {
            assert_eq!(seen.right_stride, Some(128 + lines * line), "{padding:?}");
        }
    }
}

fn check_padding() {
    const N: usize = 128;
    let field = Gf2mField::gf256();
    let bytes = |len: usize, seed| -> Vec<u8> {
        let mut rng = Lcg::new(seed);
        (0..len).map(|_| rng.next_u64() as u8).collect()
    };
    let (a, b) = (bytes(3 * 5, 167), bytes(5 * N, 173));
    let mut expected = vec![0; 3 * N];
    field.gf256_gemm(3, 5, N, &a, &b, &mut expected);
    check_padded(|routes| {
        let mut out = vec![0; 3 * N];
        let blocking = Gf256GemmBlocking::structural();
        gf256_gemm_with(routes, &field, (3, 5, N), &a, &b, &mut out, blocking);
        assert_eq!(out, expected, "{routes:?}");
    });
    let b_t: Vec<_> = (0..5 * N).map(|i| b[i % 5 * N + i / 5]).collect();
    check_padded(|routes| {
        let mut out = vec![0xff; 3 * N];
        let blocking = Gf256GemmBlocking::structural();
        gf256_gemm_transposed_with(routes, &field, (3, 5, N), &a, &b_t, &mut out, blocking);
        assert_eq!(out, expected, "{routes:?}");
    });

    fn check_product<F: FiniteField>(element: impl Fn(u64) -> F) {
        let a = random(9, 5, 179, &element);
        let b = random(5, N, 181, &element);
        let expected = ordinary(&a, &b);
        check_padded(|routes| assert_eq!(gemm(routes, &a, &b), expected, "{routes:?}"));
    }
    check_product(|x| Gf256::<Poly11b>::new(x as u8));
    check_product(|x| Gf2mWide::<1, Poly11b>::from_u64(x & 255));
    check_product(|x| field.element(x & 255));

    let square = |seed| random(2 * N, 2 * N, seed, |x| Gf256::<Poly11b>::new(x as u8));
    let (a, b) = (square(191), square(193));
    let expected = ordinary(&a, &b);
    check_padded(|routes| {
        let product = gemm_winograd_with_threshold(routes, &a, &b, 2 * N);
        assert_eq!(product, expected, "{routes:?}");
    });

    // The updates of a packed triangle.
    if Gf2mElement::simd_ple_panel_lane(Gf256Product::Automatic, Some(&field.one())).is_some() {
        const LEAF: NonZeroUsize = NonZeroUsize::new(8).unwrap();
        let mut a = random(32, 32, 197, |x| field.element(x & 255));
        for i in 0..32 {
            a.set(i, i, field.element(3));
        }
        let b = random(32, N, 199, |x| field.element(x & 255));
        let mut expected = b.clone();
        triangular::trsm_lower(a.submat(.., ..), expected.submat_mut(.., ..));
        check_padded(|routes| {
            let routes = routes.with_triangular_leaf(TriangularLeaf::MaxDim(LEAF));
            let mut x = b.clone();
            trsm_lower(routes, a.submat(.., ..), x.submat_mut(.., ..));
            assert_eq!(x, expected, "{routes:?}");
        });
    }
}

/// Rows of one whole set span conflict, so ordinary dispatch pads them.
#[test]
fn unpadded_rows_keep_a_conflicting_stride() {
    let L2Geometry { line, sets, .. } = HostCaches::l2_geometry();
    if sets == 1 {
        return;
    }
    let n = line * sets;
    let field = Gf2mField::gf256();
    let (a, b) = (vec![1; 64], vec![1; 64 * n]);
    let stride = |padding| {
        let routes = Routes::AUTOMATIC.with_gf256_padding(padding);
        let mut c = vec![1; n];
        let blocking = Gf256GemmBlocking::structural();
        let ((), seen) = observe_gemm(|| {
            gf256_gemm_with(routes, &field, (1, 64, n), &a, &b, &mut c, blocking);
        });
        assert!(c.iter().all(|&x| x == 0));
        seen.right_stride.unwrap()
    };
    assert_eq!(stride(Gf256Padding::Unpadded), n);
    if line.is_multiple_of(crate::gf256_region(false).gemm_strip) {
        assert!(stride(Gf256Padding::Automatic) > n);
    }
}

#[test]
fn products_take_the_forced_transpose_tile() {
    check_transpose_tiles();
}

#[test]
fn products_take_the_forced_byte_panels() {
    check_byte_panels();
}

#[test]
fn products_take_the_forced_padding() {
    check_padding();
}

#[test]
fn horner_products_take_scoped_routes() {
    let a = random(17, 17, 183, Fp::<31>::new);
    let p = FieldPoly::monomial(Fp::new(1), 2);
    let routes = Routes::AUTOMATIC.with_byte_panels(exactly(3));
    let (actual, seen) = observe_gemm(|| routes.on(&p).eval_at_matrix(&a));
    assert_eq!(actual, p.eval_at_matrix(&a));
    assert_eq!(seen.byte_panel_cols, Some(3));
}

macro_rules! check_expression {
    ($routes:expr, $actual:ident, $expected:ident, $witness:ident, $expr:expr) => {{
        use crate::field::expr::{kernel_counts, reset_kernel_counts, Evaluate};
        reset_kernel_counts();
        ($expr).evaluate_into(&mut $expected);
        let counts = kernel_counts();
        reset_kernel_counts();
        let (_, seen) = observe_gemm(|| $routes.own($expr).evaluate_into(&mut $actual));
        assert_eq!(kernel_counts(), counts);
        assert_eq!($actual, $expected);
        assert_eq!(seen.$witness, Some(3));
    }};
}

#[test]
fn fused_products_take_scoped_routes() {
    let a = random(7, 9, 181, Fp::<31>::new);
    let b = random(9, 17, 183, Fp::<31>::new);
    let c = random(7, 17, 185, Fp::<31>::new);
    let routes = Routes::AUTOMATIC.with_byte_panels(exactly(3));
    let mut actual = c.clone();
    let mut expected = c.clone();
    check_expression!(routes, actual, expected, byte_panel_cols, &a * &b);
    check_expression!(routes, actual, expected, byte_panel_cols, (&a * &b) + &c);
    check_expression!(routes, actual, expected, byte_panel_cols, &c + (&a * &b));
    check_expression!(
        routes,
        actual,
        expected,
        byte_panel_cols,
        (&a * &b) + (&c * Fp::new(3))
    );
    check_expression!(
        routes,
        actual,
        expected,
        byte_panel_cols,
        (&c * Fp::new(3)) + (&a * &b)
    );
}

#[test]
fn transposed_products_take_scoped_routes() {
    let a = random(9, 7, 181, Fp::<31>::new);
    let b = random(9, 17, 183, Fp::<31>::new);
    let c = random(7, 17, 185, Fp::<31>::new);
    let routes = Routes::AUTOMATIC.with_transpose_tile(exactly(3));
    let mut actual = c.clone();
    let mut expected = c.clone();
    check_expression!(routes, actual, expected, transpose_tile, a.t() * &b);
    check_expression!(routes, actual, expected, transpose_tile, (a.t() * &b) + &c);
    let alpha = Fp::<31>::new(2);
    let beta = Fp::<31>::new(3);
    check_expression!(
        routes,
        actual,
        expected,
        transpose_tile,
        (alpha * a.t()) * &b
    );
    check_expression!(
        routes,
        actual,
        expected,
        transpose_tile,
        (alpha * a.t()) * &b + beta * &c
    );
    check_expression!(
        routes,
        actual,
        expected,
        transpose_tile,
        beta * &c + (alpha * a.t()) * &b
    );
}

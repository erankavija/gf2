//! Shared conformance suite of the extension-field panel product
//! ([`gf2_core::field::panel_gemm`]) over the four carriers `QuadraticExt`,
//! `CubicExt`, `ConstQuotient` and `QuotientElement`.
//!
//! Every carrier runs [`conformance`]: at each shape with `m`, `k` and `n` in
//! `{0, 1, 63, 64, 65}` each forced panel algorithm returns the forced generic
//! route's matrix coefficient for coefficient, with coordinates `p - 1` among
//! the inputs and in an all-`(p - 1)` product; a non-empty product reports its selected algorithm and product count
//! base products; the forced generic route runs none; and the default `gemm`
//! agrees with both. The fields cover a Montgomery-form prime base, moduli
//! with every lower coefficient nonzero, two irreducible moduli of one degree,
//! nested towers, quotients over extension bases and relative degree 1.

use std::panic::{catch_unwind, AssertUnwindSafe};

#[path = "support/byte_products.rs"]
mod byte_products;
use byte_products::byte_vectors;

#[path = "support/gemm_hooks.rs"]
mod gemm_hooks;

#[path = "support/panel_products.rs"]
mod panel_products;

use gf2_core::field::expr::Evaluate;
use gf2_core::field::extension::FieldIdentity;
use gf2_core::field::matrix::{
    gemm, gemm_axpy_into_view_with_panel_threshold, gemm_into_view_with_panel_threshold,
    gemm_with_panel_threshold, observe_gemm, FieldMatrix, GemmTileSite,
};
use gf2_core::field::panel_gemm::{
    base_product_count, last_panel_observation, panel_gemm, panel_route, reset_panel_observation,
    structural_min_volume, PanelAlgorithm, PanelCarrier, PanelRoute, PanelThreshold,
    PanelWorkspace,
};
use gf2_core::field::vec::FieldVec;
use gf2_core::field::{ConstField, FieldPoly, FiniteField};
use gf2_core::gfp::Fp;
use gf2_core::gfpn::{
    ConstQuotient, ConstQuotientConfig, CubicExt, ExtConfig, QuadraticExt, QuotientElement,
    QuotientField,
};
use gf2_core::reference::{
    self, BytePrimeKernel, Extent, KaratsubaFold, MontgomeryKernel, Routes, SkinnyBytes,
    SkinnyLimits, SkinnyOutput,
};
use gf2_core::tuning::{self, CoreSelectors, CoreTuning};
#[allow(unused_imports)]
use gf2_core::{gfp, gfpn};

#[path = "support/tower_fields.rs"]
mod tower_fields;
use tower_fields::{Fq2Fp7NegOne, Fq2Large, Fq2Small, Fq3Fp31Beta11, Fq4Large, Fq6Small};

#[path = "support/carrier_families.rs"]
mod carriers;
use carriers::{
    const_quotient, mix, Gf243, Gf343, Gf4, Gf49A, Gf961, WideCubic, WideTower, ORDERS as SHAPES,
    P62,
};

#[path = "support/quotient_fields.rs"]
#[allow(dead_code)]
mod test_fields;
use test_fields::{Gf81QuotientConfig, Gf9};

/// A prime-field coordinate: `p - 1` for every seed divisible by 5 and for
/// [`EXTREME`], uniform otherwise.
fn coordinate<const P: u64>(seed: u64) -> Fp<P> {
    if seed.is_multiple_of(5) || seed >= EXTREME {
        Fp::new(P - 1)
    } else {
        Fp::new(mix(seed) % P)
    }
}

fn prime_schoolbook<const P: u64>(
    a: &FieldMatrix<Fp<P>>,
    b: &FieldMatrix<Fp<P>>,
) -> FieldMatrix<Fp<P>> {
    let mut expected = FieldMatrix::new(a.rows(), b.cols(), Fp::zero());
    for i in 0..a.rows() {
        for j in 0..b.cols() {
            let value = (0..a.cols()).fold(Fp::zero(), |acc, t| acc + a.get(i, t) * b.get(t, j));
            expected.set(i, j, value);
        }
    }
    expected
}

fn exact(value: usize) -> Extent {
    Extent::Exactly(value.try_into().unwrap())
}
fn prime_gemm_boundaries<const P: u64>() {
    prime_gemm_boundaries_with::<P>(BytePrimeKernel::Automatic);
}

fn prime_gemm_boundaries_with<const P: u64>(kernel: BytePrimeKernel) {
    prime_gemm_under::<P>(Routes::AUTOMATIC.with_byte_prime_kernel(kernel));
}
fn prime_gemm_under<const P: u64>(routes: Routes) {
    #[cfg(feature = "simd")]
    use gf2_core::gfp::simd_ops::PrimeGemmRoute;

    for [a, b] in carriers::prime_products::<P>() {
        let (m, k, n) = (a.rows(), a.cols(), b.cols());
        let expected = prime_schoolbook(&a, &b);
        let (product, _observed) = observe_gemm(|| reference::gemm(routes, &a, &b));
        let (ordinary, _ordinary_observed) = observe_gemm(|| gemm(&a, &b));
        assert_eq!(ordinary, product);
        assert_eq!(product, expected, "Fp<{P}>, shape {m}×{k}×{n}");
        #[cfg(feature = "simd")]
        {
            let route = reference::prime_gemm_route::<Fp<P>>(routes, m, k, n);
            let ordinary_route = reference::prime_gemm_route::<Fp<P>>(Routes::AUTOMATIC, m, k, n);
            assert_eq!(
                _ordinary_observed.prime_route(),
                (ordinary_route != PrimeGemmRoute::Deferred).then_some(ordinary_route)
            );
            assert_eq!(
                _observed.prime_route(),
                (route != PrimeGemmRoute::Deferred).then_some(route)
            );
        }
    }
}

#[test]
fn prime_gemm_hook_workspace_conformance() {
    fn check<const P: u64>() {
        type Matrix<const P: u64> = FieldMatrix<Fp<P>>;
        let cases = SHAPES.into_iter().chain([128]).flat_map(|n| {
            let mut a = matrix(n, n, 9, &Fp::zero(), &coordinate::<P>);
            if n > 0 {
                a.row_mut(n - 1).fill(Fp::zero());
            }
            let b = matrix(n, n, 11, &Fp::zero(), &coordinate::<P>);
            let c = matrix(n, n, 13, &Fp::zero(), &coordinate::<P>);
            let zero = Matrix::zeros(n, n);
            let sum = prime_schoolbook(&a, &b) + prime_schoolbook(&a, &c);
            [
                (a.clone(), Matrix::identity(n), a.clone()),
                (a.clone(), zero.clone(), zero),
                (a, b + c, sum),
            ]
        });
        gemm_hooks::check(cases, &Fp::<P>::one());
    }

    check::<251>();
    check::<65521>();
    check::<{ (1 << 31) - 1 }>();
    check::<P62>();
}

/// Every whole-product prime route runs on a lent part and on fresh buffers
/// with the same results, across the word-boundary orders and the wide shapes
/// that select the float cascades.
#[test]
fn prime_routes_agree_with_and_without_a_loan() {
    fn check<const P: u64>(wide: &[(usize, usize, usize)]) {
        let square = SHAPES.into_iter().map(|n| (n, n, n));
        let shapes: Vec<_> = square.chain(wide.iter().copied()).collect();
        let cases = shapes.iter().map(|&(m, k, n)| {
            let mut a = matrix(m, k, 21, &Fp::zero(), &coordinate::<P>);
            if m > 0 {
                a.row_mut(m - 1).fill(Fp::zero());
            }
            let b = matrix(k, n, 23, &Fp::zero(), &coordinate::<P>);
            let expected = prime_schoolbook(&a, &b);
            (a, b, expected)
        });
        gemm_hooks::check(cases, &Fp::<P>::one());
        #[cfg(feature = "simd")]
        {
            use gf2_core::gfp::simd_ops::PrimeGemmRoute;
            let mut part = Default::default();
            for (m, k, n) in shapes {
                let a = vec![Fp::<P>::one(); m * k];
                let b_t = vec![Fp::<P>::one(); n * k];
                let mut out = vec![Fp::<P>::zero(); m * n];
                let (accepted, observed) = observe_gemm(|| {
                    Fp::<P>::try_simd_gemm_classical(
                        Routes::AUTOMATIC,
                        &a,
                        &b_t,
                        m,
                        k,
                        n,
                        &mut out,
                        Some(&mut part),
                    )
                });
                let route = reference::prime_gemm_route::<Fp<P>>(Routes::AUTOMATIC, m, k, n);
                if accepted
                    && !matches!(route, PrimeGemmRoute::Digits(_) | PrimeGemmRoute::Deferred)
                {
                    assert_eq!(observed.prime_route(), Some(route), "{m}×{k}×{n}");
                }
            }
        }
    }

    // Byte lanes, the u16 panel, the f64 cascade and the Mersenne31 dot, strip
    // and panel routes.
    check::<7>(&[(2, 65, 512)]);
    check::<251>(&[(2, 65, 512), (3, 64, 1024)]);
    check::<257>(&[(2, 65, 512)]);
    check::<65521>(&[(3, 64, 600)]);
    check::<{ (1 << 31) - 1 }>(&[(2, 65, 512), (8, 300, 100)]);
    check::<65537>(&[(64, 1024, 64)]);
}

#[test]
fn byte_lane_conversion_matches_scalar() {
    prime_gemm_boundaries::<3>();
    prime_gemm_boundaries::<5>();
    prime_gemm_boundaries::<17>();
    prime_gemm_boundaries::<7>();
}

#[test]
fn byte_lane_row_major_product_covers_partial_tiles() {
    byte_lane_tiles(Routes::AUTOMATIC);
}
fn byte_lane_tiles(routes: Routes) {
    fn check<const P: u64>(routes: Routes) {
        let mut part = Default::default();
        for (k, n) in [(1, 65), (65, 1), (63, 64), (64, 65), (65, 63)] {
            let a = matrix(3, k, 17, &Fp::zero(), &coordinate::<P>);
            let b = matrix(k, n, 41, &Fp::zero(), &coordinate::<P>);
            let expected = prime_schoolbook(&a, &b);
            assert_eq!(reference::gemm(routes, &a, &b), expected);
            let left: Vec<_> = (0..3).flat_map(|r| a.row(r)).copied().collect();
            let right: Vec<_> = (0..k).flat_map(|r| b.row(r)).copied().collect();
            for lend in [false, true] {
                let mut out = vec![Fp::one(); 3 * n];
                assert!(Fp::try_simd_gemm_row_major(
                    routes,
                    &left,
                    &right,
                    3,
                    k,
                    n,
                    &mut out,
                    lend.then_some(&mut part)
                ));
                for (r, row) in out.chunks_exact(n).enumerate() {
                    assert_eq!(row, expected.row(r));
                }
            }
        }
    }
    check::<17>(routes); // Montgomery radix one
    check::<251>(routes);
}

const BYTE_PRODUCT_WIDTHS: [usize; 6] = [1, 8, 32, 63, 64, 65];

fn prime_byte_lane_products<const P: u64>() {
    prime_byte_lane_products_under::<P>(Routes::AUTOMATIC);
}
fn prime_byte_lane_products_under<const P: u64>(routes: Routes) {
    use gf2_core::gfp::simd_ops::try_canonical_byte_lane_gemm;
    #[cfg(feature = "simd")]
    use gf2_core::gfp::simd_ops::PrimeGemmRoute;

    let byte_lane = cfg!(feature = "simd");
    if byte_lane {
        gf2_kernels_simd::contract::require_detected("avx2", gf2_kernels_simd::fp_small::detect());
    }
    let zero = Fp::<P>::zero();
    for m in [3, 5] {
        for k in [31, 32, 33, 63, 64, 65] {
            for n in BYTE_PRODUCT_WIDTHS {
                let a = matrix(m, k, 11, &zero, &coordinate::<P>);
                let b = matrix(k, n, 29, &zero, &coordinate::<P>);
                let mut expected = FieldMatrix::new(m, n, zero);
                for i in 0..m {
                    for j in 0..n {
                        let sum: u64 = (0..k)
                            .map(|t| a.get(i, t).value() * b.get(t, j).value())
                            .sum();
                        expected.set(i, j, Fp::new(sum % P));
                    }
                }
                let (product, _observed) = observe_gemm(|| reference::gemm(routes, &a, &b));
                assert_eq!(product, expected, "Fp<{P}>, shape {m}×{k}×{n}");
                if n == 1 {
                    let x = FieldVec::from((0..k).map(|t| b.get(t, 0)).collect::<Vec<_>>());
                    let y = a.matvec(&x);
                    for i in 0..m {
                        assert_eq!(y[i], expected.get(i, 0), "Fp<{P}>, matvec {m}×{k}");
                    }
                }
                #[cfg(feature = "simd")]
                {
                    let route = reference::prime_gemm_route::<Fp<P>>(routes, m, k, n);
                    let expected_route = if P == 251 {
                        (route != PrimeGemmRoute::Deferred).then_some(route)
                    } else {
                        Some(if byte_lane {
                            PrimeGemmRoute::ByteLaneBaseline
                        } else {
                            PrimeGemmRoute::ScalarByte
                        })
                    };
                    assert_eq!(
                        _observed.prime_route(),
                        expected_route,
                        "Fp<{P}>, shape {m}×{k}×{n}"
                    );
                }
                if byte_lane {
                    let a_flat: Vec<_> = (0..m).flat_map(|i| a.row(i).iter().copied()).collect();
                    let b_t = b.transpose();
                    let b_t_flat: Vec<_> =
                        (0..n).flat_map(|j| b_t.row(j).iter().copied()).collect();
                    let mut canonical = vec![Fp::new(1); m * n];
                    assert!(try_canonical_byte_lane_gemm(
                        routes,
                        &a_flat,
                        &b_t_flat,
                        m,
                        k,
                        n,
                        &mut canonical
                    ));
                    for (i, row) in canonical.chunks_exact(n).enumerate() {
                        assert_eq!(product.row(i), row, "Fp<{P}>, shape {m}×{k}×{n}, row {i}");
                    }
                }
            }
        }
    }
}

#[test]
fn byte_lane_montgomery_product_matches_canonical_and_schoolbook() {
    prime_byte_lane_products::<7>();
    prime_byte_lane_products::<31>();
    prime_byte_lane_products::<3>(); // R mod 3 == 1
}

#[cfg(feature = "simd")]
fn gf251_rectangular_products() {
    use gf2_core::gfp::simd_ops::PrimeGemmRoute;

    let zero = Fp::<251>::zero();
    for (m, k, n) in [(1024, 1024, 8), (4, 64, 511), (4, 64, 512), (9, 65, 1025)] {
        let a = matrix(m, k, 0x251a, &zero, &coordinate::<251>);
        let b = matrix(k, n, 0x251b, &zero, &coordinate::<251>);
        let expected = prime_schoolbook(&a, &b);

        let (product, observed) = observe_gemm(|| gemm(&a, &b));
        assert_eq!(product, expected, "shape {m}×{k}×{n}");
        let route = reference::prime_gemm_route::<Fp<251>>(Routes::AUTOMATIC, m, k, n);
        assert_eq!(
            observed.prime_route(),
            (route != PrimeGemmRoute::Deferred).then_some(route),
            "shape {m}×{k}×{n}"
        );
    }
}

fn prime_product_plus_boundaries<const P: u64>() {
    let zero = Fp::<P>::zero();
    let beta = Fp::<P>::new(P - 1);
    let m = 5;
    for k in SHAPES {
        for n in SHAPES {
            let a = matrix(m, k, 1, &zero, &coordinate::<P>);
            let b = matrix(k, n, 2, &zero, &coordinate::<P>);
            let c = matrix(m, n, 3, &zero, &coordinate::<P>);
            let product = gemm(&a, &b);

            let fused = FieldMatrix::from(&a * &b + &c);
            let expected = FieldMatrix::from(&product + &c);
            assert_eq!(fused, expected, "Fp<{P}>, shape {m}×{k}×{n}");

            let mut scaled_fused = FieldMatrix::new(m, n, beta);
            (&a * &b + &c * beta).evaluate_into(&mut scaled_fused);
            let scaled_c = FieldMatrix::from(&c * beta);
            let expected_scaled = FieldMatrix::from(&product + &scaled_c);
            assert_eq!(scaled_fused, expected_scaled, "Fp<{P}>, shape {m}×{k}×{n}");
        }
    }
}

const fn chunk_boundary_depths(cap: usize) -> [usize; 3] {
    [cap, cap + 1, 3 * cap]
}

const REDUCED_BYTE_LANE_CHUNK: usize = 32;

fn byte_lane_inner_dimensions<const P: u64>() -> [usize; 3] {
    let cap = (u32::MAX as u64 / ((P - 1) * (P - 1))) as usize;
    chunk_boundary_depths(cap)
}

fn prime_gemm_long_boundaries<const P: u64>() {
    #[cfg(feature = "simd")]
    use gf2_core::gfp::simd_ops::PrimeGemmRoute;

    let minus_one = Fp::<P>::new(P - 1);
    let m = 4;
    for k in byte_lane_inner_dimensions::<P>() {
        let a = FieldMatrix::new(m, k, minus_one);
        for n in [1, 4] {
            let b = FieldMatrix::new(k, n, minus_one);
            let expected = FieldMatrix::new(m, n, Fp::new(k as u64 % P));
            let (product, _observed) = observe_gemm(|| gemm(&a, &b));
            assert_eq!(product, expected, "Fp<{P}>, shape {m}×{k}×{n}");
            #[cfg(feature = "simd")]
            {
                let route = reference::prime_gemm_route::<Fp<P>>(Routes::AUTOMATIC, m, k, n);
                assert_eq!(
                    _observed.prime_route(),
                    (route != PrimeGemmRoute::Deferred).then_some(route)
                );
            }
        }
    }
}

/// Non-skinny products whose dots straddle the GF(251) u32 accumulation
/// bound, 68719 · 250² < 2³² ≤ 68720 · 250², with every residue maximal.
fn prime_gemm_long_rectangles<const P: u64>() {
    #[cfg(feature = "simd")]
    use gf2_core::gfp::simd_ops::PrimeGemmRoute;

    let minus_one = Fp::<P>::new(P - 1);
    let (m, n) = (5, 65);
    for k in [68_719, 68_720] {
        let a = FieldMatrix::new(m, k, minus_one);
        let b = FieldMatrix::new(k, n, minus_one);
        let expected = FieldMatrix::new(m, n, Fp::new(k as u64 % P));
        let (product, _observed) = observe_gemm(|| gemm(&a, &b));
        assert_eq!(product, expected, "Fp<{P}>, shape {m}×{k}×{n}");
        #[cfg(feature = "simd")]
        {
            let route = reference::prime_gemm_route::<Fp<P>>(Routes::AUTOMATIC, m, k, n);
            assert_eq!(
                _observed.prime_route(),
                (route != PrimeGemmRoute::Deferred).then_some(route)
            );
        }
    }
}

fn prime_gemm_reduced_chunk_boundaries<const P: u64>() {
    let chunk = REDUCED_BYTE_LANE_CHUNK;
    let minus_one = Fp::<P>::new(P - 1);
    for k in chunk_boundary_depths(chunk) {
        let a = FieldMatrix::new(4, k, minus_one);
        for n in [1, 4] {
            let b = FieldMatrix::new(k, n, minus_one);
            let expected = prime_schoolbook(&a, &b);
            assert_eq!(gemm(&a, &b), expected, "Fp<{P}>, shape 4×{k}×{n}");

            #[cfg(feature = "simd")]
            {
                let row_panel = gf2_kernels_simd::contract::require_detected(
                    "avx2",
                    gf2_kernels_simd::fp_small::detect_row_panel_with_chunk(),
                );
                let row = vec![(P - 1) as u8; k];
                let bt = vec![(P - 1) as u8; k * n];
                for i in 0..4 {
                    let mut out = [P as u8; 4];
                    row_panel(&row, &bt, k, n, P as u8, chunk, &mut out[..n]);
                    for (j, &value) in out[..n].iter().enumerate() {
                        assert_eq!(
                            u64::from(value),
                            expected.get(i, j).value(),
                            "Fp<{P}>, k={k}, n={n}, i={i}, j={j}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn byte_lane_prime_gemm_reduced_chunk_boundaries() {
    prime_gemm_reduced_chunk_boundaries::<3>();
    prime_gemm_reduced_chunk_boundaries::<5>();
    prime_gemm_reduced_chunk_boundaries::<7>();
    prime_gemm_reduced_chunk_boundaries::<17>();
    prime_gemm_reduced_chunk_boundaries::<241>();
}

#[test]
fn byte_lane_prime_gemm_long_inner_dimensions() {
    prime_gemm_long_boundaries::<241>();
    prime_gemm_long_rectangles::<241>();
}

#[test]
fn byte_lane_row_finish_at_accumulator_bound_and_fringes() {
    use gf2_kernels_simd::fp_small::{gemm_row_panel_scalar, SmallPrimeGemmRowPanelFn};

    const P: u8 = 251;
    let cap = byte_lane_inner_dimensions::<251>()[0];
    for k in [0, 1, 63, 64, 65, usize::from(P - 1), cap, cap + 1] {
        let a = vec![P - 1; k];
        for n in [3, 4, 5, 6, 7] {
            let mut bt = vec![P - 1; n * k];
            // Distinct near-maximal dots expose output permutations. At k=cap+1
            // the first dot exceeds u32::MAX before the chunk residues merge.
            if k != 0 {
                for j in 0..n {
                    bt[(j + 1) * k - 1] -= j as u8;
                }
            }
            let check = |kernel: SmallPrimeGemmRowPanelFn| {
                let mut out = vec![P; n];
                kernel(&a, &bt, k, n, P, &mut out);
                for (j, byte) in out.into_iter().enumerate() {
                    // Every product is 1 mod p except the final one, 1+j.
                    let expected = if k == 0 { 0 } else { (k + j) % usize::from(P) };
                    assert_eq!(usize::from(byte), expected, "k={k} n={n} j={j}");
                }
            };
            check(gemm_row_panel_scalar);
            #[cfg(feature = "simd")]
            check(
                gf2_kernels_simd::contract::require_detected(
                    "avx2",
                    gf2_kernels_simd::fp_small::detect(),
                )
                .gemm_row_panel_fn,
            );
        }
    }
}

#[cfg(feature = "simd")]
fn prime_gemm_storage_long_boundaries<const P: u64>() {
    let fns =
        gf2_kernels_simd::contract::require_detected("avx2", gf2_kernels_simd::fp_small::detect());
    let depths = byte_lane_inner_dimensions::<P>();
    // The packed left storage residue and canonical right residue coincide.
    // Share their buffer to keep the longest GF(7) case in the fast tier.
    let operands = vec![(P - 1) as u8; 4 * depths[2]];
    for k in depths {
        let expected = (k as u64 * (P - 1).pow(2) % P) as u8;
        for n in [1, 4] {
            let mut out = [P as u8; 4];
            (fns.gemm_row_panel_fn)(
                &operands[..k],
                &operands[..n * k],
                k,
                n,
                P as u8,
                &mut out[..n],
            );
            assert_eq!(out[..n], [expected; 4][..n], "Fp<{P}>, shape 1×{k}×{n}");
        }
    }
}

#[cfg(feature = "simd")]
#[test]
fn byte_lane_montgomery_gemm_long_inner_dimensions() {
    prime_gemm_storage_long_boundaries::<7>();
    prime_gemm_storage_long_boundaries::<17>(); // 2^64 mod 17 == 1
    prime_gemm_storage_long_boundaries::<31>();
    prime_gemm_storage_long_boundaries::<251>();
}

#[cfg(feature = "simd")]
fn prime_gemm_storage_reduced_chunk<const P: u64>() {
    use gf2_core::gfp::simd_ops::montgomery_byte_lane_gemm_with;

    let row_panel = gf2_kernels_simd::contract::require_detected(
        "avx2",
        gf2_kernels_simd::fp_small::detect_row_panel_with_chunk(),
    );
    let cap = REDUCED_BYTE_LANE_CHUNK;
    let k = chunk_boundary_depths(cap)[2];
    let radix = ((1u128 << 64) % u128::from(P)) as u64;
    let left = (1..P).find(|a| a * radix % P == P - 1).unwrap();
    let expected = Fp::<P>::new(k as u64 * left * (P - 1) % P);
    let a = vec![Fp::new(left); k];
    let b_t = vec![Fp::new(P - 1); 4 * k];
    let mut out = [Fp::zero(); 4];
    montgomery_byte_lane_gemm_with::<P, 4>(
        Routes::AUTOMATIC,
        &a,
        &b_t,
        1,
        k,
        4,
        &mut out,
        |a, b_t, k, n, p, out| {
            assert!(a.iter().all(|&byte| byte == p - 1), "Fp<{P}> left storage");
            assert!(
                b_t.iter().all(|&byte| byte == p - 1),
                "Fp<{P}> right residue"
            );
            row_panel(a, b_t, k, n, p, cap, out);
        },
    );
    assert_eq!(out, [expected; 4], "Fp<{P}>, shape 1×{k}×4");
}

#[cfg(feature = "simd")]
#[test]
fn byte_lane_montgomery_gemm_reduced_chunk_boundaries() {
    prime_gemm_storage_reduced_chunk::<7>();
    prime_gemm_storage_reduced_chunk::<17>();
    prime_gemm_storage_reduced_chunk::<31>();
    prime_gemm_storage_reduced_chunk::<251>();
}

fn byte_row_panel_gemm<const GROUP: usize>(
    routes: Routes,
    block_cols: usize,
    kernel: gf2_kernels_simd::fp_small::SmallPrimeGemmRowPanelFn,
) {
    use gf2_core::gfp::simd_ops::montgomery_byte_lane_gemm_with;
    use std::cell::Cell;

    let zero = Fp::<7>::zero();
    let squares = SHAPES.map(|order| (order, order, order));
    for (m, k, n) in squares
        .into_iter()
        .chain([(2, 0, 9), (3, 17, 0), (0, 17, 9)])
    {
        let a = matrix(m, k, 11, &zero, &coordinate::<7>);
        let b = matrix(k, n, 29, &zero, &coordinate::<7>);
        let expected = prime_schoolbook(&a, &b);
        let left: Vec<_> = (0..m).flat_map(|i| a.row(i).iter().copied()).collect();
        let b_t = b.transpose();
        let right: Vec<_> = (0..n).flat_map(|j| b_t.row(j).iter().copied()).collect();
        let mut out = vec![Fp::new(1); m * n];
        let calls = Cell::new(0);
        let first_panel = Cell::new(None);
        montgomery_byte_lane_gemm_with::<7, GROUP>(
            routes,
            &left,
            &right,
            m,
            k,
            n,
            &mut out,
            |left, right, k, width, p, out| {
                let j = calls.get() / m * block_cols;
                assert!(j < n, "unexpected panel at column {j}");
                assert_eq!(
                    width,
                    block_cols.min(n - j),
                    "shape {m}×{k}×{n}, column {j}"
                );
                let first = first_panel.get().unwrap_or(right.as_ptr());
                first_panel.set(Some(first));
                assert_eq!(right.as_ptr(), first.wrapping_add(j * k));
                kernel(left, right, k, width, p, out);
                calls.set(calls.get() + 1);
            },
        );
        assert_eq!(calls.get(), m * n.div_ceil(block_cols));
        for i in 0..m {
            assert_eq!(&out[i * n..(i + 1) * n], expected.row(i));
        }
        assert_eq!(
            reference::gemm(routes, &a, &b),
            expected,
            "shape {m}×{k}×{n}"
        );
    }
}

fn check_byte_row_panel_gemm_override(cols: usize, avx2_cols: usize) {
    let routes = Routes::AUTOMATIC.with_byte_panels(exact(cols));
    byte_row_panel_gemm::<1>(
        routes,
        cols,
        gf2_kernels_simd::fp_small::gemm_row_panel_scalar,
    );
    if cfg!(feature = "simd") {
        let fns = gf2_kernels_simd::contract::require_detected(
            "avx2",
            gf2_kernels_simd::fp_small::detect(),
        );
        byte_row_panel_gemm::<4>(routes, avx2_cols, fns.gemm_row_panel_fn);
    }
}

fn gf251_gemm_ones_by_minus_ones() {
    #[cfg(feature = "simd")]
    use gf2_core::gfp::simd_ops::PrimeGemmRoute;

    let k = 262_144;
    let a = FieldMatrix::new(1, k, Fp::<251>::new(1));
    let b = FieldMatrix::new(k, 1, Fp::new(250));
    let expected = FieldMatrix::new(1, 1, Fp::new(151));
    let (product, _observed) = observe_gemm(|| gemm(&a, &b));
    assert_eq!(product, expected);
    #[cfg(feature = "simd")]
    {
        let route = reference::prime_gemm_route::<Fp<251>>(Routes::AUTOMATIC, 1, k, 1);
        assert_eq!(
            _observed.prime_route(),
            (route != PrimeGemmRoute::Deferred).then_some(route)
        );
    }
}

fn gf251_forced_skinny_products() {
    type F = Fp<251>;
    let routes = Routes::AUTOMATIC.with_skinny_output(SkinnyOutput::Force {
        tile_cols: Extent::Automatic,
        slab_bytes: Extent::Automatic,
    });
    prime_byte_lane_products_under::<251>(routes);

    // Maximize both packed residues, including the Montgomery left word.
    let radix = ((1u128 << 64) % 251) as u64;
    let left = F::new((1..251).find(|a| a * radix % 251 == 250).unwrap());
    let right = F::new(250);
    let [_, k, _] = byte_lane_inner_dimensions::<251>();
    // Sweep every column tail at odd depth, then cross the reduction bound
    // at representative widths with the same maximal products.
    for depth in [65, k] {
        let a = FieldMatrix::new(5, depth, left);
        for n in (1..=65).filter(|n| depth == 65 || BYTE_PRODUCT_WIDTHS.contains(n)) {
            let b = FieldMatrix::new(depth, n, right);
            let expected = FieldMatrix::new(a.rows(), n, left * right * F::new(depth as u64));
            let (product, _observed) = observe_gemm(|| reference::gemm(routes, &a, &b));
            assert_eq!(product, expected, "shape 5×{depth}×{n}");
            #[cfg(feature = "simd")]
            {
                use gf2_core::gfp::simd_ops::PrimeGemmRoute;
                gf2_kernels_simd::contract::require_detected(
                    "avx2",
                    gf2_kernels_simd::fp_small_panel::detect(),
                );
                assert_eq!(_observed.prime_route(), Some(PrimeGemmRoute::U8Panel));
            }
        }
    }

    let (m, k, n) = (5, 65, 33);
    let a = matrix(m, k, 11, &F::zero(), &coordinate::<251>);
    let b = matrix(k, n, 29, &F::zero(), &coordinate::<251>);
    let expected = prime_schoolbook(&a, &b);
    let mut out = vec![F::one(); m * n];
    let left: Vec<_> = (0..m).flat_map(|i| a.row(i)).copied().collect();
    let transpose = b.transpose();
    let bt: Vec<_> = (0..n).flat_map(|j| transpose.row(j)).copied().collect();
    let mut part = Default::default();
    for lend in [false, true] {
        out.fill(F::one());
        assert!(F::try_simd_gemm_classical(
            routes,
            &left,
            &bt,
            m,
            k,
            n,
            &mut out,
            lend.then_some(&mut part)
        ));
        for (i, row) in out.chunks_exact(n).enumerate() {
            assert_eq!(row, expected.row(i));
        }
    }
}

fn gf251_product_conformance() {
    prime_gemm_boundaries::<251>();
    prime_byte_lane_products::<251>();
    prime_product_plus_boundaries::<251>();
    prime_gemm_reduced_chunk_boundaries::<251>();
    prime_gemm_long_boundaries::<251>();
    prime_gemm_long_rectangles::<251>();
    gf251_gemm_ones_by_minus_ones();
    #[cfg(feature = "simd")]
    gf251_rectangular_products();
}

fn small_prime_matvec_boundaries<const P: u64>(depths: [usize; 3]) {
    let minus_one = Fp::<P>::new(P - 1);
    for k in depths {
        let x = FieldVec::from(vec![minus_one; k]);
        for m in [1, 4] {
            let a = FieldMatrix::new(m, k, minus_one);
            let expected = [Fp::new(k as u64 % P); 4];
            assert_eq!(a.matvec(&x).as_slice(), &expected[..m], "shape {m}×{k}");
            let rows = vec![minus_one; m * k];
            // A build without `simd` packs nothing.
            if cfg!(feature = "simd") {
                let packed = gf2_kernels_simd::contract::require_detected(
                    "avx2",
                    Fp::<P>::try_prepack_matvec(&rows, m, k),
                );
                let mut out = [Fp::zero(); 4];
                packed.matvec(x.as_slice(), &mut out[..m]);
                assert_eq!(out[..m], expected[..m], "packed shape {m}×{k}");
            }
            #[cfg(feature = "simd")]
            {
                let row_panel = gf2_kernels_simd::contract::require_detected(
                    "avx2",
                    gf2_kernels_simd::fp_small::detect_row_panel_with_chunk(),
                );
                let x_bytes = vec![(P - 1) as u8; k];
                let packed_rows = vec![(P - 1) as u8; m * k];
                let mut out = [0; 4];
                row_panel(
                    &x_bytes,
                    &packed_rows,
                    k,
                    m,
                    P as u8,
                    depths[0],
                    &mut out[..m],
                );
                assert_eq!(
                    out[..m],
                    [(k as u64 % P) as u8; 4][..m],
                    "Fp<{P}>, shape {m}×{k}"
                );
            }
        }
    }
}

#[test]
fn small_prime_matvec_long_inner_dimensions() {
    small_prime_matvec_boundaries::<241>(byte_lane_inner_dimensions::<241>());
    small_prime_matvec_boundaries::<251>(byte_lane_inner_dimensions::<251>());
}

#[test]
fn small_prime_matvec_reduced_chunk_boundaries() {
    let depths = chunk_boundary_depths(REDUCED_BYTE_LANE_CHUNK);
    small_prime_matvec_boundaries::<3>(depths);
    small_prime_matvec_boundaries::<5>(depths);
    small_prime_matvec_boundaries::<7>(depths);
    small_prime_matvec_boundaries::<17>(depths);
    small_prime_matvec_boundaries::<241>(depths);
    small_prime_matvec_boundaries::<251>(depths);
}

#[cfg(feature = "simd")]
#[test]
fn u16_panel_gemm_matches_schoolbook_across_u64_chunks() {
    let panel = gf2_kernels_simd::contract::require_detected(
        "avx2",
        gf2_kernels_simd::fp_medium::detect_gemm_panel_with_chunk(),
    );
    let cap = 32;
    let m = 3;
    let mut pack = Vec::new();
    for p in [257u16, 65_521] {
        for k in [0, 1, cap, cap + 1, 63, 64, 65, 3 * cap] {
            for n in SHAPES {
                let a = vec![p - 1; m * k];
                let mut bt = vec![p - 1; n * k];
                for j in (1..n).step_by(2) {
                    for t in (0..k).step_by(5) {
                        bt[j * k + t] = j as u16;
                    }
                }
                let mut out = vec![p; m * n];
                panel(&a, &bt, m, k, n, p, cap, &mut out, &mut pack);
                for (i, row) in out.chunks(n.max(1)).enumerate() {
                    for (j, &got) in row.iter().enumerate() {
                        let total: u128 = (0..k)
                            .map(|t| u128::from(a[i * k + t]) * u128::from(bt[j * k + t]))
                            .sum();
                        assert_eq!(
                            got,
                            (total % u128::from(p)) as u16,
                            "p={p}, k={k}, n={n}, i={i}, j={j}"
                        );
                    }
                }
            }
        }
    }
}

#[cfg(feature = "simd")]
fn medium_prime_dot_and_matvec_chunk_boundaries<const P: u64>() {
    let dot = gf2_kernels_simd::contract::require_detected(
        "avx2",
        gf2_kernels_simd::fp_medium::detect_batch_dot_with_chunk(),
    );
    let cap = 32;
    let radix = Fp::<P>::new(((1u128 << 64) % u128::from(P)) as u64);
    let inverse_radix = radix.inv().unwrap();
    // Choose a field element with the largest possible packed residue.
    let value = Fp::<P>::new(P - 1) * inverse_radix;
    for k in [0, 1, cap, cap + 1, 63, 64, 65, 3 * cap] {
        let packed_row = vec![(P - 1) as u16; k];
        let raw_total: u128 = packed_row.iter().map(|&x| u128::from(x).pow(2)).sum();
        let raw_dot = dot(&packed_row, &packed_row, P as u16, cap);
        assert_eq!(
            u128::from(raw_dot),
            raw_total % u128::from(P),
            "P={P}, k={k}"
        );

        let m = 3;
        let rows = vec![value; m * k];
        let x = vec![value; k];
        let packed = Fp::<P>::try_prepack_matvec(&rows, m, k).unwrap();
        let mut out = [Fp::zero(); 3];
        packed.matvec(&x, &mut out);
        let total: u128 = x.iter().map(|x| u128::from(x.value()).pow(2)).sum();
        let expected = Fp::new((total % u128::from(P)) as u64);
        assert_eq!(out, [expected; 3], "P={P}, k={k}");
    }
}

#[cfg(feature = "simd")]
#[test]
fn medium_prime_dot_and_prepacked_matvec_match_schoolbook_across_u64_chunks() {
    medium_prime_dot_and_matvec_chunk_boundaries::<257>();
    medium_prime_dot_and_matvec_chunk_boundaries::<65_521>();
}

/// Word primes reduce their f64 lanes after a depth set by `h = (p - 1) / 2`,
/// for `A · x` and for the fused `A · x`, `Aᵀ · w` product:
/// every seven steps of eight columns at `2^26 - 5` (one plane of `x`), 255
/// steps of four at `2^31 - 1` and 127 at `2^32 - 5` (two digit planes), past
/// every order here at `2^16 + 1`. Packed storage `(p + 1) / 2` and canonical
/// `x` coordinate `(p + 1) / 2` both centre to `-h`. `montgomery` names the
/// storage form, which sets the entry whose storage is `(p + 1) / 2`.
#[cfg(feature = "simd")]
fn word_prime_prepacked_matvec_depth_boundaries<const P: u64>(montgomery: bool) {
    let radix = Fp::<P>::new(((1u128 << 64) % u128::from(P)) as u64);
    let centred_minimum = Fp::<P>::new(P.div_ceil(2));
    let entry = if montgomery {
        centred_minimum * radix.inv().unwrap()
    } else {
        centred_minimum
    };
    let term = u128::from(entry.value()) * u128::from(centred_minimum.value());
    let times = |count: usize| Fp::<P>::new((term * count as u128 % u128::from(P)) as u64);
    // Wide shapes cross the column depths of `A · x`; tall shapes cross the
    // row depths of the fused `Aᵀ · w` (7, 255 and 127 rows at the primes
    // above).
    let wide = [
        0, 1, 55, 56, 57, 63, 64, 65, 112, 113, 508, 509, 1020, 1021, 4097,
    ]
    .into_iter()
    .flat_map(|k| [1, 4, 5].map(|m| (m, k)));
    let tall = [7, 8, 9, 127, 128, 129, 255, 256, 257]
        .into_iter()
        .flat_map(|m| [1, 65].map(|k| (m, k)));
    for (m, k) in wide.chain(tall) {
        let rows = vec![entry; m * k];
        let packed = gf2_kernels_simd::contract::require_detected(
            "avx2+fma",
            Fp::<P>::try_prepack_matvec(&rows, m, k),
        );
        let (x, w) = (vec![centred_minimum; k], vec![centred_minimum; m]);
        let mut out = vec![Fp::zero(); m];
        packed.matvec(&x, &mut out);
        assert_eq!(out, vec![times(k); m], "P={P}, m={m}, k={k}");
        out.fill(Fp::zero());
        let out_t = packed
            .matvec_and_transposed(&x, &w, &mut out)
            .expect("fused route");
        assert_eq!(out, vec![times(k); m], "fused P={P}, m={m}, k={k}");
        assert_eq!(
            out_t,
            vec![times(m); k],
            "fused transposed P={P}, m={m}, k={k}"
        );
    }
}

#[cfg(feature = "simd")]
#[test]
fn word_prime_prepacked_matvec_matches_schoolbook_across_reduction_depths() {
    word_prime_prepacked_matvec_depth_boundaries::<65_537>(true);
    word_prime_prepacked_matvec_depth_boundaries::<1_000_003>(true);
    word_prime_prepacked_matvec_depth_boundaries::<67_108_859>(true);
    word_prime_prepacked_matvec_depth_boundaries::<2_147_483_647>(false);
    word_prime_prepacked_matvec_depth_boundaries::<4_294_967_291>(true);
}

struct Fp251NegOne;
impl ExtConfig for Fp251NegOne {
    type BaseField = Fp<251>;
    const NON_RESIDUE: Fp<251> = Fp::new(250);
}

#[test]
fn extension_panels_cross_the_byte_lane_bound() {
    type F = QuadraticExt<Fp251NegOne>;
    let k = byte_lane_inner_dimensions::<251>()[2];
    let value = F::new(Fp::new(250), Fp::new(250));
    // (−1 − t)² = 2t for t² = −1.
    let a = FieldMatrix::new(1, k, value);
    for n in [1, 4] {
        let b = FieldMatrix::new(k, n, value);
        let expected = FieldMatrix::new(1, n, F::new(Fp::zero(), Fp::new(2 * k as u64 % 251)));
        for threshold in [
            PanelThreshold::Karatsuba,
            PanelThreshold::EvaluationInterpolation,
        ] {
            assert_eq!(
                gemm_with_panel_threshold(&a, &b, threshold),
                expected,
                "{threshold:?}, n={n}"
            );
        }
    }
}

#[cfg(feature = "simd")]
#[test]
fn f64_cascade_crosses_maximum_chunk_cap() {
    use gf2_kernels_simd::fp_medium_f64::{detect, K_CHUNK_CAP_MAX};

    let fns = gf2_kernels_simd::contract::require_detected("avx2+fma", detect());
    let p = 65_521;
    let k = K_CHUNK_CAP_MAX + 1;
    let input = vec![f64::from(p - 1); k];
    let mut out = [0];
    (fns.batch_gemm_fn)(&input, &input, 1, k, 1, p, K_CHUNK_CAP_MAX, &mut out);
    assert_eq!(usize::from(out[0]), k % usize::from(p));
}

#[cfg(feature = "parallel")]
#[test]
fn mersenne31_gemm_fringes_in_each_pool() {
    check_m31_rows();
}

#[cfg(feature = "parallel")]
mod m31_rows {
    use super::*;

    fn check_schedule(routes: Routes, minimum: usize, requested_grain: Option<usize>) {
        let zero = ConstQuotient::<2, M31Sq>::zero();
        let other = ConstQuotient::<2, P62Sq>::zero();
        let accelerated = cfg!(all(feature = "simd", not(verify_lean)))
            && gf2_kernels_simd::mersenne::detect().is_some();
        let depth = (tuning::host_caches().l2 / size_of::<u32>()).max(1);
        let tile = gf2_kernels_simd::mersenne::M31_GEMM_ROWS;
        for workers in [1, 2, 3, 4, 5, 6, 7] {
            rayon::ThreadPoolBuilder::new()
                .num_threads(workers)
                .build()
                .unwrap()
                .install(|| {
                    let admitted = workers.min(3) >= minimum.max(2);
                    let rows = workers * tile;
                    let uneven = minimum <= 2 && accelerated && matches!(workers, 2 | 4 | 5);
                    let products = |route| {
                        matches!(
                            route,
                            PanelRoute::Panels {
                                concurrent: true,
                                ..
                            }
                        )
                    };
                    let route = |m| {
                        reference::panel_route(
                            routes,
                            &zero,
                            m,
                            depth,
                            1,
                            PanelThreshold::Karatsuba,
                        )
                    };
                    for m in [rows - 1, rows] {
                        // Each dot row reaches the L2 work floor. The automatic
                        // grain budgets only complete microtiles.
                        let fills_pool =
                            requested_grain.map_or(m == rows, |grain| m.div_ceil(grain) == workers);
                        assert_eq!(
                            products(route(m)),
                            admitted && !(uneven && fills_pool),
                            "workers={workers}, rows={m}, requested grain={requested_grain:?}"
                        );
                    }
                    assert_eq!(
                        products(reference::panel_route(
                            routes,
                            &other,
                            rows,
                            depth,
                            1,
                            PanelThreshold::Karatsuba
                        )),
                        admitted
                    );
                });
        }
    }

    #[test]
    fn mersenne31_default_product_schedule() {
        check_schedule(Routes::AUTOMATIC, 2, None);

        let zero = ConstQuotient::<2, M31Sq>::zero();
        let element = const_quotient(coordinate::<M31>);
        let (m, k, n) = (16, 64, 513);
        let a = matrix(m, k, 31, &zero, &element);
        let b = matrix(k, n, 33, &zero, &element);
        let expected = gemm_with_panel_threshold(&a, &b, PanelThreshold::Generic);
        for workers in [2, 3, 4, 5] {
            rayon::ThreadPoolBuilder::new()
                .num_threads(workers)
                .build()
                .unwrap()
                .install(|| {
                    let threshold = PanelThreshold::Karatsuba;
                    let route = panel_route(&zero, m, k, n, threshold);
                    reset_panel_observation();
                    assert_eq!(gemm_with_panel_threshold(&a, &b, threshold), expected);
                    assert_eq!(last_panel_observation(), Some(route));
                });
        }
    }

    #[cfg(feature = "tuning-profile")]
    mod committed {
        use super::*;
        use gf2_core::tuning::{CoreTuningCodec, ProfileRegistryBuilder};

        support::fresh_tuning_test!(mersenne31_committed_product_schedule, {
            let registry = ProfileRegistryBuilder::new()
                .register::<CoreTuning, CoreTuningCodec>()
                .unwrap()
                .build()
                .unwrap();
            let profile = registry
                .from_json(include_str!("../data/tuning-profiles/conservative.json"))
                .unwrap();
            tuning::install(profile).unwrap();
            check_schedule(Routes::AUTOMATIC, 2, None);
        });
    }

    fn with_minimum(minimum: usize) {
        let routes = Routes::AUTOMATIC.with_panel_schedule(
            reference::PanelSchedule::AUTOMATIC.with_min_products(exact(minimum)),
        );
        check_schedule(routes, minimum, None);
    }

    support::fresh_tuning_test!(
        mersenne31_one_minimum,
        {
            with_minimum(1);
        },
        mersenne31_three_minimum,
        {
            with_minimum(3);
        },
        mersenne31_four_minimum,
        {
            with_minimum(4);
        },
        mersenne31_forced_rows_in_each_pool,
        {
            gf2_core::field::matrix::force_gemm_task_rows(std::num::NonZeroUsize::new(3));
            check_schedule(Routes::AUTOMATIC, 2, Some(3));
            check_m31_rows();
        }
    );
}

#[cfg(feature = "parallel")]
fn check_m31_rows() {
    type F = Fp<M31>;
    let panic = catch_unwind(|| {
        F::with_gemm_scratch(|part| {
            assert!(part.is_some());
            std::panic::resume_unwind(Box::new(()));
        });
    });
    assert!(panic.unwrap_err().is::<()>());
    F::with_gemm_scratch(|part| assert!(part.is_some()));
    let cases = [
        (16, 16, 16),
        (65, 65, 1),
        (65, 65, 8),
        (65, 65, 513),
        (17, 513, 513),
    ]
    .map(|(m, k, n)| {
        let a = matrix(m, k, 21, &F::zero(), &coordinate::<M31>);
        let b = matrix(k, n, 23, &F::zero(), &coordinate::<M31>);
        let expected = prime_schoolbook(&a, &b);
        (a, b, expected)
    });
    let zero = ConstQuotient::<2, M31Sq>::zero();
    let element = const_quotient(coordinate::<M31>);
    let a = matrix(65, 65, 31, &zero, &element);
    let b = matrix(65, 65, 33, &zero, &element);
    let expected = gemm_with_panel_threshold(&a, &b, PanelThreshold::Generic);
    panel_products::each_pool(|| {
        gemm_hooks::check(cases.clone(), &F::one());
        F::with_gemm_scratch(|part| {
            assert!(part.is_some());
            F::with_gemm_scratch(|nested| assert!(nested.is_none()));
            assert_eq!(
                gemm_with_panel_threshold(&a, &b, PanelThreshold::Karatsuba),
                expected
            );
        });
    });
}

/// The staged small-prime base-product batch: concurrent packing, then the
/// concatenated output rows of all products split across the caller's pool.
#[cfg(feature = "parallel")]
mod small_prime_rows {
    use super::*;
    use gf2_core::compute::field::run_in_dedicated_parallel_pool;
    use gf2_core::field::matrix::force_gemm_task_rows;
    use gf2_core::field::panel_gemm::{
        parallel_base_products, with_prime_gemm_scratch_borrowed, PanelProduct,
    };
    use gf2_core::reference::BytePrimeBatch;
    use std::borrow::Cow;
    use std::num::NonZeroUsize;

    type Shape = (usize, usize, usize);

    const WORKERS: [usize; 6] = [1, 2, 3, 4, 5, 7];

    /// The storage a batch receives beside its factors.
    #[derive(Clone, Copy, PartialEq)]
    enum Storage {
        Fresh,
        /// Owned factors, whose storage the batch may take for results.
        Factors,
        /// Idle planes for results and transposes.
        Offered,
    }

    /// The row tasks a batch over `shapes` runs in a pool of `workers`
    /// under the forced `grain`, or `None` when it keeps one task per
    /// product: an empty extent, unequal inner or output widths, a route
    /// other than the byte lanes, one worker, or no additional parallelism
    /// from a default split.
    fn expected_tasks<const P: u64>(
        shapes: &[Shape],
        workers: usize,
        grain: Option<usize>,
        route: BytePrimeBatch,
    ) -> Option<usize> {
        #[cfg(feature = "simd")]
        {
            use gf2_core::gfp::simd_ops::PrimeGemmRoute;
            let &(_, k, n) = shapes.first()?;
            let byte = |&(m, k, n): &Shape| {
                matches!(
                    reference::prime_gemm_route::<Fp<P>>(Routes::AUTOMATIC, m, k, n),
                    PrimeGemmRoute::ByteLaneBaseline | PrimeGemmRoute::ScalarByte
                )
            };
            if route == BytePrimeBatch::Products
                || workers < 2
                || shapes.iter().any(|s| s.1 != k || s.2 != n || !byte(s))
            {
                return None;
            }
            let rows: usize = shapes.iter().map(|s| s.0).sum();
            let grain = match grain {
                Some(grain) => grain,
                None if route == BytePrimeBatch::SplitRows => rows.div_ceil(workers),
                None => {
                    // A partial wave and room for at least one extra L2-sized piece.
                    let floor = tuning::host_caches().l2.div_ceil(k * n);
                    if shapes.len().is_multiple_of(workers) || rows < (shapes.len() + 1) * floor {
                        return None;
                    }
                    rows.div_ceil(workers.min(rows / floor))
                }
            };
            (grain < rows).then(|| rows.div_ceil(grain))
        }
        #[cfg(not(feature = "simd"))]
        {
            let _ = (shapes, workers, grain, route);
            None
        }
    }

    fn operands<const P: u64>(shapes: &[Shape]) -> Vec<(FieldMatrix<Fp<P>>, FieldMatrix<Fp<P>>)> {
        shapes
            .iter()
            .zip(0u64..)
            .map(|(&(m, k, n), salt)| {
                (
                    matrix(m, k, 41 + salt, &Fp::zero(), &coordinate::<P>),
                    matrix(k, n, 53 + salt, &Fp::zero(), &coordinate::<P>),
                )
            })
            .collect()
    }

    /// Runs the batch hook of `Fp<P>` over `shapes` in each pool width and
    /// compares every product with the one-worker batch and, for small
    /// shapes, the schoolbook. Counts automatic row splits.
    fn check_batches<const P: u64>(
        routes: Routes,
        shapes_list: &[Vec<Shape>],
        grain: Option<usize>,
    ) -> usize {
        let batch = Fp::<P>::CONCURRENT_PANEL_PRODUCTS.expect("prime batch hook");
        let mut staged = 0;
        for shapes in shapes_list {
            let operands = operands::<P>(shapes);
            let cells = shapes.iter().map(|s| s.0 * s.2).max().unwrap();
            let large = operands
                .iter()
                .flat_map(|(a, b)| [a, b])
                .filter(|x| x.rows() * x.cols() >= cells)
                .count();
            let pairs = |storage: Storage| -> Vec<_> {
                let mut pairs: Vec<_> = operands
                    .iter()
                    .map(|(a, b)| PanelProduct::new(a, b))
                    .collect();
                for (i, product) in pairs.iter_mut().enumerate() {
                    let (m, n) = (product.left.rows(), product.right.cols());
                    match storage {
                        Storage::Fresh => {}
                        Storage::Factors => {
                            product.left = Cow::Owned(product.left.clone().into_owned());
                            product.right = Cow::Owned(product.right.clone().into_owned());
                        }
                        // Stale cells in larger, smaller and missing planes.
                        Storage::Offered => {
                            let stale = |m, n| FieldMatrix::new(m, n, Fp::new(1));
                            product.out =
                                [Some(stale(m + 1, n + 1)), Some(stale(1, 1)), None][i % 3].take();
                            product.transpose = Some(stale(n, 1));
                        }
                    }
                }
                pairs
            };
            let expected = run_in_dedicated_parallel_pool(NonZeroUsize::new(1), || {
                batch(routes, &mut pairs(Storage::Fresh), false, None)
            });
            for ((a, b), product) in operands.iter().zip(&expected) {
                if a.rows() * a.cols() * b.cols() <= 65 * 65 * 65 {
                    assert_eq!(product, &prime_schoolbook(a, b), "{shapes:?}");
                }
            }
            for workers in WORKERS {
                staged += run_in_dedicated_parallel_pool(NonZeroUsize::new(workers), || {
                    let mut automatic = 0;
                    for route in [
                        BytePrimeBatch::Automatic,
                        BytePrimeBatch::Products,
                        BytePrimeBatch::SplitRows,
                    ] {
                        let routes = routes.with_byte_prime_batch(route);
                        let tasks = expected_tasks::<P>(shapes, workers, grain, route);
                        if route == BytePrimeBatch::Automatic {
                            automatic = usize::from(tasks.is_some());
                        }
                        for (record, storage) in [
                            (true, Storage::Fresh),
                            (false, Storage::Fresh),
                            (true, Storage::Factors),
                            (true, Storage::Offered),
                        ] {
                            let mut pairs = pairs(storage);
                            let (products, _observed) =
                                observe_gemm(|| batch(routes, &mut pairs, record, None));
                            // Only owned factors of a row split give up their storage.
                            let spent = pairs
                                .iter()
                                .zip(&operands)
                                .flat_map(|(p, (a, b))| [(&p.left, a), (&p.right, b)])
                                .filter(|(after, before)| after.as_ref() != *before)
                                .inspect(|(after, _)| assert!(after.is_empty()))
                                .count();
                            let reused = if storage == Storage::Factors && tasks.is_some() {
                                large.min(shapes.len())
                            } else {
                                0
                            };
                            assert_eq!(spent, reused, "{shapes:?}, {workers} workers, {route:?}");
                            assert_eq!(
                                products, expected,
                                "{shapes:?}, {workers} workers, {route:?}"
                            );
                            #[cfg(feature = "simd")]
                            assert_eq!(
                                _observed.base_row_tasks(),
                                tasks.filter(|_| record),
                                "{shapes:?}, {workers} workers, {route:?}, recorded {record}"
                            );
                            #[cfg(feature = "simd")]
                            if let Some(tasks) = tasks.filter(|_| record) {
                                let rows: usize = shapes.iter().map(|s| s.0).sum();
                                let expected = grain.unwrap_or(rows.div_ceil(tasks));
                                assert_eq!(
                                    _observed.base_task_rows(),
                                    Some(expected),
                                    "{shapes:?}"
                                );
                            }
                        }
                    }
                    automatic
                });
            }
        }
        staged
    }

    fn forced_shapes() -> Vec<Vec<Shape>> {
        let mut list: Vec<Vec<Shape>> = SHAPES.map(|o| vec![(o, o, o); 3]).into();
        list.extend([
            vec![(65, 63, 1); 3],
            vec![(64, 65, 63); 3],
            vec![(65, 63, 65); 3],
            vec![(65, 0, 13); 3],
            vec![(0, 17, 9), (3, 17, 9), (5, 17, 9)],
            // Uneven products cut tasks at their boundaries.
            vec![(1, 63, 65), (64, 63, 65), (65, 63, 65)],
            vec![(17, 13, 13); 2],
            vec![(33, 64, 65)],
            // Differing widths keep one task per product.
            vec![(9, 8, 7), (9, 8, 6)],
        ]);
        list
    }

    fn check_forced(routes: Routes, grain: usize) {
        force_gemm_task_rows(NonZeroUsize::new(grain));
        // The byte primes: smallest, the quadratic fixture's and largest.
        for staged in [
            check_batches::<3>(routes, &forced_shapes(), Some(grain)),
            check_batches::<7>(routes, &forced_shapes(), Some(grain)),
            check_batches::<251>(routes, &forced_shapes(), Some(grain)),
        ] {
            assert_eq!(staged > 0, cfg!(feature = "simd"), "row splits");
        }
    }

    fn check_default_grain() {
        let l2 = tuning::host_caches().l2;
        let (k, n) = (64, 64);
        let floor = l2.div_ceil(k * n);
        let shapes = [
            vec![(floor, k, n); 3],
            vec![(floor - 1, k, n), (floor, k, n), (floor + 1, k, n)],
            vec![(floor / 2, k, n); 3],
            vec![(2 * floor / 3 + 1, k, n); 3],
            // One or more full waves, or a partial last wave, depending on pool width.
            vec![(2 * floor, k, n); 3],
            vec![(2 * floor, k, n); 6],
            vec![(2 * floor - 1, k, n)],
        ];
        let splits = check_batches::<7>(Routes::AUTOMATIC, &shapes, None);
        assert_eq!(splits > 0, cfg!(feature = "simd"));
    }

    /// Products over GF(7²) and a tower over it agree with the generic route
    /// in each pool, nested in a held prime scratch, borrowed fallback,
    /// concurrent callers and eliminations that lend their parts.
    fn check_nested_and_concurrent(grain: usize) {
        force_gemm_task_rows(NonZeroUsize::new(grain));
        let zero = Fq2Fp7NegOne::zero();
        let element = |s| Fq2Fp7NegOne::new(coordinate(s), coordinate(s + 1));
        let (m, k, n) = (65, 63, 65);
        let a = matrix(m, k, 31, &zero, &element);
        let b = matrix(k, n, 33, &zero, &element);
        let expected = gemm_with_panel_threshold(&a, &b, PanelThreshold::Generic);
        let quadratic = || gemm_with_panel_threshold(&a, &b, PanelThreshold::Karatsuba);

        let tower_zero = Fq6Small::zero();
        let tower = |s| {
            let c = |t| gf2_core::gfpn::QuadraticExt::new(coordinate::<7>(t), coordinate(t + 1));
            Fq6Small::new(c(s), c(s + 2), c(s + 4))
        };
        let x = matrix(33, 31, 61, &tower_zero, &tower);
        let y = matrix(31, 35, 67, &tower_zero, &tower);
        let tower_expected = gemm_with_panel_threshold(&x, &y, PanelThreshold::Generic);

        let square = matrix(65, 65, 71, &zero, &element);
        let eliminate = || (square.rank(), square.rref(), square.inv());
        let eliminated = run_in_dedicated_parallel_pool(NonZeroUsize::new(1), eliminate);

        for workers in WORKERS {
            run_in_dedicated_parallel_pool(NonZeroUsize::new(workers), || {
                let route = panel_route(&zero, m, k, n, PanelThreshold::Karatsuba);
                let shapes = [(m, k, n); 3];
                let _tasks = match route {
                    PanelRoute::Panels {
                        concurrent: true, ..
                    } => expected_tasks::<7>(
                        &shapes,
                        workers,
                        Some(grain),
                        BytePrimeBatch::Automatic,
                    ),
                    _ => None,
                };
                let (product, _observed) = observe_gemm(quadratic);
                assert_eq!(product, expected, "{workers} workers");
                #[cfg(feature = "simd")]
                assert_eq!(_observed.base_row_tasks(), _tasks, "{workers} workers");
                for schedule in [BytePrimeBatch::Products, BytePrimeBatch::SplitRows] {
                    let routes = Routes::AUTOMATIC.with_byte_prime_batch(schedule);
                    let (product, _observed) = observe_gemm(|| reference::gemm(routes, &a, &b));
                    assert_eq!(product, expected, "{schedule:?}, {workers} workers");
                    #[cfg(feature = "simd")]
                    if let PanelRoute::Panels {
                        concurrent: true, ..
                    } =
                        reference::panel_route(routes, &zero, m, k, n, PanelThreshold::Structural)
                    {
                        let tasks = expected_tasks::<7>(&shapes, workers, Some(grain), schedule);
                        assert_eq!(_observed.base_row_tasks(), tasks, "{schedule:?}");
                    }
                }
                assert_eq!(
                    with_prime_gemm_scratch_borrowed(quadratic),
                    expected,
                    "borrowed fallback, {workers} workers"
                );
                Fp::<7>::with_gemm_scratch(|part| {
                    assert!(part.is_some());
                    let (left, right) = rayon::join(quadratic, quadratic);
                    assert_eq!(left, expected);
                    assert_eq!(right, expected);
                });
                assert_eq!(
                    gemm_with_panel_threshold(&x, &y, PanelThreshold::Karatsuba),
                    tower_expected,
                    "tower, {workers} workers"
                );
                // Each of three concurrent quadratic products splits its own
                // batch over its share of the pool.
                let (products, _observed) =
                    observe_gemm(|| parallel_base_products(&[(&a, &b); 3], true, None));
                assert!(products.iter().all(|product| product == &expected));
                #[cfg(feature = "simd")]
                {
                    let share = workers / 3;
                    let nested =
                        expected_tasks::<7>(&shapes, share, Some(grain), BytePrimeBatch::Automatic);
                    assert_eq!(
                        _observed.base_row_tasks(),
                        nested.map(|tasks| tasks.min(share)),
                        "nested batches, {workers} workers"
                    );
                }
                assert_eq!(eliminate(), eliminated, "elimination, {workers} workers");
            });
        }
    }

    support::fresh_tuning_test!(
        small_prime_rows_one_row_tasks,
        {
            check_forced(Routes::AUTOMATIC, 1);
        },
        small_prime_rows_uneven_tasks_partial_column_blocks,
        {
            // Four-column groups round 13 to 12 and leave a partial block at width 65.
            check_forced(Routes::AUTOMATIC.with_byte_panels(exact(13)), 7);
        },
        small_prime_rows_tasks_wider_than_products,
        {
            check_forced(Routes::AUTOMATIC, 64);
        },
        small_prime_rows_default_grain,
        {
            check_default_grain();
        },
        small_prime_rows_nested_and_concurrent,
        {
            check_nested_and_concurrent(7);
        }
    );
}

fn forced_skinny(tile_cols: Extent, slab_bytes: Extent) -> SkinnyOutput {
    SkinnyOutput::Force {
        tile_cols,
        slab_bytes,
    }
}
fn admit_skinny(cols: Extent, slab: Extent) -> SkinnyOutput {
    if cols == Extent::Automatic && slab == Extent::Automatic {
        SkinnyOutput::Automatic
    } else {
        SkinnyOutput::Admit(
            SkinnyLimits::AUTOMATIC
                .with_max_cols(cols)
                .with_slab_bytes(slab),
        )
    }
}
fn mersenne31_gemm_boundaries(
    choose: fn(Extent, Extent) -> SkinnyOutput,
    max_bytes: Option<std::num::NonZeroUsize>,
    slab_override: Option<usize>,
    max_cols: Option<usize>,
) {
    let options = choose(
        max_cols.map_or(Extent::Automatic, exact),
        slab_override.map_or(Extent::Automatic, exact),
    );
    let routes = Routes::AUTOMATIC
        .with_skinny_output(options)
        .with_skinny_bytes(max_bytes.map_or(SkinnyBytes::Automatic, SkinnyBytes::AtMost));
    let ordinary = options == SkinnyOutput::Automatic && max_bytes.is_none();
    #[cfg(all(feature = "simd", not(verify_lean)))]
    use gf2_core::gfp::simd_ops::PrimeGemmRoute;
    use gf2_kernels_simd::mersenne::{M31_GEMM_FOLD_GROUP, M31_GEMM_ROWS, M31_GEMM_STRIP};

    type F = Fp<M31>;
    let caches = tuning::host_caches();
    let strip = M31_GEMM_STRIP;
    let fold = M31_GEMM_FOLD_GROUP;
    let rows = M31_GEMM_ROWS;
    let packed_strip_bytes = size_of::<u32>() * strip;
    let output_bytes = 2 * rows * packed_strip_bytes;
    let depth_bytes = size_of::<u32>() * (strip + rows);
    let slab_bytes = slab_override.unwrap_or(caches.l1d / 2);
    let depth_cap = slab_bytes.saturating_sub(output_bytes) / depth_bytes;
    let slab = depth_cap / fold * fold;
    let panel_cols = max_cols.unwrap_or(slab_bytes / (fold * strip * size_of::<F>()) * strip);
    let budget = max_bytes.map_or(caches.l2 / 2, |bytes| bytes.get());
    let avx2 = cfg!(all(feature = "simd", not(verify_lean)))
        && gf2_kernels_simd::mersenne::detect().is_some();
    let blocked = |m: usize, k: usize, n: usize| {
        avx2 && m > 0
            && k > 0
            && n > 0
            && depth_cap >= k.min(fold)
            && match options {
                SkinnyOutput::Automatic | SkinnyOutput::Admit(_) => {
                    m >= rows
                        && k >= fold
                        && n >= strip
                        && max_cols.is_none_or(|cols| n <= cols)
                        && panel_cols > 0
                        && budget >= packed_strip_bytes * k.min(fold)
                }
                SkinnyOutput::Baseline => false,
                SkinnyOutput::Force { .. } => budget >= packed_strip_bytes,
            }
    };
    #[cfg(all(feature = "simd", not(verify_lean)))]
    let expected_route = |m, k, n| {
        if blocked(m, k, n) {
            PrimeGemmRoute::Mersenne31RowMajor
        } else if avx2 && m > 0 && k > 0 && n > 0 {
            PrimeGemmRoute::Mersenne31Dot
        } else {
            PrimeGemmRoute::Deferred
        }
    };

    let mixed = |seed: u64| match seed % 5 {
        0 => F::zero(),
        1 => F::one(),
        2 => F::new(M31 - 1),
        3 => F::new(M31 - 2),
        _ => coordinate(seed),
    };
    let check = |a: FieldMatrix<F>, b: FieldMatrix<F>| {
        let (m, k) = a.shape();
        let n = b.cols();
        let expected = prime_schoolbook(&a, &b);
        let (product, _observed) = observe_gemm(|| reference::gemm(routes, &a, &b));
        assert_eq!(product.shape(), (m, n));
        assert_eq!(product, expected, "shape {m}×{k}×{n}, {options:?}");
        #[cfg(all(feature = "simd", not(verify_lean)))]
        {
            let route = expected_route(m, k, n);
            assert_eq!(
                reference::prime_gemm_route::<Fp<M31>>(routes, m, k, n),
                route
            );
            let executed = (route != PrimeGemmRoute::Deferred).then_some(route);
            assert_eq!(
                _observed.prime_route(),
                executed,
                "shape {m}×{k}×{n}, {options:?}"
            );

            let c = matrix(m, n, 3, &F::zero(), &mixed);
            let auto = reference::prime_gemm_route::<Fp<M31>>(Routes::AUTOMATIC, m, k, n);
            let expression_route = (auto != PrimeGemmRoute::Deferred).then_some(auto);
            let (_, plain_addend) = observe_gemm(|| FieldMatrix::from(&a * &b + &c));
            assert_eq!(
                plain_addend.prime_route(),
                expression_route,
                "A·B + C, shape {m}×{k}×{n}, {options:?}"
            );
            let (_, scaled_addend) =
                observe_gemm(|| FieldMatrix::from(&a * &b + &c * F::new(M31 - 1)));
            assert_eq!(
                scaled_addend.prime_route(),
                expression_route,
                "A·B + β·C, shape {m}×{k}×{n}, {options:?}"
            );

            for beta in [F::one(), F::new(M31 - 1)] {
                let mut out = c.clone();
                let (_, update) = observe_gemm(|| {
                    reference::panel_gemm_axpy_into_view(
                        routes,
                        F::one(),
                        &a.submat(.., ..),
                        &b.submat(.., ..),
                        beta,
                        out.submat_mut(.., ..),
                        PanelThreshold::Structural,
                    )
                });
                use gf2_core::field::matrix::{gemm_axpy_route, GemmAxpyRoute};
                let whole = gemm_axpy_route(m, k, n) == GemmAxpyRoute::WholeGemm
                    && F::gemm_capability(routes, m, k, n).classical;
                assert_eq!(update.prime_route(), executed.filter(|_| whole));
                for i in 0..m {
                    for j in 0..n {
                        assert_eq!(out.get(i, j), expected.get(i, j) + c.get(i, j) * beta);
                    }
                }
            }
            if avx2 && m > 0 && k > 0 && n > 0 {
                let left = a.into_row_major();
                let right = b.transpose().into_row_major();
                let mut part = Default::default();
                for lend in [false, true] {
                    let mut out = vec![F::one(); m * n];
                    let (accepted, observed) = observe_gemm(|| {
                        F::try_simd_gemm_classical(
                            routes,
                            left.as_slice(),
                            right.as_slice(),
                            m,
                            k,
                            n,
                            &mut out,
                            lend.then_some(&mut part),
                        )
                    });
                    assert!(accepted);
                    assert_eq!(FieldMatrix::from_row_major(m, n, out.into()), expected);
                    assert_eq!(observed.prime_route(), executed);
                }
            }
        }
        for i in 0..m {
            for j in 0..n {
                assert!(product.get(i, j).value() < M31);
            }
        }
    };
    for n in [0usize, 1, 8, 32, 63, 64, 65] {
        for k in [
            0,
            1,
            3,
            4,
            5,
            63,
            64,
            65,
            slab.saturating_sub(1),
            slab,
            slab + 1,
        ] {
            let minus_one = F::new(M31 - 1);
            for m in [3, 2 * rows + 1] {
                check(
                    FieldMatrix::new(m, k, minus_one),
                    FieldMatrix::new(k, n, minus_one),
                );
                check(
                    matrix(m, k, 5, &F::zero(), &mixed),
                    matrix(k, n, 6, &F::zero(), &mixed),
                );
            }
        }
        check(
            FieldMatrix::identity(9),
            matrix(9, n, 7, &F::zero(), &mixed),
        );
        check(
            FieldMatrix::zeros(3, 5),
            matrix(5, n, 12, &F::zero(), &mixed),
        );
        check(
            matrix(0, 4, 8, &F::zero(), &mixed),
            matrix(4, n, 9, &F::zero(), &mixed),
        );
        check(
            matrix(1, 5, 10, &F::zero(), &mixed),
            matrix(5, n, 11, &F::zero(), &mixed),
        );
    }

    #[cfg(all(feature = "simd", not(verify_lean)))]
    for n in [8, 32, 1024] {
        assert_eq!(
            reference::prime_gemm_route::<Fp<M31>>(routes, 1024, 1024, n),
            expected_route(1024, 1024, n)
        );
    }
    #[cfg(all(feature = "simd", not(verify_lean)))]
    if ordinary && avx2 {
        if panel_cols > strip {
            let a = matrix(rows, fold, 5, &F::zero(), &mixed);
            for n in [panel_cols - 1, panel_cols, panel_cols + 1] {
                check(a.clone(), matrix(fold, n, 6, &F::zero(), &mixed));
            }
        }

        let left = FieldMatrix::new(1024, 1024, F::one());
        for n in [8, 32] {
            let right = FieldMatrix::new(1024, n, F::one());
            let (product, observed) = observe_gemm(|| reference::gemm(routes, &left, &right));
            assert_eq!(product, FieldMatrix::new(1024, n, F::new(1024)));
            assert_eq!(observed.prime_route(), Some(expected_route(1024, 1024, n)));
        }
    }

    // With 512-byte budgets the panel holds 16 columns at depth eight.
    // Cross the width, depth and combined limits, including both fringes.
    for (m, k, n) in [(3, 4, 19), (3, 19, 8), (17, 17, 17)] {
        check(
            matrix(m, k, 13, &F::zero(), &mixed),
            matrix(k, n, 14, &F::zero(), &mixed),
        );
    }
    // Each pair sums to p. The first eight terms cancel at the slab boundary,
    // and the ninth supplies the entire result to every live column.
    let mut b = FieldMatrix::new(9, 19, F::one());
    for t in (1..8).step_by(2) {
        b.row_mut(t).fill(F::new(M31 - 1));
    }
    check(FieldMatrix::new(3, 9, F::one()), b);

    for side in [128, 256, 512] {
        if side == 512 && !ordinary {
            continue;
        }
        check(
            matrix(side, side, 13, &F::zero(), &mixed),
            matrix(side, side, 14, &F::zero(), &mixed),
        );
    }

    let blocked = blocked(3, 4, 8);
    let mut part = Default::default();
    for lend in [false, true] {
        let mut out = [F::new(9); 3 * 8];
        assert!(!F::try_simd_gemm_row_major(
            routes,
            &[F::one(); 3 * 4 - 1],
            &[F::one(); 4 * 8],
            3,
            4,
            8,
            &mut out,
            lend.then_some(&mut part)
        ));
        assert_eq!(out, [F::new(9); 3 * 8]);
        assert_eq!(
            F::try_simd_gemm_row_major(
                routes,
                &[F::one(); 3 * 4],
                &[F::one(); 4 * 8],
                3,
                4,
                8,
                &mut out,
                lend.then_some(&mut part)
            ),
            blocked
        );
        assert_eq!(out, [F::new(if blocked { 4 } else { 9 }); 3 * 8]);
    }
}

/// Seeds at or above this give elements whose coordinates are all `p - 1`.
const EXTREME: u64 = u64::MAX - 1024;

fn matrix<F: FiniteField>(
    rows: usize,
    cols: usize,
    salt: u64,
    zero: &F,
    element: &impl Fn(u64) -> F,
) -> FieldMatrix<F> {
    let mut out = FieldMatrix::new(rows, cols, zero.clone());
    for r in 0..rows {
        for c in 0..cols {
            out.set(r, c, element(mix(salt ^ ((r * cols + c) as u64) << 8) >> 1));
        }
    }
    out
}

use panel_products::enough_points;

fn panel_thresholds<F: PanelCarrier>(sample: &F) -> Vec<PanelThreshold> {
    let mut thresholds = vec![PanelThreshold::MinVolume(0)];
    if enough_points(sample) {
        thresholds.push(PanelThreshold::Karatsuba);
        thresholds.push(PanelThreshold::EvaluationInterpolation);
    }
    thresholds
}

fn panels_under<F: PanelCarrier>(
    sample: &F,
    threshold: PanelThreshold,
    m: usize,
    k: usize,
    n: usize,
) -> Option<PanelRoute> {
    Some(panel_products::expected_route(
        Routes::AUTOMATIC,
        sample,
        threshold,
        (m, k, n),
    ))
}

fn panels_of<F: PanelCarrier>(sample: &F, m: usize, k: usize, n: usize) -> Option<PanelRoute> {
    panels_under(sample, PanelThreshold::MinVolume(0), m, k, n)
}

/// The shared contract every carrier runs. `empty_inner` is `false` for a
/// runtime-context carrier, whose `m×0 · 0×n` product panics on both routes
/// ([`runtime_context_checks_match_generic`]).
fn conformance<F: PanelCarrier>(zero: F, element: impl Fn(u64) -> F, empty_inner: bool) {
    conformance_under(Routes::AUTOMATIC, zero, element, empty_inner);
}
fn conformance_under<F: PanelCarrier>(
    routes: Routes,
    zero: F,
    element: impl Fn(u64) -> F,
    empty_inner: bool,
) {
    for m in SHAPES {
        for k in SHAPES {
            for n in SHAPES {
                if k == 0 && m > 0 && n > 0 && !empty_inner {
                    continue;
                }
                let a = matrix(m, k, 1, &zero, &element);
                let b = matrix(k, n, 2, &zero, &element);
                reset_panel_observation();
                let generic = gemm_with_panel_threshold(&a, &b, PanelThreshold::Generic);
                assert_eq!(last_panel_observation(), None, "shape {m}×{k}×{n}");
                for threshold in panel_thresholds(&zero) {
                    reset_panel_observation();
                    let panels = reference::panel_gemm(routes, &a, &b, threshold);
                    assert_eq!(panels.shape(), (m, n));
                    assert_eq!(panels, generic, "shape {m}×{k}×{n}, {threshold:?}");
                    let expected = if m > 0 && k > 0 && n > 0 {
                        Some(panel_products::expected_route(
                            routes,
                            &zero,
                            threshold,
                            (m, k, n),
                        ))
                    } else {
                        None
                    };
                    assert_eq!(last_panel_observation(), expected, "shape {m}×{k}×{n}");
                    assert_eq!(
                        reference::panel_route(routes, &zero, m, k, n, threshold),
                        expected.unwrap_or(PanelRoute::Generic),
                        "shape {m}×{k}×{n}"
                    );
                }
                assert_eq!(
                    reference::panel_route(routes, &zero, m, k, n, PanelThreshold::Generic),
                    PanelRoute::Generic
                );
            }
        }
    }
    gemm_hooks::check_under(
        routes,
        SHAPES.into_iter().map(|n| {
            let mut a = matrix(n, n, 17, &zero, &element);
            if n > 0 {
                a.row_mut(n - 1).fill(zero.clone());
            }
            let b = matrix(n, n, 19, &zero, &element);
            let expected = gemm_with_panel_threshold(&a, &b, PanelThreshold::Generic);
            (a, b, expected)
        }),
        &zero.one_like(),
    );
    let extreme = |s: u64| element(EXTREME + s % 512);
    let a = matrix(65, 65, 5, &zero, &extreme);
    let b = matrix(65, 65, 6, &zero, &extreme);
    assert_eq!(
        reference::panel_gemm(routes, &a, &b, PanelThreshold::MinVolume(0)),
        gemm_with_panel_threshold(&a, &b, PanelThreshold::Generic),
        "all coordinates p - 1"
    );
    for value in [zero.clone(), zero.one_like(), -zero.one_like()] {
        let a = FieldMatrix::new(2, 65, value.clone());
        let b = FieldMatrix::new(65, 3, value);
        assert_eq!(
            reference::panel_gemm(routes, &a, &b, PanelThreshold::Karatsuba),
            gemm_with_panel_threshold(&a, &b, PanelThreshold::Generic)
        );
    }
    let a = matrix(64, 64, 3, &zero, &element);
    let b = matrix(64, 64, 4, &zero, &element);
    reset_panel_observation();
    let default = reference::gemm(routes, &a, &b);
    let observed = last_panel_observation();
    assert_eq!(
        default,
        gemm_with_panel_threshold(&a, &b, PanelThreshold::Generic)
    );
    let route = reference::panel_route(routes, &zero, 64, 64, 64, PanelThreshold::Structural);
    assert_eq!(observed.unwrap_or(PanelRoute::Generic), route);
}

struct Fp7Beta3;
impl ExtConfig for Fp7Beta3 {
    type BaseField = Fp<7>;
    const NON_RESIDUE: Fp<7> = Fp::new(3);
}
type Gf49Tower = QuadraticExt<Fp7Beta3>;

/// $x^2 + x + 3$ over $\mathbb{F}_7$: a second irreducible modulus of degree 2.
struct Gf49B;
impl ConstQuotientConfig<2> for Gf49B {
    type BaseField = Fp<7>;
    const MODULUS: [Fp<7>; 2] = [Fp::new(3), Fp::new(1)];
}

/// $x^2 + x + 2$ over $\mathbb{F}_{p_{62}}$, the comparison grid's
/// presentation.
struct P62Sq;
impl ConstQuotientConfig<2> for P62Sq {
    type BaseField = Fp<P62>;
    const MODULUS: [Fp<P62>; 2] = [Fp::new(2), Fp::new(1)];
}

#[test]
fn wide_scalar_products_cross_the_accumulator_bound() {
    type Base = Fp<P62>;
    let minus_one = -Base::one();
    let k = Base::max_unreduced_additions() + 1;
    let a = FieldMatrix::new(2, k, minus_one).to_sparse();
    let b = FieldMatrix::new(k, 4, minus_one);
    assert_eq!(a.matmat(&b), FieldMatrix::new(2, 4, Base::new(k as u64)));

    type F = ConstQuotient<2, P62Sq>;
    let k = F::max_unreduced_additions() + 1;
    let values = FieldVec::from(vec![F::new([minus_one; 2]); k]);
    let terms = Base::new(k as u64);
    // (−1 − t)² = −1 + t for t² = −t − 2.
    assert_eq!(values.dot(&values), F::new([-terms, terms]));
}

/// $x + 4$ over $\mathbb{F}_7$: relative degree 1.
struct Gf7Linear;
impl ConstQuotientConfig<1> for Gf7Linear {
    type BaseField = Fp<7>;
    const MODULUS: [Fp<7>; 1] = [Fp::new(4)];
}

#[test]
fn quadratic_tower_matches_generic() {
    conformance(
        Gf49Tower::zero(),
        |s| Gf49Tower::new(coordinate(s), coordinate(s + 1)),
        true,
    );
}

#[test]
fn cubic_tower_matches_generic() {
    conformance(
        Fq3Fp31Beta11::zero(),
        |s| Fq3Fp31Beta11::new(coordinate(s), coordinate(s + 1), coordinate(s + 2)),
        true,
    );
}

#[test]
fn nested_towers_match_generic() {
    let fq2 = |s: u64| Fq2Large::new(coordinate(s), coordinate(s + 1));
    conformance(
        Fq4Large::zero(),
        |s| Fq4Large::new(fq2(s), fq2(s + 2)),
        true,
    );
    let fq2 = |s: u64| Fq2Small::new(coordinate(s), coordinate(s + 1));
    conformance(
        Fq6Small::zero(),
        |s| Fq6Small::new(fq2(s), fq2(s + 2), fq2(s + 4)),
        true,
    );
}

#[test]
fn const_quotients_of_one_degree_match_generic() {
    conformance(
        ConstQuotient::<2, Gf49A>::zero(),
        const_quotient(coordinate::<7>),
        true,
    );
    conformance(
        ConstQuotient::<2, Gf49B>::zero(),
        const_quotient(coordinate::<7>),
        true,
    );
}

#[test]
fn montgomery_prime_base_matches_generic() {
    montgomery_prime_base_matches_generic_under(Routes::AUTOMATIC);
}
fn montgomery_prime_base_matches_generic_under(routes: Routes) {
    conformance_under(
        routes,
        ConstQuotient::<2, P62Sq>::zero(),
        const_quotient(coordinate::<P62>),
        true,
    );
}

#[test]
fn recursive_karatsuba_degree_matches_generic() {
    recursive_karatsuba_degree_matches_generic_under(Routes::AUTOMATIC);
}
fn recursive_karatsuba_degree_matches_generic_under(routes: Routes) {
    conformance_under(
        routes,
        ConstQuotient::<4, P62Fourth>::zero(),
        const_quotient(coordinate::<P62>),
        true,
    );
    conformance_under(
        routes,
        ConstQuotient::<5, Gf243>::zero(),
        const_quotient(coordinate::<3>),
        true,
    );
}

fn cold_warm_karatsuba<F: PanelCarrier>(
    zero: F,
    element: impl Fn(u64) -> F,
    (m, k, n): (usize, usize, usize),
) -> FieldMatrix<F> {
    let a = matrix(m, k, 1, &zero, &element);
    let b = matrix(k, n, 2, &zero, &element);
    let cold = gemm_with_panel_threshold(&a, &b, PanelThreshold::Karatsuba);
    let other_a = matrix(m + 2, k - 1, 3, &zero, &element);
    let other_b = matrix(k - 1, n + 1, 4, &zero, &element);
    assert_eq!(
        gemm_with_panel_threshold(&other_a, &other_b, PanelThreshold::Karatsuba),
        gemm_with_panel_threshold(&other_a, &other_b, PanelThreshold::Generic)
    );
    assert_eq!(
        cold,
        gemm_with_panel_threshold(&a, &b, PanelThreshold::Karatsuba)
    );
    assert_eq!(
        cold,
        gemm_with_panel_threshold(&a, &b, PanelThreshold::Generic)
    );
    cold
}

#[test]
fn cold_warm_recursive_karatsuba() {
    cold_warm_karatsuba(
        ConstQuotient::<5, Gf243>::zero(),
        const_quotient(coordinate::<3>),
        (19, 17, 15),
    );
}

#[test]
fn cold_warm_nested_panel_products() {
    let fq2 = |s: u64| Fq2Small::new(coordinate(s), coordinate(s + 1));
    let mut n = 16;
    while panel_route(&Fq2Small::zero(), n, n, n, PanelThreshold::Structural) == PanelRoute::Generic
    {
        n *= 2;
    }
    cold_warm_karatsuba(
        Fq6Small::zero(),
        |s| Fq6Small::new(fq2(s), fq2(s + 2), fq2(s + 4)),
        (n, n, n),
    );
}

#[cfg(feature = "parallel")]
#[test]
fn cold_warm_parallel_panel_products() {
    let serial = rayon::ThreadPoolBuilder::new()
        .num_threads(1)
        .build()
        .unwrap();
    let runtime = runtime_field(vec![Fp::<7>::new(3), Fp::one(), Fp::one()]);
    let fq2 = |s| Fq2Small::new(coordinate(s), coordinate(s + 1));
    panel_products::each_pool(|| {
        for n in SHAPES {
            check_reused_elimination_and_product(
                &serial,
                n,
                PanelThreshold::Karatsuba,
                Gf49Tower::zero(),
                |s| Gf49Tower::new(coordinate(s), coordinate(s + 1)),
            );
            check_reused_elimination_and_product(
                &serial,
                n,
                PanelThreshold::EvaluationInterpolation,
                runtime.element(vec![]).unwrap(),
                runtime_element(&runtime, 2),
            );
            check_reused_elimination_and_product(
                &serial,
                n,
                PanelThreshold::EvaluationInterpolation,
                Fq3Fp31Beta11::zero(),
                |s| Fq3Fp31Beta11::new(coordinate(s), coordinate(s + 1), coordinate(s + 2)),
            );
            check_reused_elimination_and_product(
                &serial,
                n,
                PanelThreshold::Karatsuba,
                ConstQuotient::<5, Gf243>::zero(),
                const_quotient(coordinate::<3>),
            );
            check_reused_elimination_and_product(
                &serial,
                n,
                PanelThreshold::Karatsuba,
                Fq6Small::zero(),
                |s| Fq6Small::new(fq2(s), fq2(s + 2), fq2(s + 4)),
            );
        }
    });
}

#[cfg(feature = "parallel")]
#[test]
fn quartic_evaluation_batch_matches_serial_at_order_256() {
    let serial = rayon::ThreadPoolBuilder::new()
        .num_threads(1)
        .build()
        .unwrap();
    rayon::ThreadPoolBuilder::new()
        .num_threads(6)
        .build()
        .unwrap()
        .install(|| {
            check_reused_product(
                &serial,
                256,
                PanelThreshold::EvaluationInterpolation,
                ConstQuotient::<4, P62Fourth>::zero(),
                const_quotient(coordinate::<P62>),
            );
        });
}

#[cfg(feature = "parallel")]
fn check_reused_elimination_and_product<F: PanelCarrier + Send + Sync>(
    serial: &rayon::ThreadPool,
    n: usize,
    threshold: PanelThreshold,
    zero: F,
    element: impl Fn(u64) -> F,
) {
    fn check<R: Send + Eq + std::fmt::Debug>(
        serial: &rayon::ThreadPool,
        call: impl Fn() -> R + Sync,
    ) {
        let cold = serial.install(|| {
            gf2_core::field::panel_gemm::release_thread_scratch();
            call()
        });
        assert_eq!(call(), cold);
        assert_eq!(call(), cold);
    }
    // A non-leading pivot with free entries exercises the gather in RREF.
    let mut a = FieldMatrix::new(n, n, zero.clone());
    if n > 0 {
        a.set(n - 1, n / 2, zero.one_like());
        for j in n / 2 + 1..n {
            a.set(n - 1, j, element(j as u64));
        }
    }
    check(serial, || a.clone().ple().into_factors());
    check_reused_product(serial, n, threshold, zero.clone(), &element);
    check(serial, || a.rref());
    // Cyclically permuting the rows changes the RHS order during the solve.
    for i in 0..n {
        a.row_mut(i).fill(zero.clone());
        a.set(i, (i + 1) % n, zero.one_like());
    }
    let rhs = (0..n).map(|i| element(i as u64)).collect();
    check(serial, || a.solve(&rhs).unwrap());
    check(serial, || a.inv().unwrap());
}

#[cfg(feature = "parallel")]
fn check_reused_product<F: PanelCarrier + Send + Sync>(
    serial: &rayon::ThreadPool,
    n: usize,
    threshold: PanelThreshold,
    zero: F,
    element: impl Fn(u64) -> F,
) {
    let a = matrix(n, n, 17, &zero, &element);
    let b = matrix(n, n, 31, &zero, &element);
    let product = || gemm_with_panel_threshold(&a, &b, threshold);
    let cold = serial.install(|| {
        gf2_core::field::panel_gemm::release_thread_scratch();
        product()
    });
    assert_eq!(product(), cold, "after field or shape switch, order {n}");
    assert_eq!(product(), cold, "warm, order {n}");
}

#[test]
fn quotient_over_extension_base_matches_generic() {
    let gf9 = |s: u64| Gf9::new(coordinate(s), coordinate(s + 1));
    conformance(
        ConstQuotient::<2, Gf81QuotientConfig>::zero(),
        const_quotient(gf9),
        true,
    );
}

#[test]
fn relative_degree_one_delegates_to_base() {
    conformance(
        ConstQuotient::<1, Gf7Linear>::zero(),
        const_quotient(coordinate::<7>),
        true,
    );
    let field = runtime_field(vec![Fp::<7>::new(4), Fp::new(1)]);
    conformance(
        field.element(vec![Fp::new(0)]).unwrap(),
        runtime_element(&field, 1),
        false,
    );
}

fn runtime_field<const P: u64>(modulus: Vec<Fp<P>>) -> QuotientField<Fp<P>> {
    QuotientField::new(Fp::<P>::zero(), FieldPoly::new(modulus)).unwrap()
}

fn runtime_element<const P: u64>(
    field: &QuotientField<Fp<P>>,
    degree: usize,
) -> impl Fn(u64) -> QuotientElement<Fp<P>> + '_ {
    move |seed| {
        field
            .element((0..degree).map(|i| coordinate(seed + i as u64)).collect())
            .unwrap()
    }
}

#[test]
fn runtime_quotient_matches_generic() {
    let field = runtime_field(vec![Fp::<5>::new(1), Fp::new(1), Fp::new(0), Fp::new(1)]);
    conformance(
        field.element(vec![]).unwrap(),
        runtime_element(&field, 3),
        false,
    );
}

#[test]
fn runtime_quotient_over_runtime_base_matches_generic() {
    let base = runtime_field(vec![Fp::<5>::new(2), Fp::new(0), Fp::new(1)]);
    let base_zero = base.element(vec![]).unwrap();
    let modulus = vec![
        base.element(vec![Fp::new(1), Fp::new(1)]).unwrap(),
        base.element(vec![Fp::new(0), Fp::new(1)]).unwrap(),
        base.element(vec![Fp::new(1)]).unwrap(),
    ];
    let field = QuotientField::new(base_zero, FieldPoly::new(modulus)).unwrap();
    let inner = runtime_element(&base, 2);
    conformance(
        field.element(vec![]).unwrap(),
        |s| field.element(vec![inner(s), inner(s + 2)]).unwrap(),
        false,
    );
}

/// $x^4 + x + 2$ over $\mathbb{F}_{p_{62}}$, the comparison grid's
/// presentation.
struct P62Fourth;
impl ConstQuotientConfig<4> for P62Fourth {
    type BaseField = Fp<P62>;
    const MODULUS: [Fp<P62>; 4] = [Fp::new(2), Fp::new(1), Fp::new(0), Fp::new(0)];
}

const M31: u64 = (1 << 31) - 1;
struct M31Sq;
impl ConstQuotientConfig<2> for M31Sq {
    type BaseField = Fp<M31>;
    const MODULUS: [Fp<M31>; 2] = [Fp::new(1), Fp::new(0)];
}

#[test]
fn wide_cubic_field_laws() {
    use gf2_core::field::axiom_tests::{cubic_strategy, fp_strategy, test_const_field_axioms};
    use gf2_core::field::FiniteFieldExt;
    assert_ne!(WideCubic::NON_RESIDUE.pow((P62 - 1) / 3), Fp::one());
    test_const_field_axioms(cubic_strategy::<WideCubic>(fp_strategy()), P62);
}

struct WideFourth;
impl ExtConfig for WideFourth {
    type BaseField = QuadraticExt<WideTower>;
    // The norm of 2 + i is 5, a nonsquare modulo P62.
    const NON_RESIDUE: Self::BaseField = QuadraticExt::new(Fp::new(2), Fp::new(1));
}

#[test]
fn wide_tower_field_laws() {
    use gf2_core::field::axiom_tests::{fp_strategy, quadratic_strategy, test_const_field_axioms};
    use gf2_core::field::FiniteFieldExt;
    assert_ne!(Fp::<P62>::new(5).pow((P62 - 1) / 2), Fp::one());
    test_const_field_axioms(
        quadratic_strategy::<WideFourth>(quadratic_strategy::<WideTower>(fp_strategy())),
        P62,
    );
}

// P62^3 is 3 modulo 4, so x² + 1 stays irreducible over the cubic.
struct WideSixth;
impl ConstQuotientConfig<2> for WideSixth {
    type BaseField = CubicExt<WideCubic>;
    const MODULUS: [Self::BaseField; 2] = [
        CubicExt::new(Fp::new(1), Fp::new(0), Fp::new(0)),
        CubicExt::new(Fp::new(0), Fp::new(0), Fp::new(0)),
    ];
}

#[test]
fn wide_extension_orders() {
    fn check<F: ConstField>(degree: u32) {
        let p = u128::from(P62);
        if let Some(q) = p.checked_pow(degree) {
            assert_eq!(F::order(), q);
        } else {
            assert!(catch_unwind(F::order).is_err());
        }
        // These powers lie just below 2^(62 * degree).
        assert_eq!(F::order_log2(), 62 * degree - 1);
        assert_eq!(F::cardinality_log2_hint(), Some(F::order_log2()));
    }
    check::<QuadraticExt<WideTower>>(2);
    check::<ConstQuotient<2, P62Sq>>(2);
    check::<CubicExt<WideCubic>>(3);
    check::<QuadraticExt<WideFourth>>(4);
    check::<ConstQuotient<4, P62Fourth>>(4);
    check::<ConstQuotient<2, WideSixth>>(6);
}

#[test]
fn wide_binary_quotient_order() {
    struct Binary128;
    impl ConstQuotientConfig<128> for Binary128 {
        type BaseField = Fp<2>;
        const MODULUS: [Fp<2>; 128] = {
            let mut tail = [Fp::new(0); 128];
            tail[0] = Fp::new(1);
            tail[1] = Fp::new(1);
            tail[2] = Fp::new(1);
            tail[7] = Fp::new(1);
            tail
        };
    }
    type F = ConstQuotient<128, Binary128>;
    assert!(catch_unwind(F::order).is_err());
    assert_eq!(F::order_log2(), 128);
    assert_eq!(F::cardinality_log2_hint(), Some(128));
}

#[test]
fn declared_moduli_are_irreducible() {
    ConstQuotient::<2, Gf49A>::extension().unwrap();
    ConstQuotient::<2, Gf49B>::extension().unwrap();
    ConstQuotient::<2, P62Sq>::extension().unwrap();
    ConstQuotient::<4, P62Fourth>::extension().unwrap();
    ConstQuotient::<5, Gf243>::extension().unwrap();
    ConstQuotient::<1, Gf7Linear>::extension().unwrap();
    ConstQuotient::<3, Gf343>::extension().unwrap();
    ConstQuotient::<2, Gf961>::extension().unwrap();
    ConstQuotient::<2, M31Sq>::extension().unwrap();
}

/// `gemm` takes the panel route on each target field without caller
/// action once the product reaches the structural threshold, and the route
/// observer reports it.
fn takes_route_by_default<const R: usize, C: ConstQuotientConfig<R>>(
    coordinate: impl Fn(u64) -> C::BaseField,
) {
    takes_route::<R, C>(BytePrimeKernel::Automatic, [1, 64], coordinate);
}

fn takes_route<const R: usize, C: ConstQuotientConfig<R>>(
    kernel: BytePrimeKernel,
    orders: impl IntoIterator<Item = usize>,
    coordinate: impl Fn(u64) -> C::BaseField,
) {
    let routes = Routes::AUTOMATIC.with_byte_prime_kernel(kernel);
    let zero = ConstQuotient::<R, C>::zero();
    let element = const_quotient::<R, C>(coordinate);
    for n in orders {
        let volume = reference::structural_min_volume::<C::BaseField>(routes, R, n, n, n);
        let predicted = reference::panel_route(routes, &zero, n, n, n, PanelThreshold::Structural);
        if kernel == BytePrimeKernel::Automatic {
            assert_eq!(volume, structural_min_volume::<C::BaseField>(R, n, n, n));
            assert_eq!(
                predicted,
                panel_route(&zero, n, n, n, PanelThreshold::Structural)
            );
        }
        let expected = if n > 0 && n * n * n >= volume {
            panel_products::expected_route(routes, &zero, PanelThreshold::Structural, (n, n, n))
        } else {
            PanelRoute::Generic
        };
        assert_eq!(predicted, expected);
        if n == 64 {
            assert_ne!(expected, PanelRoute::Generic);
        }
        let a = matrix(n, n, 7, &zero, &element);
        let b = matrix(n, n, 8, &zero, &element);
        reset_panel_observation();
        let product = routes.on(&a) * &b;
        assert_eq!(
            last_panel_observation().unwrap_or(PanelRoute::Generic),
            expected
        );
        if n == 0 {
            assert_eq!(last_panel_observation(), None);
        }
        assert_eq!(product, gemm(&a, &b));
        assert_eq!(
            product,
            gemm_with_panel_threshold(&a, &b, PanelThreshold::Generic)
        );
    }
}

#[test]
fn forced_byte_register_block_matches_schoolbook() {
    let kernel = BytePrimeKernel::PortableRegisterBlock;
    let routes = Routes::AUTOMATIC.with_byte_prime_kernel(kernel);
    let capability = Fp::<7>::gemm_capability(routes, 64, 64, 64);
    assert_eq!(capability.classical, byte_vectors());
    assert!(capability.lane_width > 1);
    if !byte_vectors() {
        assert_eq!(capability.lane_width, 4);
        assert!(Fp::<7>::compact_residues(routes, 64, 64, 64).is_none());
        assert_eq!(
            reference::structural_min_volume::<Fp<7>>(routes, 2, 64, 64, 64),
            gf2_core::tuning::host_caches().l1d / size_of::<Fp<7>>()
        );
    }
    prime_gemm_boundaries_with::<7>(kernel);
    prime_gemm_boundaries_with::<251>(kernel);
    takes_route::<2, Gf49A>(kernel, SHAPES, coordinate::<7>);
}

#[test]
fn target_fields_take_the_route_by_default() {
    takes_route_by_default::<2, Gf49A>(coordinate::<7>);
    takes_route_by_default::<3, Gf343>(coordinate::<7>);
    takes_route_by_default::<2, Gf961>(coordinate::<31>);
    takes_route_by_default::<5, Gf243>(coordinate::<3>);
    takes_route_by_default::<2, M31Sq>(coordinate::<M31>);
    takes_route_by_default::<2, P62Sq>(coordinate::<P62>);
    takes_route_by_default::<4, P62Fourth>(coordinate::<P62>);
}

#[test]
fn evaluation_default_uses_the_immediate_base_lane_width() {
    evaluation_lane_width_under(Routes::AUTOMATIC);
}
fn evaluation_lane_width_under(routes: Routes) {
    let byte_lane_zero = ConstQuotient::<3, Gf343>::zero();
    assert_eq!(
        reference::panel_route(
            routes,
            &byte_lane_zero,
            64,
            64,
            64,
            PanelThreshold::Structural
        ),
        panel_products::expected_route(
            routes,
            &byte_lane_zero,
            PanelThreshold::Structural,
            (64, 64, 64)
        )
    );

    let a = matrix(3, 7, 91, &byte_lane_zero, &const_quotient(coordinate::<7>));
    let b = matrix(7, 5, 92, &byte_lane_zero, &const_quotient(coordinate::<7>));
    reset_panel_observation();
    assert_eq!(
        reference::panel_gemm(routes, &a, &b, PanelThreshold::EvaluationInterpolation),
        gemm_with_panel_threshold(&a, &b, PanelThreshold::Generic),
    );
    let forced = panel_products::expected_route(
        routes,
        &byte_lane_zero,
        PanelThreshold::EvaluationInterpolation,
        (3, 7, 5),
    );
    assert_eq!(last_panel_observation(), Some(forced));
    assert!(matches!(
        forced,
        PanelRoute::Panels {
            base_products: 5,
            algorithm: PanelAlgorithm::EvaluationInterpolation,
            ..
        }
    ));

    let p62_zero = ConstQuotient::<4, P62Fourth>::zero();
    assert_eq!(
        <Fp<P62> as FiniteField>::gemm_capability(routes, 64, 64, 64).lane_width,
        4
    );
    assert_eq!(
        reference::panel_route(routes, &p62_zero, 64, 64, 64, PanelThreshold::Structural),
        PanelRoute::Panels {
            relative_degree: 4,
            concurrent: panel_products::concurrent::<Fp<P62>>(
                routes,
                4,
                PanelAlgorithm::EvaluationInterpolation,
                (64, 64, 64),
            ),
            base_products: 7,
            algorithm: PanelAlgorithm::EvaluationInterpolation,
            compact: false,
        }
    );
}

/// The structural threshold is $\lceil L E / d^2 \rceil$ for the base
/// field's gemm-kernel lane width $L$ at the shape and its L1d capacity $E$.
#[test]
fn structural_threshold_follows_degree_lanes_and_caches() {
    let l1d = gf2_core::tuning::host_caches().l1d;
    fn expected<B: FiniteField>(l1d: usize, d: usize, m: usize, k: usize, n: usize) -> usize {
        let lanes = B::gemm_capability(Routes::AUTOMATIC, m, k, n).lane_width;
        (lanes * (l1d / std::mem::size_of::<B>())).div_ceil(d * d)
    }
    for (m, k, n) in [(1, 1, 1), (64, 64, 64), (256, 256, 256), (4, 512, 1024)] {
        assert_eq!(
            structural_min_volume::<Fp<7>>(2, m, k, n),
            expected::<Fp<7>>(l1d, 2, m, k, n)
        );
        assert_eq!(
            structural_min_volume::<Fp<M31>>(2, m, k, n),
            expected::<Fp<M31>>(l1d, 2, m, k, n)
        );
        assert_eq!(
            structural_min_volume::<Fp<P62>>(4, m, k, n),
            expected::<Fp<P62>>(l1d, 4, m, k, n)
        );
        assert_eq!(
            structural_min_volume::<Gf9>(2, m, k, n),
            expected::<Gf9>(l1d, 2, m, k, n)
        );
        assert_eq!(
            <Fp<P62> as FiniteField>::gemm_capability(Routes::AUTOMATIC, m, k, n).lane_width,
            4
        );
        assert_eq!(
            <Gf9 as FiniteField>::gemm_capability(Routes::AUTOMATIC, m, k, n).lane_width,
            1
        );
    }
    assert!(
        structural_min_volume::<Fp<7>>(3, 64, 64, 64)
            <= structural_min_volume::<Fp<7>>(2, 64, 64, 64)
    );
}

/// The (2^31 - 1)^2 base runs the AVX2 Mersenne31 gemm kernel of eight
/// `u32` lanes where the host has AVX2, and a scalar product elsewhere.
#[test]
fn mersenne31_base_reports_its_gemm_kernel_lanes() {
    #[cfg(target_arch = "x86_64")]
    let avx2 = std::arch::is_x86_feature_detected!("avx2");
    #[cfg(not(target_arch = "x86_64"))]
    let avx2 = false;
    let lanes = if cfg!(feature = "simd") && avx2 { 8 } else { 1 };
    assert_eq!(
        <Fp<M31> as FiniteField>::gemm_capability(Routes::AUTOMATIC, 64, 64, 64).lane_width,
        lanes
    );
    let l1d = gf2_core::tuning::host_caches().l1d;
    assert_eq!(
        structural_min_volume::<Fp<M31>>(2, 64, 64, 64),
        (lanes * (l1d / 8)).div_ceil(4)
    );
    takes_route_by_default::<2, M31Sq>(coordinate::<M31>);
}

#[test]
fn caller_overrides_threshold_and_forces_generic() {
    let zero = ConstQuotient::<2, P62Sq>::zero();
    let element = const_quotient::<2, P62Sq>(coordinate::<P62>);
    for (threshold, route) in [
        (PanelThreshold::Generic, PanelRoute::Generic),
        (PanelThreshold::MinVolume(usize::MAX), PanelRoute::Generic),
        (
            PanelThreshold::MinVolume(64 * 64 * 64),
            panels_of(&zero, 64, 64, 64).unwrap(),
        ),
        (
            PanelThreshold::MinVolume(64 * 64 * 64 + 1),
            PanelRoute::Generic,
        ),
    ] {
        assert_eq!(panel_route(&zero, 64, 64, 64, threshold), route);
        let a = matrix(64, 64, 9, &zero, &element);
        let b = matrix(64, 64, 10, &zero, &element);
        reset_panel_observation();
        let _ = gemm_with_panel_threshold(&a, &b, threshold);
        assert_eq!(
            last_panel_observation().unwrap_or(PanelRoute::Generic),
            route
        );
    }
    assert_eq!(
        panel_route(&zero, 1, 1, 1, PanelThreshold::MinVolume(0)),
        panels_of(&zero, 1, 1, 1).unwrap()
    );
}

#[test]
fn base_product_count_is_karatsuba_recurrence() {
    let counts: Vec<usize> = (0..=9).map(base_product_count).collect();
    assert_eq!(counts, [0, 1, 3, 6, 9, 15, 18, 24, 27, 39]);
    for d in 4..64 {
        assert_eq!(
            base_product_count(d),
            2 * base_product_count(d.div_ceil(2)) + base_product_count(d / 2)
        );
    }
}

/// `out ← α A B + β out` over strided views of larger matrices, with one
/// workspace reused across shapes, against the generic route.
fn fused_update_on_views<F: PanelCarrier>(zero: F, element: impl Fn(u64) -> F) {
    fused_update_on_views_under(Routes::AUTOMATIC, zero, element);
}
fn fused_update_on_views_under<F: PanelCarrier>(
    routes: Routes,
    zero: F,
    element: impl Fn(u64) -> F,
) {
    let mut workspace = PanelWorkspace::<F::Base>::new();
    for algorithm in [
        None,
        Some(PanelAlgorithm::Karatsuba),
        Some(PanelAlgorithm::EvaluationInterpolation),
    ] {
        workspace.set_algorithm(algorithm);
        for (m, k, n) in [(5, 7, 3), (65, 64, 63), (5, 7, 3), (4, 0, 6), (1, 1, 1)] {
            let alpha = element(11 + m as u64);
            let beta = element(13 + n as u64);
            let a_parent = matrix(m + 3, k + 5, 21, &zero, &element);
            let b_parent = matrix(k + 2, n + 4, 22, &zero, &element);
            let mut out_parent = matrix(m + 6, n + 1, 23, &zero, &element);
            let before = out_parent.clone();
            let a = a_parent.submat(2..2 + m, 3..3 + k);
            let b = b_parent.submat(1..1 + k, 4..4 + n);
            let a_owned = a.to_owned();
            let b_owned = b.to_owned();
            let product = (k > 0)
                .then(|| gemm_with_panel_threshold(&a_owned, &b_owned, PanelThreshold::Generic));
            reference::panel_gemm_with_workspace(
                routes,
                &alpha,
                &a,
                &b,
                &beta,
                &mut out_parent.submat_mut(4..4 + m, 1..1 + n),
                &mut workspace,
            );
            for r in 0..m + 6 {
                for c in 0..n + 1 {
                    let old = before.get(r, c);
                    let expected = if (4..4 + m).contains(&r) && (1..1 + n).contains(&c) {
                        let p = product
                            .as_ref()
                            .map_or_else(|| zero.clone(), |p| p.get(r - 4, c - 1));
                        alpha.clone() * p + beta.clone() * old
                    } else {
                        old
                    };
                    assert_eq!(out_parent.get(r, c), expected, "{m}×{k}×{n} at ({r}, {c})");
                }
            }
        }
    }
}

#[test]
fn fused_update_on_strided_views_matches_generic() {
    fused_update_on_views(
        ConstQuotient::<2, P62Sq>::zero(),
        const_quotient(coordinate::<P62>),
    );
    let fq2 = |s: u64| Fq2Small::new(coordinate(s), coordinate(s + 1));
    fused_update_on_views(Fq6Small::zero(), |s| {
        Fq6Small::new(fq2(s), fq2(s + 2), fq2(s + 4))
    });
    let field = runtime_field(vec![Fp::<5>::new(1), Fp::new(1), Fp::new(0), Fp::new(1)]);
    fused_update_on_views(field.element(vec![]).unwrap(), runtime_element(&field, 3));
}

/// The per-cell view product on strided views against a cellwise schoolbook
/// sum: `out ← A B` and `out ← α A B + β out` with general scalars, cells
/// outside the destination view untouched. Every non-empty update reports the
/// tile site of the per-cell loop. An overwrite may run as a whole product,
/// so it reports that site on at least one shape.
fn per_cell_view_products<F: FiniteField>(zero: F, element: impl Fn(u64) -> F) {
    let shapes = SHAPES
        .into_iter()
        .flat_map(|k| [(1, 65), (63, 64), (64, 63), (65, 1), (k, k)].map(|(m, n)| (m, k, n)));
    let mut overwrites_per_cell = 0;
    for (m, k, n) in shapes {
        let alpha = element(11 + m as u64);
        let beta = element(13 + n as u64);
        let a_parent = matrix(m + 3, k + 5, 51, &zero, &element);
        let b_parent = matrix(k + 2, n + 4, 52, &zero, &element);
        let before = matrix(m + 6, n + 1, 53, &zero, &element);
        let a = a_parent.submat(2..2 + m, 3..3 + k);
        let b = b_parent.submat(1..1 + k, 4..4 + n);
        let product = |i: usize, j: usize| {
            (0..k).fold(zero.clone(), |acc, t| acc + a.get(i, t) * b.get(t, j))
        };
        let inside = |r: usize, c: usize| (4..4 + m).contains(&r) && (1..1 + n).contains(&c);
        let nonempty = m > 0 && k > 0 && n > 0;

        let mut fused = before.clone();
        let ((), observed) = observe_gemm(|| {
            gemm_axpy_into_view_with_panel_threshold(
                alpha.clone(),
                &a,
                &b,
                beta.clone(),
                fused.submat_mut(4..4 + m, 1..1 + n),
                PanelThreshold::Generic,
            );
        });
        let sites: Vec<_> = observed.tiles().into_iter().map(|t| t.site).collect();
        let expected_sites = [GemmTileSite::MatrixGemmAxpyIntoView];
        assert_eq!(
            sites,
            expected_sites[..usize::from(nonempty)],
            "{m}×{k}×{n}"
        );

        let mut written = before.clone();
        let ((), observed) = observe_gemm(|| {
            gemm_into_view_with_panel_threshold(
                &a,
                &b,
                written.submat_mut(4..4 + m, 1..1 + n),
                PanelThreshold::Generic,
            );
        });
        let sites: Vec<_> = observed.tiles().into_iter().map(|t| t.site).collect();
        if !sites.is_empty() {
            assert_eq!(sites, [GemmTileSite::MatrixGemmIntoView], "{m}×{k}×{n}");
            assert!(nonempty, "{m}×{k}×{n}");
            overwrites_per_cell += 1;
        }

        for r in 0..m + 6 {
            for c in 0..n + 1 {
                let old = before.get(r, c);
                let (update, overwrite) = if inside(r, c) {
                    let p = product(r - 4, c - 1);
                    (alpha.clone() * p.clone() + beta.clone() * old, p)
                } else {
                    (old.clone(), old)
                };
                assert_eq!(fused.get(r, c), update, "update {m}×{k}×{n} at ({r}, {c})");
                assert_eq!(written.get(r, c), overwrite, "{m}×{k}×{n} at ({r}, {c})");
            }
        }
    }
    assert!(overwrites_per_cell > 0);
}

#[test]
fn per_cell_view_products_match_the_cellwise_sum() {
    per_cell_view_products(
        ConstQuotient::<3, Gf251Cubed>::zero(),
        const_quotient(coordinate::<251>),
    );
    // Canonical Mersenne storage has no whole-product kernel.
    const M61: u64 = (1 << 61) - 1;
    per_cell_view_products(Fp::<M61>::zero(), coordinate::<M61>);
    let field = runtime_field(vec![Fp::<5>::new(1), Fp::new(1), Fp::new(0), Fp::new(1)]);
    per_cell_view_products(field.element(vec![]).unwrap(), runtime_element(&field, 3));
}

/// An overwrite over a prime field with packed `u16` buffers runs the
/// per-cell loop and matches the schoolbook sum.
#[test]
fn packed_prime_overwrite_runs_the_per_cell_loop() {
    const P: u64 = 65521;
    let zero = Fp::<P>::zero();
    for (m, k, n) in [(1, 65, 1), (15, 15, 15)] {
        let a = matrix(m, k, 61, &zero, &coordinate::<P>);
        let b = matrix(k, n, 62, &zero, &coordinate::<P>);
        let mut out = matrix(m, n, 63, &zero, &coordinate::<P>);
        let ((), observed) = observe_gemm(|| {
            gemm_into_view_with_panel_threshold(
                &a,
                &b,
                out.submat_mut(.., ..),
                PanelThreshold::Structural,
            );
        });
        let sites: Vec<_> = observed.tiles().into_iter().map(|t| t.site).collect();
        assert_eq!(sites, [GemmTileSite::MatrixGemmIntoView], "{m}×{k}×{n}");
        assert_eq!(out, prime_schoolbook(&a, &b), "{m}×{k}×{n}");
    }
}

fn panic_message(run: impl FnOnce()) -> String {
    let payload = catch_unwind(AssertUnwindSafe(run)).expect_err("the product panics");
    payload
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| payload.downcast_ref::<&str>().map(|s| (*s).to_owned()))
        .unwrap_or_default()
}

/// Runtime-context checks and the empty-shape semantics of `QuotientElement`
/// are those of the generic route.
#[test]
fn runtime_context_checks_match_generic() {
    let field = runtime_field(vec![Fp::<5>::new(1), Fp::new(1), Fp::new(0), Fp::new(1)]);
    let other = runtime_field(vec![Fp::<5>::new(1), Fp::new(2), Fp::new(0), Fp::new(1)]);
    assert_ne!(
        field.element(vec![]).unwrap().field_id(),
        other.element(vec![]).unwrap().field_id()
    );
    let zero = field.element(vec![]).unwrap();
    let element = runtime_element(&field, 3);
    let foreign = runtime_element(&other, 3);
    for (row, col, in_b) in [(0, 0, false), (3, 2, false), (2, 4, true)] {
        let mut a = matrix(4, 3, 31, &zero, &element);
        let mut b = matrix(3, 5, 32, &zero, &element);
        if in_b {
            b.set(row, col, foreign(7));
        } else {
            a.set(row, col, foreign(7));
        }
        let generic = panic_message(|| {
            gemm_with_panel_threshold(&a, &b, PanelThreshold::Generic);
        });
        for threshold in [PanelThreshold::MinVolume(0), PanelThreshold::Karatsuba] {
            let panels = panic_message(|| {
                gemm_with_panel_threshold(&a, &b, threshold);
            });
            assert_eq!(panels, generic);
        }
        assert!(generic.contains("one algebraic field"), "{generic}");
    }
    // An `m×0 · 0×n` runtime-context product has no element to take a zero
    // from, so both routes panic alike.
    let a = matrix(3, 0, 33, &zero, &element);
    let b = matrix(0, 4, 34, &zero, &element);
    let generic = panic_message(|| {
        gemm_with_panel_threshold(&a, &b, PanelThreshold::Generic);
    });
    let panels = panic_message(|| {
        gemm_with_panel_threshold(&a, &b, PanelThreshold::MinVolume(0));
    });
    assert_eq!(panels, generic);
    assert!(generic.contains("ambiguous"), "{generic}");
    for (m, k, n) in [(0, 0, 0), (0, 3, 4), (3, 4, 0), (0, 0, 4), (3, 0, 0)] {
        let a = matrix(m, k, 35, &zero, &element);
        let b = matrix(k, n, 36, &zero, &element);
        assert_eq!(
            gemm_with_panel_threshold(&a, &b, PanelThreshold::MinVolume(0)),
            gemm_with_panel_threshold(&a, &b, PanelThreshold::Generic)
        );
    }
}

/// Mismatched runtime fields panic on the panel route exactly as on the
/// generic fused route, whatever the scalars: a foreign `alpha` of one or
/// zero, a foreign `beta`, or a foreign operand under `alpha = 0`.
#[test]
fn mismatched_scalars_panic_as_on_the_generic_route() {
    let field = runtime_field(vec![Fp::<5>::new(1), Fp::new(1), Fp::new(0), Fp::new(1)]);
    let other = runtime_field(vec![Fp::<5>::new(1), Fp::new(2), Fp::new(0), Fp::new(1)]);
    let zero = field.element(vec![]).unwrap();
    let one = zero.one_like();
    let foreign_zero = other.element(vec![]).unwrap();
    let foreign_one = foreign_zero.one_like();
    let element = runtime_element(&field, 3);
    type E = QuotientElement<Fp<5>>;
    let generic =
        |alpha: E, a: &FieldMatrix<E>, b: &FieldMatrix<E>, beta: E, out: &mut FieldMatrix<E>| {
            gemm_axpy_into_view_with_panel_threshold(
                alpha,
                &a.submat(.., ..),
                &b.submat(.., ..),
                beta,
                out.submat_mut(.., ..),
                PanelThreshold::Structural,
            );
        };
    let cases = [
        (foreign_one.clone(), zero.clone(), false),
        (foreign_zero.clone(), one.clone(), false),
        (one.clone(), foreign_zero.clone(), false),
        (foreign_one.clone(), foreign_zero.clone(), false),
        (zero.clone(), zero.clone(), true),
        (one.clone(), zero.clone(), true),
    ];
    for (alpha, beta, foreign_operand) in cases {
        let mut a = matrix(3, 4, 41, &zero, &element);
        let b = matrix(4, 2, 42, &zero, &element);
        if foreign_operand {
            a.set(1, 2, runtime_element(&other, 3)(9));
        }
        let out = matrix(3, 2, 43, &zero, &element);
        let generic_message = panic_message(|| {
            let mut out = out.clone();
            generic(alpha.clone(), &a, &b, beta.clone(), &mut out);
        });
        let panel_message = panic_message(|| {
            let mut out = out.clone();
            panel_gemm(
                &alpha,
                &a.submat(.., ..),
                &b.submat(.., ..),
                &beta,
                &mut out.submat_mut(.., ..),
                &mut PanelWorkspace::new(),
            );
        });
        assert_eq!(panel_message, generic_message);
        assert!(
            generic_message.contains("one algebraic field"),
            "{generic_message}"
        );
    }
}

#[test]
fn from_coefficients_requires_the_relative_degree() {
    let field = runtime_field(vec![Fp::<5>::new(1), Fp::new(1), Fp::new(0), Fp::new(1)]);
    let zero = field.element(vec![]).unwrap();
    let coefficients = [Fp::new(1), Fp::new(2), Fp::new(3), Fp::new(4)];
    for len in [0, 2, 4] {
        let message = panic_message(|| {
            QuotientElement::from_coefficients_unchecked(&zero, &coefficients[..len]);
        });
        assert!(message.contains("coefficient count"), "{message}");
    }
    let c = QuotientElement::from_coefficients_unchecked(&zero, &coefficients[..3]);
    assert_eq!(c.coefficients(), &coefficients[..3]);
    let short = panic_message(|| {
        ConstQuotient::<2, Gf49A>::from_coefficients_unchecked(
            &ConstQuotient::zero(),
            &[Fp::new(1)],
        );
    });
    assert!(short.contains("takes 2 coefficients"), "{short}");
    let long = panic_message(|| {
        Gf49Tower::from_coefficients_unchecked(&Gf49Tower::zero(), &[Fp::new(1); 3]);
    });
    assert!(long.contains("takes 2 coefficients"), "{long}");
    let cubic = panic_message(|| {
        Fq3Fp31Beta11::from_coefficients_unchecked(&Fq3Fp31Beta11::zero(), &[Fp::new(1); 2]);
    });
    assert!(cubic.contains("takes 3 coefficients"), "{cubic}");
}

/// Both algorithms use the same owned-product oracle and observer contract.
fn algorithm_conformance<F: PanelCarrier>(zero: F, element: impl Fn(u64) -> F) {
    algorithm_conformance_under(Routes::AUTOMATIC, zero, element);
}
fn algorithm_conformance_under<F: PanelCarrier>(
    routes: Routes,
    zero: F,
    element: impl Fn(u64) -> F,
) {
    let d = zero.relative_degree();
    let a = matrix(3, 7, 71, &zero, &element);
    let b = matrix(7, 5, 72, &zero, &element);
    let generic = gemm_with_panel_threshold(&a, &b, PanelThreshold::Generic);
    for (threshold, algorithm, count) in [
        (
            PanelThreshold::Karatsuba,
            PanelAlgorithm::Karatsuba,
            base_product_count(d),
        ),
        (
            PanelThreshold::EvaluationInterpolation,
            PanelAlgorithm::EvaluationInterpolation,
            2 * d - 1,
        ),
    ] {
        reset_panel_observation();
        assert_eq!(reference::panel_gemm(routes, &a, &b, threshold), generic);
        let expected = panel_products::expected_route(routes, &zero, threshold, (3, 7, 5));
        assert!(matches!(
            expected,
            PanelRoute::Panels { base_products, algorithm: actual, .. }
                if base_products == count && actual == algorithm
        ));
        assert_eq!(last_panel_observation(), Some(expected));
        assert_eq!(
            reference::panel_route(routes, &zero, 3, 7, 5, threshold),
            expected
        );
    }
}

#[test]
fn both_algorithms_share_the_panel_contract() {
    #[cfg(feature = "parallel")]
    panel_products::each_pool(check_panel_algorithms);
    #[cfg(not(feature = "parallel"))]
    check_panel_algorithms();
}

fn check_panel_algorithms() {
    algorithm_conformance(Fq3Fp31Beta11::zero(), |s| {
        Fq3Fp31Beta11::new(coordinate(s), coordinate(s + 1), coordinate(s + 2))
    });
    algorithm_conformance(
        ConstQuotient::<3, Gf343>::zero(),
        const_quotient(coordinate::<7>),
    );
    algorithm_conformance(
        ConstQuotient::<4, P62Fourth>::zero(),
        const_quotient(coordinate::<P62>),
    );
    algorithm_conformance(Gf49Tower::zero(), |s| {
        Gf49Tower::new(coordinate(s), coordinate(s + 1))
    });
    algorithm_conformance(
        ConstQuotient::<1, Gf7Linear>::zero(),
        const_quotient(coordinate::<7>),
    );
    let field = runtime_field(vec![Fp::<5>::new(1), Fp::new(1), Fp::new(0), Fp::new(1)]);
    algorithm_conformance(field.element(vec![]).unwrap(), runtime_element(&field, 3));
    let fq2 = |s: u64| Fq2Small::new(coordinate(s), coordinate(s + 1));
    assert_ne!(Fq6Small::zero().modulus_coefficient(0).c1(), Fp::new(0));
    algorithm_conformance(Fq6Small::zero(), |s| {
        Fq6Small::new(fq2(s), fq2(s + 2), fq2(s + 4))
    });
}

#[test]
fn insufficient_prime_points_keep_karatsuba_and_reject_forced_evaluation() {
    let zero = ConstQuotient::<5, Gf243>::zero();
    assert_eq!(
        panel_route(&zero, 3, 7, 5, PanelThreshold::MinVolume(0)),
        PanelRoute::Panels {
            relative_degree: 5,
            concurrent: false,
            base_products: 15,
            algorithm: PanelAlgorithm::Karatsuba,
            compact: false,
        }
    );
    assert!(
        catch_unwind(|| panel_route(&zero, 3, 7, 5, PanelThreshold::EvaluationInterpolation))
            .is_err()
    );
    let a = matrix(3, 7, 1, &zero, &const_quotient(coordinate::<3>));
    let b = matrix(7, 5, 2, &zero, &const_quotient(coordinate::<3>));
    assert_eq!(
        gemm_with_panel_threshold(&a, &b, PanelThreshold::Karatsuba),
        gemm_with_panel_threshold(&a, &b, PanelThreshold::Generic)
    );
}

#[cfg(feature = "parallel")]
#[test]
fn recursive_karatsuba_grain_tracks_private_l2() {
    let grain = (gf2_core::tuning::host_caches().l2 / std::mem::size_of::<Fp<3>>()).max(1);
    let zero = ConstQuotient::<5, Gf243>::zero();
    panel_products::each_pool(|| {
        for m in [grain - 1, grain, grain + 1] {
            // A single inner element occupies one chunk at every lane width.
            let expected = rayon::current_num_threads() > 1 && m >= grain;
            assert_eq!(
                matches!(
                    panel_route(&zero, m, 1, 1, PanelThreshold::Karatsuba),
                    PanelRoute::Panels {
                        concurrent: true,
                        ..
                    }
                ),
                expected
            );
        }
    });
}

#[test]
fn cubic_comparison_modulus_matches_generic() {
    conformance(
        ConstQuotient::<3, Gf343>::zero(),
        const_quotient(coordinate::<7>),
        true,
    );
}

#[test]
fn quadratic_comparison_moduli_match_generic() {
    conformance(
        ConstQuotient::<2, Gf961>::zero(),
        const_quotient(coordinate::<31>),
        true,
    );
    conformance(
        ConstQuotient::<2, M31Sq>::zero(),
        const_quotient(coordinate::<M31>),
        true,
    );
}

#[test]
fn signed_towers_and_runtime_quotients_match_generic() {
    conformance(
        Fq2Fp7NegOne::zero(),
        |s| Fq2Fp7NegOne::new(coordinate(s), coordinate(s + 1)),
        true,
    );
    let field = runtime_field(vec![Fp::<7>::new(1), Fp::new(0), Fp::new(1)]);
    conformance(
        field.element(vec![]).unwrap(),
        runtime_element(&field, 2),
        false,
    );
}

#[test]
fn characteristic_two_supplies_exactly_two_finite_points() {
    let [a, b] = carriers::binary_product();
    let oracle = gemm_with_panel_threshold(&a, &b, PanelThreshold::Generic);
    let general = Routes::AUTOMATIC.with_karatsuba_fold(KaratsubaFold::General);
    assert_eq!(gemm(&a, &b), oracle);
    assert_eq!(general.on(&a) * &b, oracle);
    algorithm_conformance(
        ConstQuotient::<2, Gf4>::zero(),
        const_quotient(coordinate::<2>),
    );
    conformance(
        ConstQuotient::<2, Gf4>::zero(),
        const_quotient(coordinate::<2>),
        true,
    );
}

/// One workspace serves the runtime fields of one element type in turn, across
/// shapes and both algorithms, with the generic route's results.
fn held_workspace_serves<F: PanelCarrier>(fields: &[(F, &dyn Fn(u64) -> F)]) {
    let mut workspace = PanelWorkspace::new();
    for algorithm in [
        PanelAlgorithm::EvaluationInterpolation,
        PanelAlgorithm::Karatsuba,
    ] {
        workspace.set_algorithm(Some(algorithm));
        for (m, k, n) in [(3, 7, 5), (65, 64, 63), (3, 7, 5), (1, 65, 2)] {
            for (zero, element) in fields.iter().chain(&fields[..1]) {
                let a = matrix(m, k, 81, zero, element);
                let b = matrix(k, n, 82, zero, element);
                let mut got = FieldMatrix::new(m, n, zero.clone());
                panel_gemm(
                    &zero.one_like(),
                    &a,
                    &b,
                    zero,
                    &mut got.submat_mut(.., ..),
                    &mut workspace,
                );
                assert_eq!(
                    got,
                    gemm_with_panel_threshold(&a, &b, PanelThreshold::Generic),
                    "{algorithm:?} {m}×{k}×{n}"
                );
                // Equality ignores the policy each coefficient carries.
                let policy = FiniteField::resource_policy(zero.coefficient(0));
                for cell in (0..m * n).map(|cell| got.get(cell / n, cell % n)) {
                    for i in 0..cell.relative_degree() {
                        let got = FiniteField::resource_policy(cell.coefficient(i));
                        assert!(got == policy, "{algorithm:?} {m}×{k}×{n}: {got:?}");
                    }
                }
            }
        }
    }
}

/// The evaluation plan of one modulus follows the policy of its base.
#[test]
fn reused_workspace_tracks_policy_changes() {
    use gf2_core::field::resources::ResourcePolicy;
    use gf2_core::gf2m::Gf2mField;

    let [first, second] = [ResourcePolicy::Prohibit, ResourcePolicy::Ordinary].map(|policy| {
        let base = Gf2mField::new(2, 0b111).with_resources(policy);
        // x^2 + x + w, without a root in GF(4).
        let modulus = vec![base.element(2), base.one(), base.one()];
        let field = QuotientField::new(base.zero(), FieldPoly::new(modulus)).unwrap();
        let zero = field.element(vec![]).unwrap();
        let element = move |x: u64| {
            field
                .element(vec![base.element(mix(x) & 3), base.element(mix(!x) & 3)])
                .unwrap()
        };
        (zero, element)
    });
    held_workspace_serves(&[(first.0, &first.1), (second.0, &second.1)]);
}

#[test]
fn reused_workspace_tracks_runtime_modulus_changes() {
    let first = runtime_field(vec![Fp::<5>::new(1), Fp::new(1), Fp::new(0), Fp::new(1)]);
    let second = runtime_field(vec![Fp::<5>::new(1), Fp::new(2), Fp::new(0), Fp::new(1)]);
    held_workspace_serves(&[
        (first.element(vec![]).unwrap(), &runtime_element(&first, 3)),
        (
            second.element(vec![]).unwrap(),
            &runtime_element(&second, 3),
        ),
    ]);
}

/// The base products of the two binary bases draw different buffers of the
/// scratch type their element type shares.
#[test]
fn reused_workspace_tracks_binary_base_changes() {
    use gf2_core::gf2m::Gf2mField;

    let [first, second] = [(8, 0x11b), (12, 0x1053)].map(|(m, modulus)| {
        let base = Gf2mField::new(m, modulus);
        // The first irreducible x^2 + x + c.
        let field = (1..)
            .find_map(|c| {
                let modulus = vec![base.element(c), base.one(), base.one()];
                QuotientField::new(base.zero(), FieldPoly::new(modulus)).ok()
            })
            .unwrap();
        let zero = field.element(vec![]).unwrap();
        let element = move |x: u64| {
            let mask = (1 << m) - 1;
            field
                .element(vec![
                    base.element(mix(x) & mask),
                    base.element(mix(!x) & mask),
                ])
                .unwrap()
        };
        (zero, element)
    });
    held_workspace_serves(&[(first.0, &first.1), (second.0, &second.1)]);
}

#[path = "support/core_tuning.rs"]
mod support;

struct Linear;
impl ConstQuotientConfig<1> for Linear {
    type BaseField = Fp<P62>;
    const MODULUS: [Fp<P62>; 1] = [Fp::new(4)];
}
struct NestedLinear;
impl ConstQuotientConfig<1> for NestedLinear {
    type BaseField = QuadraticExt<WideTower>;
    const MODULUS: [Self::BaseField; 1] = [QuadraticExt::new(Fp::new(4), Fp::new(0))];
}

#[cfg(feature = "parallel")]
fn evaluation_boundary_conformance<F: PanelCarrier + Send + Sync>(
    zero: F,
    element: impl Fn(u64) -> F,
    empty_inner: bool,
    serial: &rayon::ThreadPool,
    parallel: &rayon::ThreadPool,
) {
    use gf2_core::field::panel_gemm::last_panel_evaluation_parallel;

    for m in SHAPES {
        for k in SHAPES {
            for n in SHAPES {
                if k == 0 && m > 0 && n > 0 && !empty_inner {
                    continue;
                }
                let a = matrix(m, k, 91, &zero, &element);
                let b = matrix(k, n, 92, &zero, &element);
                let reference = gemm_with_panel_threshold(&a, &b, PanelThreshold::Generic);
                let check = |parallel| {
                    reset_panel_observation();
                    let result = reference::panel_gemm(
                        Routes::AUTOMATIC.with_panel_schedule(
                            reference::PanelSchedule::AUTOMATIC.with_min_transform_bytes(exact(1)),
                        ),
                        &a,
                        &b,
                        PanelThreshold::EvaluationInterpolation,
                    );
                    let expected = (m > 0 && k > 0 && n > 0).then_some(parallel);
                    assert_eq!(last_panel_evaluation_parallel(), expected, "{m}×{k}×{n}");
                    result
                };
                let serial = serial.install(|| check(false));
                let parallel = parallel.install(|| check(true));
                assert_eq!(parallel, serial, "{m}×{k}×{n}");
                assert_eq!(parallel, reference, "{m}×{k}×{n}");
            }
        }
    }
}

#[cfg(feature = "parallel")]
fn check_forced_parallel_evaluation() {
    let pool = |workers| {
        rayon::ThreadPoolBuilder::new()
            .num_threads(workers)
            .build()
            .unwrap()
    };
    let (serial, parallel) = (pool(1), pool(3));
    evaluation_boundary_conformance(
        QuadraticExt::<WideTower>::zero(),
        |s| QuadraticExt::new(coordinate(s), coordinate(s + 1)),
        true,
        &serial,
        &parallel,
    );
    evaluation_boundary_conformance(
        CubicExt::<WideCubic>::zero(),
        |s| CubicExt::new(coordinate(s), coordinate(s + 1), coordinate(s + 2)),
        true,
        &serial,
        &parallel,
    );
    evaluation_boundary_conformance(
        ConstQuotient::<3, Gf343>::zero(),
        const_quotient(coordinate::<7>),
        true,
        &serial,
        &parallel,
    );
    evaluation_boundary_conformance(
        ConstQuotient::<4, P62Fourth>::zero(),
        const_quotient(coordinate::<P62>),
        true,
        &serial,
        &parallel,
    );
    let field = runtime_field(vec![Fp::<5>::new(1), Fp::new(1), Fp::new(0), Fp::new(1)]);
    evaluation_boundary_conformance(
        field.element(vec![]).unwrap(),
        runtime_element(&field, 3),
        false,
        &serial,
        &parallel,
    );
    let field = runtime_field([P62Fourth::MODULUS.as_slice(), &[Fp::one()]].concat());
    evaluation_boundary_conformance(
        field.element(vec![]).unwrap(),
        runtime_element(&field, 4),
        false,
        &serial,
        &parallel,
    );
}

#[cfg(feature = "parallel")]
mod forced_evaluation {
    use super::*;

    support::fresh_tuning_test!(forced_parallel_evaluation_boundaries, {
        check_forced_parallel_evaluation();
    });
}

/// Every wide carrier the forced 62-bit base routes reach, through the shared
/// suite at every boundary shape.
fn wide_tower_boundaries(routes: Routes) {
    conformance_under(
        routes,
        QuadraticExt::<WideTower>::zero(),
        |s| QuadraticExt::new(coordinate(s), coordinate(s + 1)),
        true,
    );
    conformance_under(
        routes,
        CubicExt::<WideCubic>::zero(),
        |s| CubicExt::new(coordinate(s), coordinate(s + 1), coordinate(s + 2)),
        true,
    );
}

fn wide_quotient_boundaries(routes: Routes) {
    conformance_under(
        routes,
        ConstQuotient::<1, Linear>::zero(),
        const_quotient(coordinate::<P62>),
        true,
    );
    conformance_under(
        routes,
        ConstQuotient::<1, NestedLinear>::zero(),
        const_quotient(|s| QuadraticExt::new(coordinate(s), coordinate(s + 1))),
        true,
    );
    let field = runtime_field(vec![Fp::<P62>::new(2), Fp::new(1), Fp::new(1)]);
    conformance_under(
        routes,
        field.element(vec![]).unwrap(),
        runtime_element(&field, 2),
        false,
    );
}

fn wide_extension_cases(routes: Routes) {
    evaluation_lane_width_under(routes);
    let sq = const_quotient::<2, P62Sq>(coordinate::<P62>);
    let fourth = const_quotient::<4, P62Fourth>(coordinate::<P62>);
    fused_update_on_views_under(routes, sq(0).zero_like(), &sq);
    fused_update_on_views_under(routes, fourth(0).zero_like(), &fourth);

    let check = || {
        let ((), _observed) = observe_gemm(|| {
            algorithm_conformance_under(routes, sq(0).zero_like(), &sq);
            algorithm_conformance_under(routes, fourth(0).zero_like(), &fourth);
        });
        #[cfg(feature = "simd")]
        {
            use gf2_core::gfp::simd_ops::PrimeGemmRoute;
            let route = reference::prime_gemm_route::<Fp<P62>>(routes, 3, 7, 5);
            assert_eq!(
                _observed.prime_route(),
                (route == PrimeGemmRoute::Digits(3)).then_some(route)
            );
        }
        algorithm_conformance_under(routes, QuadraticExt::<WideTower>::zero(), |s| {
            QuadraticExt::new(coordinate(s), coordinate(s + 1))
        });
        algorithm_conformance_under(
            routes,
            ConstQuotient::<1, Linear>::zero(),
            const_quotient(coordinate::<P62>),
        );
        algorithm_conformance_under(
            routes,
            ConstQuotient::<1, NestedLinear>::zero(),
            const_quotient(|s| QuadraticExt::new(coordinate(s), coordinate(s + 1))),
        );
        let field = runtime_field(vec![Fp::<P62>::new(2), Fp::new(1), Fp::new(1)]);
        algorithm_conformance_under(
            routes,
            field.element(vec![]).unwrap(),
            runtime_element(&field, 2),
        );
    };
    #[cfg(feature = "parallel")]
    panel_products::each_pool(check);
    #[cfg(not(feature = "parallel"))]
    check();
}

fn wide_base_dispatch(routes: Routes, force_digits: bool) {
    prime_gemm_under::<65_537>(routes);
    prime_gemm_under::<16_777_213>(routes);
    prime_gemm_under::<4_294_967_279>(routes);
    prime_gemm_under::<2_147_483_629>(routes);
    prime_gemm_under::<4_294_967_291>(routes);
    prime_gemm_under::<P62>(routes);
    prime_gemm_under::<{ (1 << 63) - 25 }>(routes);

    type F = Fp<P62>;
    let half = 1 << 20;
    let pair_tie = (half - 1) * (2 * half) + half;
    let r = F::new(((1u128 << 64) % u128::from(P62)) as u64);
    let tied = F::new(pair_tie) * r.inv().unwrap();
    for k in [1, 63, 64, 65, 2047, 2048, 2049] {
        let a = FieldMatrix::new(1, k, tied);
        let mut b = FieldMatrix::new(k, 5, tied);
        for i in 0..k {
            b.set(i, 1, -b.get(i, 0));
            b.set(i, 4, F::zero());
            if i % 2 == 1 {
                b.set(i, 2, -b.get(i, 0));
            }
            if i != 0 {
                b.set(i, 3, F::zero());
            }
        }
        let (got, _observed) = observe_gemm(|| reference::gemm(routes, &a, &b));
        let term = a.get(0, 0) * b.get(0, 0);
        let sum = term * F::new(k as u64);
        assert_eq!(
            got.row(0),
            &[sum, -sum, term * F::new(k as u64 & 1), term, F::zero()]
        );
        let accelerated = cfg!(feature = "simd")
            && gf2_kernels_simd::fp_medium_f64::detect().is_some()
            && force_digits;
        assert_eq!(
            F::gemm_capability(routes, 1, k, b.cols()).classical,
            accelerated
        );
        #[cfg(feature = "simd")]
        {
            use gf2_core::gfp::simd_ops::PrimeGemmRoute;
            let route = PrimeGemmRoute::Digits(if k > 2048 { 4 } else { 3 });
            assert_eq!(_observed.prime_route(), accelerated.then_some(route));
            assert_eq!(
                reference::prime_gemm_route::<Fp<P62>>(routes, 1, k, b.cols()) == route,
                accelerated
            );
        }
        if !accelerated {
            // With the exact route unavailable the portable Montgomery hook
            // still accepts this dot and overwrites a nonzero destination.
            let mut part = Default::default();
            for lend in [false, true] {
                let mut out = [F::one()];
                assert!(F::try_simd_gemm_classical(
                    routes,
                    a.row(0),
                    a.row(0),
                    1,
                    k,
                    1,
                    &mut out,
                    lend.then_some(&mut part)
                ));
                assert_eq!(out, [sum]);
            }
        }
    }
}

#[cfg(all(feature = "simd", feature = "parallel"))]
fn observation_excludes_a_sibling_run_while_waiting() {
    // One worker: the waiting call's yield runs the joined sibling on its thread.
    let zero = Fp::<251>::zero();
    let a = matrix(4, 64, 0x251a, &zero, &coordinate::<251>);
    let b = matrix(64, 512, 0x251b, &zero, &coordinate::<251>);
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(1)
        .build()
        .unwrap();
    let ((yielded, waiting), (_, sibling)) = pool.install(|| {
        rayon::join(
            || observe_gemm(rayon::yield_now),
            || observe_gemm(|| gemm(&a, &b)),
        )
    });
    assert_eq!(yielded, Some(rayon::Yield::Executed));
    assert!(sibling.prime_route().is_some());
    assert!(waiting.prime_route().is_none() && waiting.tiles().is_empty());
}

#[cfg(all(feature = "simd", feature = "parallel"))]
fn wide_batch_dispatch(explicit_cutoff: bool) {
    use gf2_core::field::panel_gemm::PanelProduct;
    use gf2_core::gfp::simd_ops::PrimeGemmRoute;
    use gf2_core::reference::parallel_base_products;

    type F = Fp<P62>;
    let l2 = tuning::host_caches().l2;
    let tile_width = tuning::ExactTile::default().shape().1;
    // Use the largest legal inner dimension that puts a full tile at L2 equality.
    let words = l2 / size_of::<F>();
    let digit_width = ((P62 - 1).ilog2() + 1).div_ceil(3);
    let max_k = 1 << (f64::MANTISSA_DIGITS - 2 * digit_width);
    let Some(k) = (1..=max_k)
        .rev()
        .find(|&k| l2.is_multiple_of(size_of::<F>() * k) && words / k > tile_width)
    else {
        return;
    };
    let side = words / k;
    let routes = if explicit_cutoff {
        panel_products::wide(MontgomeryKernel::Admit(exact(l2)))
    } else {
        Routes::AUTOMATIC
    };
    let isa = gf2_kernels_simd::fp_medium_f64::detect().is_some();
    let minus_one = F::new(P62 - 1);
    for (workers, pairs) in [(1, 3), (2, 3), (3, 3), (3, 2)] {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(workers)
            .build()
            .unwrap();
        for n in [side - 1, side, side + 1] {
            let a = FieldMatrix::new(side + 1, k, minus_one);
            let b = FieldMatrix::new(k, n, minus_one);
            let expected_product = FieldMatrix::new(a.rows(), n, F::new(k as u64));
            let standalone_exact = isa && n >= side;
            let (product, observed) = observe_gemm(|| reference::gemm(routes, &a, &b));
            assert_eq!(product, expected_product);
            assert_eq!(
                observed.prime_route(),
                standalone_exact.then_some(PrimeGemmRoute::Digits(3))
            );
            assert_eq!(
                reference::prime_gemm_route::<Fp<P62>>(routes, a.rows(), k, n)
                    == PrimeGemmRoute::Digits(3),
                standalone_exact
            );
            assert_eq!(
                F::gemm_capability(routes, a.rows(), k, n).classical,
                standalone_exact
            );

            let mut submitted: Vec<_> = (0..pairs).map(|_| PanelProduct::new(&a, &b)).collect();
            let batch_exact = standalone_exact
                && (explicit_cutoff || workers == 1 || workers >= pairs || n > side);
            let (products, observed) = pool.install(|| {
                observe_gemm(|| parallel_base_products(routes, &mut submitted, true, None))
            });
            assert_eq!(products, vec![expected_product; pairs]);
            assert_eq!(
                observed.prime_route(),
                batch_exact.then_some(PrimeGemmRoute::Digits(3)),
                "{workers} workers, {pairs} pairs, {n} columns with equality at {side}"
            );
            pool.broadcast(|_| {
                assert_eq!(
                    reference::prime_gemm_route::<Fp<P62>>(routes, a.rows(), k, n)
                        == PrimeGemmRoute::Digits(3),
                    standalone_exact
                );
            });
        }
    }
}

support::fresh_tuning_test!(
    conservative_owned_products,
    {
        tuning::install(support::prepared_core(CoreTuning::from_selectors(
            CoreSelectors::CONSERVATIVE,
        )))
        .unwrap();
        scoped_general_fold_matches_signed_product();
        characteristic_two_supplies_exactly_two_finite_points();
        forced_byte_register_block_matches_schoolbook();
    },
    zero_retention_matches_generic,
    {
        let mut selectors = CoreSelectors::CONSERVATIVE;
        selectors.gemm = selectors.gemm.with_panel_workspace_retention_bytes(Some(0));
        tuning::install(support::prepared_core(CoreTuning::from_selectors(
            selectors,
        )))
        .unwrap();
        cold_warm_recursive_karatsuba();
    },
    gf251_auto_product_conformance,
    {
        gf251_product_conformance();
    },
    gf251_forced_skinny_matches_canonical_and_schoolbook,
    {
        gf251_forced_skinny_products();
    },
    byte_pack_tile_override_matches_schoolbook,
    {
        byte_lane_tiles(Routes::AUTOMATIC.with_transpose_tile(exact(7)));
    },
    byte_row_panel_gemm_one_group,
    {
        check_byte_row_panel_gemm_override(1, 1);
    },
    byte_row_panel_gemm_partial_block,
    {
        check_byte_row_panel_gemm_override(13, 12);
    },
    byte_row_panel_gemm_below_block,
    {
        check_byte_row_panel_gemm_override(128, 128);
    },
    prime_product_plus_matches_two_step,
    {
        prime_product_plus_boundaries::<3>();
        prime_product_plus_boundaries::<5>();
        prime_product_plus_boundaries::<7>();
        prime_product_plus_boundaries::<17>();
        prime_product_plus_boundaries::<31>();
        prime_product_plus_boundaries::<127>();
        prime_product_plus_boundaries::<241>();
        prime_product_plus_boundaries::<257>();
        prime_product_plus_boundaries::<32749>();
        prime_product_plus_boundaries::<65521>();
        prime_product_plus_boundaries::<65537>();
        prime_product_plus_boundaries::<M31>();
        prime_product_plus_boundaries::<P62>();
    },
    mersenne31_auto_matches_schoolbook,
    {
        #[cfg(feature = "tuning-profile")]
        {
            // An unrelated installed workspace limit leaves skinny admission automatic.
            let profile =
                support::prepared_core_json(r#"{"gemm":{"panel_workspace_retention_bytes":3}}"#)
                    .unwrap();
            tuning::install(profile).unwrap();
        }
        mersenne31_gemm_boundaries(admit_skinny, None, None, None);
    },
    mersenne31_forced_matches_schoolbook,
    {
        mersenne31_gemm_boundaries(forced_skinny, None, None, None);
    },
    mersenne31_streamed_matches_schoolbook,
    {
        mersenne31_gemm_boundaries(forced_skinny, std::num::NonZeroUsize::new(32), None, None);
    },
    mersenne31_streamed_small_slabs_match_schoolbook,
    {
        // An eight-deep slab fits both budgets, so k = 65 streams several slabs.
        mersenne31_gemm_boundaries(
            forced_skinny,
            std::num::NonZeroUsize::new(256),
            Some(512),
            None,
        );
    },
    mersenne31_slab_budget_limits_forced_route,
    {
        // A short depth fits, while a full fold group exceeds the slab budget.
        mersenne31_gemm_boundaries(forced_skinny, None, Some(256), None);
    },
    mersenne31_baseline_matches_schoolbook,
    {
        mersenne31_gemm_boundaries(|_, _| SkinnyOutput::Baseline, None, None, None);
    },
    mersenne31_auto_blocks_panels_and_depth,
    {
        mersenne31_gemm_boundaries(
            admit_skinny,
            std::num::NonZeroUsize::new(512),
            Some(512),
            None,
        );
    },
    mersenne31_auto_respects_explicit_width,
    {
        mersenne31_gemm_boundaries(admit_skinny, None, None, Some(16));
    },
    mersenne31_forced_substrip_panels,
    {
        mersenne31_gemm_boundaries(forced_skinny, None, None, Some(3));
    },
    mersenne31_forced_requires_one_packed_row,
    {
        mersenne31_gemm_boundaries(forced_skinny, std::num::NonZeroUsize::new(31), None, None);
    },
    mersenne31_auto_respects_budget,
    {
        mersenne31_gemm_boundaries(admit_skinny, std::num::NonZeroUsize::new(127), None, None);
    },
    structural_wide_batch_dispatch,
    {
        #[cfg(all(feature = "simd", feature = "parallel"))]
        wide_batch_dispatch(false);
    },
    explicit_wide_batch_dispatch,
    {
        #[cfg(all(feature = "simd", feature = "parallel"))]
        wide_batch_dispatch(true);
    },
    observation_excludes_sibling_run_while_waiting,
    {
        #[cfg(all(feature = "simd", feature = "parallel"))]
        observation_excludes_a_sibling_run_while_waiting();
    },
    forced_digit_quadratic_boundaries,
    {
        let routes = panel_products::wide(MontgomeryKernel::Digits);
        montgomery_prime_base_matches_generic_under(routes);
    },
    forced_digit_quartic_boundaries,
    {
        let routes = panel_products::wide(MontgomeryKernel::Digits);
        recursive_karatsuba_degree_matches_generic_under(routes);
    },
    forced_digit_panel_products,
    {
        let routes = panel_products::wide(MontgomeryKernel::Digits);
        wide_base_dispatch(routes, true);
        wide_extension_cases(routes);
    },
    forced_digit_wide_tower_boundaries,
    {
        let routes = panel_products::wide(MontgomeryKernel::Digits);
        wide_tower_boundaries(routes);
    },
    forced_digit_wide_quotient_boundaries,
    {
        let routes = panel_products::wide(MontgomeryKernel::Digits);
        wide_quotient_boundaries(routes);
    },
    forced_integer_panel_products,
    {
        let routes = panel_products::wide(MontgomeryKernel::Integer);
        wide_base_dispatch(routes, false);
        wide_extension_cases(routes);
    }
);

/// $x^3 + x + 1$ over $\mathbb{F}_5$: `p = 2d − 1` supplies the `2d − 2` points.
struct Gf125;
impl ConstQuotientConfig<3> for Gf125 {
    type BaseField = Fp<5>;
    const MODULUS: [Fp<5>; 3] = [Fp::new(1), Fp::new(1), Fp::new(0)];
}

/// $x^3 + 2x + 1$ over $\mathbb{F}_3$: `p = 2d − 3` falls one point short.
struct Gf27;
impl ConstQuotientConfig<3> for Gf27 {
    type BaseField = Fp<3>;
    const MODULUS: [Fp<3>; 3] = [Fp::new(1), Fp::new(2), Fp::new(0)];
}

/// $x^4 + x + 1$ over $\mathbb{F}_7$: `p = 2d − 1`.
struct Gf2401;
impl ConstQuotientConfig<4> for Gf2401 {
    type BaseField = Fp<7>;
    const MODULUS: [Fp<7>; 4] = [Fp::new(1), Fp::new(1), Fp::new(0), Fp::new(0)];
}

/// $x^4 + 2$ over $\mathbb{F}_5$: `p = 2d − 3`.
struct Gf625;
impl ConstQuotientConfig<4> for Gf625 {
    type BaseField = Fp<5>;
    const MODULUS: [Fp<5>; 4] = [Fp::new(2), Fp::new(0), Fp::new(0), Fp::new(0)];
}

/// $x^3 + x + 1$ over $\mathbb{F}_{113}$: `5 · 112² = 62720` fits a `u16` lane.
struct Gf113Cubed;
impl ConstQuotientConfig<3> for Gf113Cubed {
    type BaseField = Fp<113>;
    const MODULUS: [Fp<113>; 3] = [Fp::new(1), Fp::new(1), Fp::new(0)];
}

/// $x^3 + 2x + 1$ over $\mathbb{F}_{127}$: `5 · 126² = 79380` exceeds it.
struct Gf127Cubed;
impl ConstQuotientConfig<3> for Gf127Cubed {
    type BaseField = Fp<127>;
    const MODULUS: [Fp<127>; 3] = [Fp::new(1), Fp::new(2), Fp::new(0)];
}

/// $x^3 + x + 4$ over $\mathbb{F}_{251}$, the comparison grid's presentation.
struct Gf251Cubed;
impl ConstQuotientConfig<3> for Gf251Cubed {
    type BaseField = Fp<251>;
    const MODULUS: [Fp<251>; 3] = [Fp::new(4), Fp::new(1), Fp::new(0)];
}

/// $x^6 - 3$ over $\mathbb{F}_{31}$, the comparison grid's flat presentation.
struct Gf31Sixth;
impl ConstQuotientConfig<6> for Gf31Sixth {
    type BaseField = Fp<31>;
    const MODULUS: [Fp<31>; 6] = [
        Fp::new(28),
        Fp::new(0),
        Fp::new(0),
        Fp::new(0),
        Fp::new(0),
        Fp::new(0),
    ];
}

/// $y^3 = 3$ over $\mathbb{F}_{31}$.
struct Cubic31;
impl ExtConfig for Cubic31 {
    type BaseField = Fp<31>;
    const NON_RESIDUE: Fp<31> = Fp::new(3);
}

/// $x^2 = y$ over the cubic, flattened to [`Gf31Sixth`] by the tower hook.
struct Tower31;
impl ExtConfig for Tower31 {
    fn quadratic_flat(
        shape: gf2_core::field::FlatShape,
    ) -> Option<gf2_core::field::FlatPresentation<QuadraticExt<Self>, impl FiniteField>> {
        ConstQuotient::<6, Gf31Sixth>::for_tower(
            shape,
            QuadraticExt::new(Self::BaseField::zero(), Self::BaseField::one()),
        )
    }
    type BaseField = CubicExt<Cubic31>;
    const NON_RESIDUE: CubicExt<Cubic31> = CubicExt::new(Fp::new(0), Fp::new(1), Fp::new(0));
}

#[test]
fn compact_evaluation_moduli_are_irreducible() {
    ConstQuotient::<3, Gf125>::extension().unwrap();
    ConstQuotient::<3, Gf27>::extension().unwrap();
    ConstQuotient::<4, Gf2401>::extension().unwrap();
    ConstQuotient::<4, Gf625>::extension().unwrap();
    ConstQuotient::<3, Gf113Cubed>::extension().unwrap();
    ConstQuotient::<3, Gf127Cubed>::extension().unwrap();
    ConstQuotient::<3, Gf251Cubed>::extension().unwrap();
    ConstQuotient::<6, Gf31Sixth>::extension().unwrap();
}

/// Whether forced evaluation runs compact on `zero`'s field at `64 × 64 × 64`.
fn forced_compact<F: PanelCarrier>(zero: &F) -> bool {
    matches!(
        panel_route(zero, 64, 64, 64, PanelThreshold::EvaluationInterpolation),
        PanelRoute::Panels { compact: true, .. }
    )
}

/// Compact evaluation runs the shared contract on both sides of its point
/// count `p ≥ 2d − 2` and of its `u16` bound `(2d − 1)(p − 1)² ≤ 2¹⁶ − 1`.
/// The contract observes the route at every boundary shape; the forced route
/// pins the side of each bound.
#[test]
fn compact_evaluation_crosses_its_point_and_accumulator_bounds() {
    conformance(
        ConstQuotient::<3, Gf125>::zero(),
        const_quotient(coordinate::<5>),
        true,
    );
    conformance(
        ConstQuotient::<3, Gf27>::zero(),
        const_quotient(coordinate::<3>),
        true,
    );
    conformance(
        ConstQuotient::<4, Gf2401>::zero(),
        const_quotient(coordinate::<7>),
        true,
    );
    conformance(
        ConstQuotient::<4, Gf625>::zero(),
        const_quotient(coordinate::<5>),
        true,
    );
    conformance(
        ConstQuotient::<3, Gf113Cubed>::zero(),
        const_quotient(coordinate::<113>),
        true,
    );
    conformance(
        ConstQuotient::<3, Gf127Cubed>::zero(),
        const_quotient(coordinate::<127>),
        true,
    );
    assert!(forced_compact(&ConstQuotient::<3, Gf125>::zero()));
    assert!(forced_compact(&ConstQuotient::<4, Gf2401>::zero()));
    assert!(forced_compact(&ConstQuotient::<3, Gf113Cubed>::zero()));
    assert!(!forced_compact(&ConstQuotient::<3, Gf127Cubed>::zero()));
    assert!(!forced_compact(&ConstQuotient::<3, Gf251Cubed>::zero()));
    let short = [
        panel_route(
            &ConstQuotient::<3, Gf27>::zero(),
            64,
            64,
            64,
            PanelThreshold::MinVolume(0),
        ),
        panel_route(
            &ConstQuotient::<4, Gf625>::zero(),
            64,
            64,
            64,
            PanelThreshold::MinVolume(0),
        ),
    ];
    for route in short {
        assert!(matches!(
            route,
            PanelRoute::Panels {
                algorithm: PanelAlgorithm::Karatsuba,
                compact: false,
                ..
            }
        ));
    }
}

fn sextic(seed: u64) -> ConstQuotient<6, Gf31Sixth> {
    const_quotient::<6, Gf31Sixth>(coordinate::<31>)(seed)
}

fn tower31(seed: u64) -> QuadraticExt<Tower31> {
    let cubic = |s: u64| CubicExt::new(coordinate(s), coordinate(s + 1), coordinate(s + 2));
    QuadraticExt::new(cubic(seed), cubic(seed + 3))
}

/// The flat degree-six presentation takes compact evaluation by default at
/// order 64 and runs the shared contract at every boundary shape.
#[test]
fn sextic_flat_takes_compact_evaluation_by_default() {
    let zero = ConstQuotient::<6, Gf31Sixth>::zero();
    conformance(zero, sextic, true);
    assert!(matches!(
        panel_route(&zero, 64, 64, 64, PanelThreshold::Structural),
        PanelRoute::Panels {
            base_products: 11,
            algorithm: PanelAlgorithm::EvaluationInterpolation,
            compact: true,
            ..
        }
    ));
    // Transforms outweigh the saved products of a single output cell.
    let single = panel_route(&zero, 1, 64, 1, PanelThreshold::MinVolume(0));
    assert_eq!(
        single,
        panel_products::expected_route(
            Routes::AUTOMATIC,
            &zero,
            PanelThreshold::MinVolume(0),
            (1, 64, 1)
        )
    );
    if <Fp<31> as FiniteField>::gemm_capability(Routes::AUTOMATIC, 1, 64, 1).lane_width > 4 {
        assert!(matches!(
            single,
            PanelRoute::Panels {
                algorithm: PanelAlgorithm::Karatsuba,
                compact: false,
                ..
            }
        ));
    }
}

/// The quadratic-over-cubic tower reaches the flat compact product through
/// its flat presentation, and both presentations return the same bytes at
/// one and several workers.
#[test]
fn sextic_tower_reaches_compact_evaluation_on_every_pool() {
    let check = || {
        let flat = ConstQuotient::<6, Gf31Sixth>::zero();
        for (m, k, n) in [(64, 64, 64), (65, 63, 64), (63, 65, 65)] {
            let a = matrix(m, k, 31, &QuadraticExt::<Tower31>::zero(), &tower31);
            let b = matrix(k, n, 32, &QuadraticExt::<Tower31>::zero(), &tower31);
            let expected = gemm_with_panel_threshold(&a, &b, PanelThreshold::Generic);
            reset_panel_observation();
            assert_eq!(gemm(&a, &b), expected, "{m}×{k}×{n}");
            let route = panel_route(&flat, m, k, n, PanelThreshold::Structural);
            assert!(matches!(route, PanelRoute::Panels { compact: true, .. }));
            assert_eq!(last_panel_observation(), Some(route), "{m}×{k}×{n}");

            let a = matrix(m, k, 33, &flat, &sextic);
            let b = matrix(k, n, 34, &flat, &sextic);
            reset_panel_observation();
            assert_eq!(
                gemm(&a, &b),
                gemm_with_panel_threshold(&a, &b, PanelThreshold::Generic),
                "{m}×{k}×{n}"
            );
            assert_eq!(last_panel_observation(), Some(route), "{m}×{k}×{n}");
        }
    };
    #[cfg(feature = "parallel")]
    panel_products::each_pool(check);
    #[cfg(not(feature = "parallel"))]
    check();
}

#[test]
fn scoped_general_fold_matches_signed_product() {
    let [a, b] = tower_fields::signed_product();
    let general = Routes::AUTOMATIC.with_karatsuba_fold(KaratsubaFold::General);
    let reference = general.on(&a) * &b;
    let ordinary = gemm(&a, &b);
    assert_eq!(ordinary, reference);
    assert_eq!(
        ordinary,
        gemm_with_panel_threshold(&a, &b, PanelThreshold::Generic)
    );
    assert_eq!(ordinary, Routes::AUTOMATIC.on(&a) * &b);
    let evaluation = gemm_with_panel_threshold(&a, &b, PanelThreshold::EvaluationInterpolation);
    assert_eq!(evaluation, reference);

    let mut fused = FieldMatrix::new(a.rows(), b.cols(), Fq2Fp7NegOne::zero());
    gf2_core::field::matrix::gemm_into_view_with_panel_threshold(
        &a,
        &b,
        fused.submat_mut(.., ..),
        PanelThreshold::Karatsuba,
    );
    assert_eq!(fused, reference);

    let unsigned = FieldMatrix::<ConstQuotient<2, Gf49A>>::identity(64);
    assert_eq!(gemm(&unsigned, &unsigned), unsigned);
}

#[cfg(feature = "parallel")]
#[test]
fn external_panel_batch_opt_in_forwards_routes() {
    use gf2_core::field::panel_gemm::{parallel_base_products, PanelProduct, PanelProductBatch};

    const fn opt_in<B: FiniteField>() -> Option<PanelProductBatch<B>> {
        Some(reference::parallel_base_products)
    }

    const PRODUCT: PanelProductBatch<Fq2Fp7NegOne> = opt_in().unwrap();
    let [a, b] = tower_fields::batch_product();
    let pairs = [(&a, &b), (&b, &a)];
    let automatic = parallel_base_products(&pairs, true, None);
    let mut pairs = pairs.map(|(a, b)| PanelProduct::new(a, b));
    assert_eq!(automatic, [b.clone(), b.clone()]);
    let general = Routes::AUTOMATIC.with_karatsuba_fold(KaratsubaFold::General);
    for routes in [Routes::AUTOMATIC, general] {
        assert_eq!(PRODUCT(routes, &mut pairs, true, None), automatic);
    }
}

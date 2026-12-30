//! Kernels that forced skinny choices run, with the ordinary results.

use super::bit_products::{exactly, observed, random, Quartic};
use super::*;
use crate::alg::m4rm::M4rmEffectiveScheduleObservation as Observed;
use crate::gf2m::{
    take_last_gf256_gemm_route, Gf256GemmRoute, Gf2mByte, Gf2mElement, Gf2mField, Gf2mWide, Poly11b,
};
use crate::tuning::{SkinnyOutputGemm, SkinnyOutputRoute};

const BASELINE: Routes = Routes::AUTOMATIC.with_skinny_output(SkinnyOutput::Baseline);

fn force(tile_cols: Extent) -> Routes {
    Routes::AUTOMATIC.with_skinny_output(SkinnyOutput::Force {
        tile_cols,
        slab_bytes: Extent::Automatic,
    })
}

fn admit(limits: SkinnyLimits) -> Routes {
    Routes::AUTOMATIC.with_skinny_output(SkinnyOutput::Admit(limits))
}

/// The skinny kernel runs on `narrow`, which its structural limits accept,
/// unless one limit excludes it, and on `small`, which they reject, when
/// relaxed or bypassed. `taken` multiplies one shape and reports the kernel.
fn check(
    narrow: (usize, usize, usize),
    small: (usize, usize, usize),
    mut taken: impl FnMut(Routes, (usize, usize, usize)) -> bool,
) {
    let any = SkinnyLimits::AUTOMATIC;
    let (m, k, n) = narrow;
    for (routes, expected) in [
        (BASELINE, false),
        (admit(any), true),
        (admit(any.with_min_rows(exactly(m))), true),
        (admit(any.with_min_rows(exactly(m + 1))), false),
        (admit(any.with_min_inner(exactly(k + 1))), false),
        (admit(any.with_min_cols(exactly(n + 1))), false),
        (admit(any.with_max_cols(exactly(n - 1))), false),
        (force(Extent::Automatic), true),
    ] {
        assert_eq!(taken(routes, narrow), expected, "{narrow:?} {routes:?}");
    }
    for (routes, expected) in [
        (BASELINE, false),
        (admit(any), false),
        (force(Extent::Automatic), true),
        (force(exactly(n)), true),
    ] {
        assert_eq!(taken(routes, small), expected, "{small:?} {routes:?}");
    }
}

fn check_bits() {
    let parity = |routes: Routes, (m, k, n)| {
        let a = BitMatrix::random_seeded(m, k, 97);
        let b = BitMatrix::random_seeded(k, n, 101);
        let (product, kernel) = observed(|| routes.on(&a) * &b);
        assert_eq!(product, mul_row_xor(Routes::AUTOMATIC, &a, &b));
        kernel == Observed::Parity
    };
    let narrow = (64, 64, 8);
    check(narrow, (5, 7, 3), parity);
    let byte = SkinnyBytes::AtMost(NonZeroUsize::MIN);
    assert!(!parity(
        admit(SkinnyLimits::AUTOMATIC).with_skinny_bytes(byte),
        narrow
    ));
    assert!(parity(
        force(Extent::Automatic).with_skinny_bytes(byte),
        narrow
    ));
}

fn field_product<F: FiniteField>(
    routes: Routes,
    (m, k, n): (usize, usize, usize),
    element: impl Fn(u64) -> F,
) {
    let a = random(m, k, 103, &element);
    let b = random(k, n, 107, &element);
    let mut expected = FieldMatrix::new(m, n, a.get(0, 0).zero_like());
    for i in 0..m {
        for j in 0..n {
            let terms = (0..k).map(|t| a.get(i, t).clone() * b.get(t, j).clone());
            expected.set(i, j, terms.fold(a.get(0, 0).zero_like(), |x, y| x + y));
        }
    }
    assert_eq!(gemm(routes, &a, &b), expected, "{m}x{k}x{n} {routes:?}");
}

fn check_padded_bytes() {
    if crate::gf256_region(false).gemm_strip <= 8 {
        return;
    }
    check((256, 256, 8), (3, 5, 7), |routes, shape| {
        take_last_gf256_gemm_route();
        field_product(routes, shape, |x| Gf2mWide::<1, Poly11b>::from_u64(x & 255));
        take_last_gf256_gemm_route() == Some(Gf256GemmRoute::PaddedVector)
    });
}

fn check_newton_john<F: FiniteField>(element: impl Fn(u64) -> F) {
    use crate::gf2m::{take_small_degree_gemm_route, SmallDegreeGemmRoute};
    check((40, 9, 9), (3, 5, 7), |routes, shape| {
        take_small_degree_gemm_route();
        field_product(routes, shape, &element);
        take_small_degree_gemm_route() == Some(SmallDegreeGemmRoute::NewtonJohn)
    });
}

#[cfg(feature = "simd")]
fn check_prime<const P: u64>(
    kernel: crate::gfp::simd_ops::PrimeGemmRoute,
    narrow: (usize, usize, usize),
) {
    check(narrow, (1, 3, 2), |routes, shape| {
        let (m, k, n) = shape;
        let ((), seen) = observe_gemm(|| field_product(routes, shape, Fp::<P>::new));
        let route = prime_gemm_route::<Fp<P>>(routes, m, k, n);
        assert_eq!(seen.prime_route(), Some(route), "{shape:?} {routes:?}");
        route == kernel
    });
}

/// A slab below one register block leaves Mersenne31 to its dot product.
#[cfg(feature = "simd")]
fn check_slab() {
    use crate::gfp::simd_ops::PrimeGemmRoute;
    if crate::simd::maybe_mersenne().is_none() {
        return;
    }
    let shape = (16, 64, 16);
    let element = Fp::<{ (1 << 31) - 1 }>::new;
    for (bytes, kernel) in [
        (1, PrimeGemmRoute::Mersenne31Dot),
        (1 << 14, PrimeGemmRoute::Mersenne31RowMajor),
    ] {
        let slab_bytes = exactly(bytes);
        for choice in [
            SkinnyOutput::Admit(SkinnyLimits::AUTOMATIC.with_slab_bytes(slab_bytes)),
            SkinnyOutput::Force {
                tile_cols: Extent::Automatic,
                slab_bytes,
            },
        ] {
            let routes = Routes::AUTOMATIC.with_skinny_output(choice);
            let ((), seen) = observe_gemm(|| field_product(routes, shape, element));
            assert_eq!(seen.prime_route(), Some(kernel), "{choice:?}");
        }
    }
}

#[test]
fn skinny_options_preserve_the_configured_admission_budget() {
    let size = NonZeroUsize::new;
    let ordinary = SkinnyOutputGemm {
        max_bytes: size(5),
        ..Default::default()
    };
    let resolve = |route| {
        tuning::skinny_output(
            Routes::AUTOMATIC
                .with_skinny_bytes(SkinnyBytes::AtMost(size(5).unwrap()))
                .with_skinny_output(route),
        )
    };
    assert_eq!(
        tuning::skinny_output(Routes::AUTOMATIC),
        SkinnyOutputGemm::default()
    );
    assert_eq!(resolve(SkinnyOutput::Automatic), ordinary);
    let limits = SkinnyLimits::AUTOMATIC
        .with_min_rows(exactly(11))
        .with_min_inner(exactly(12))
        .with_min_cols(exactly(13))
        .with_max_cols(exactly(14))
        .with_slab_bytes(exactly(16));
    assert_eq!(
        resolve(SkinnyOutput::Admit(limits)),
        SkinnyOutputGemm {
            route: SkinnyOutputRoute::Auto,
            min_rows: size(11),
            min_inner: size(12),
            min_cols: size(13),
            max_cols: size(14),
            max_bytes: size(5),
            slab_bytes: size(16),
        }
    );
    let forced = SkinnyOutput::Force {
        tile_cols: exactly(14),
        slab_bytes: exactly(16),
    };
    assert_eq!(
        resolve(forced),
        SkinnyOutputGemm {
            route: SkinnyOutputRoute::ForceSkinny,
            max_cols: size(14),
            slab_bytes: size(16),
            ..ordinary
        }
    );
}

fn check_all() {
    check_bits();
    check_padded_bytes();
    check_newton_john(|x| Gf2mWide::<1, Quartic>::from_u64(x & 15));
    check_newton_john(|x| Gf2mByte::<Quartic>::new(x as u8 & 15));
    #[cfg(feature = "simd")]
    {
        use crate::gfp::simd_ops::PrimeGemmRoute;
        check_slab();
        if crate::simd::maybe_mersenne().is_some() {
            check_prime::<{ (1 << 31) - 1 }>(PrimeGemmRoute::Mersenne31RowMajor, (16, 64, 16));
        }
        if crate::simd::maybe_fp_small_panel().is_some() {
            check_prime::<251>(PrimeGemmRoute::U8Panel, (16, 64, 8));
        }
    }
}

#[test]
fn products_take_the_forced_skinny_kernel() {
    check_all();
}

/// A forced skinny product replaces the fused GF(251) update and the packed
/// triangles whose updates it serves.
#[test]
fn updates_take_the_forced_skinny_kernel() {
    use crate::field::triangular::take_packed_triangular_runs;
    const LEAF: NonZeroUsize = NonZeroUsize::new(8).unwrap();
    let n = 96;
    let field = Gf2mField::gf256();
    let element = |x: u64| field.element(x & 255);
    let lane =
        Gf2mElement::simd_ple_panel_lane(Gf256Product::Automatic, Some(&field.one())).is_some();
    let mut a = random(n, n, 109, element);
    for i in 0..n {
        a.set(i, i, field.element(1));
    }
    let b = random(n, n, 113, element);
    let mut expected = b.clone();
    trsm_lower(BASELINE, a.submat(.., ..), expected.submat_mut(.., ..));
    for (routes, packed) in [(BASELINE, lane), (force(Extent::Automatic), false)] {
        // Packed rows run a triangle of direct order under every choice.
        let routes = routes.with_triangular_leaf(TriangularLeaf::MaxDim(LEAF));
        take_packed_triangular_runs();
        let mut x = b.clone();
        trsm_lower(routes, a.submat(.., ..), x.submat_mut(.., ..));
        assert_eq!(x, expected, "{routes:?}");
        assert_eq!(take_packed_triangular_runs() > 0, packed, "{routes:?}");
        assert_eq!(routes.on(&b).rref(), b.rref(), "{routes:?}");
    }
    let c = random(n, n, 127, Fp::<251>::new);
    for routes in [BASELINE, force(Extent::Automatic)] {
        assert_eq!(routes.on(&c).rref(), c.rref(), "{routes:?}");
    }
    #[cfg(feature = "simd")]
    if crate::simd::maybe_fp_small().is_some() {
        use crate::gfp::simd_ops::schur_depth;
        assert!(schur_depth::<251>(BASELINE, n, n, n).is_some());
        assert!(schur_depth::<251>(force(Extent::Automatic), n, n, n).is_none());
    }
}

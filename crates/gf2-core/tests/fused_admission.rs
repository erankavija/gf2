//! Fused updates can pack a small full tile and decline a larger ragged one.
use gf2_core::field::{
    matrix::{gemm, gemm_axpy_route, FieldMatrix, GemmAxpyRoute, UnitDiag},
    triangular::take_packed_triangular_runs,
    FieldVec, FiniteField,
};
use gf2_core::gf2m::{
    gf256_gemm_strip, take_last_gf256_gemm_route, Gf256, Gf2mByte, Gf2mElement, Gf2mField,
    Gf2mWide, Gf2mWideConfig, Poly11d,
};
use gf2_core::reference::{self, FusedAdmission, Gf256Product, Routes};
use std::num::NonZeroUsize;

const CLASSICAL: Routes = Routes::AUTOMATIC.with_gf256_product(Gf256Product::Classical);

fn forced(base: Routes, min: usize) -> Routes {
    base.with_fused_admission(FusedAdmission::MinVolume(NonZeroUsize::new(min).unwrap()))
}

fn check_schur<F: FiniteField>(
    base: Routes,
    one: F,
    (m, k, n): (usize, usize, usize),
    eligible: bool,
    pays: bool,
) {
    let a = FieldMatrix::new(m, k, one.clone());
    let b = FieldMatrix::new(k, n, one.clone());
    let seed = FieldMatrix::new(m, n, one.clone());
    let value = (0..k).fold(one.clone(), |v, _| v - one.clone());
    let expected = FieldMatrix::new(m, n, value);
    let run = |route| {
        let mut out = seed.clone();
        let used = F::try_simd_schur_update(
            route,
            &a.submat(.., ..),
            &b.submat(.., ..),
            &mut out.submat_mut(.., ..),
            None,
        );
        assert_eq!(&out, if used { &expected } else { &seed });
        used
    };
    assert_eq!(run(forced(base, 1)), eligible, "forced {m} × {k} × {n}");
    assert!(!run(forced(base, usize::MAX)));
    assert_eq!(run(base), eligible && pays, "{m} × {k} × {n}");
}

#[test]
fn prime_panels_price_padding() {
    use gf2_core::gfp::Fp;
    #[cfg(feature = "simd")]
    let (byte, medium) = {
        use gf2_kernels_simd::{fp_medium_f64, fp_small, fp_small_f32};
        let tile = fp_small_f32::detect().is_some();
        (
            tile && fp_small::detect().is_some(),
            tile && fp_medium_f64::detect().is_some(),
        )
    };
    #[cfg(not(feature = "simd"))]
    let (byte, medium) = (false, false);
    check_schur(Routes::AUTOMATIC, Fp::<7>::new(1), (3, 7, 14), byte, true);
    check_schur(
        Routes::AUTOMATIC,
        Fp::<65521>::new(1),
        (3, 32, 512),
        medium,
        true,
    );
    check_schur(Routes::AUTOMATIC, Fp::<7>::new(1), (4, 5, 24), byte, true);
    check_schur(Routes::AUTOMATIC, Fp::<7>::new(1), (32, 33, 4), byte, false);
    check_schur(Routes::AUTOMATIC, Fp::<251>::new(1), (8, 3, 24), byte, true);
    check_schur(
        Routes::AUTOMATIC,
        Fp::<65521>::new(1),
        (4, 1, 512),
        medium,
        true,
    );
    check_schur(
        Routes::AUTOMATIC,
        Fp::<65521>::new(1),
        (2, 1, 512),
        medium,
        false,
    );
}

#[test]
fn byte_schur_prices_packing() {
    check_schur(CLASSICAL, Gf256::<Poly11d>::new(1), (8, 9, 32), true, true);
    check_schur(
        CLASSICAL,
        Gf256::<Poly11d>::new(1),
        (64, 65, 2),
        true,
        false,
    );
}

struct Octic;

impl Gf2mWideConfig<1> for Octic {
    const M: usize = 8;
    const MODULUS: [u64; 1] = [0x1d];
}

/// Whether the byte hooks serve elements of `field` under [`CLASSICAL`].
fn runtime_lane(field: &Gf2mField) -> bool {
    Gf2mElement::simd_ple_panel_lane(Gf256Product::Classical, Some(&field.one())).is_some()
}

/// A declined update of the word carriers runs the whole product from the
/// volume of [`gemm_axpy_route`] on, and the fused update replaces it at
/// every width. The byte carrier's declined updates stay direct.
#[test]
fn narrow_updates_replace_the_whole_product() {
    let field = Gf2mField::gf256();
    let lane = runtime_lane(&field);
    for (shape, pays) in [
        ((64, 64, 1), true),
        ((128, 128, 1), true),
        ((63, 65, 1), false),
        ((32, 32, 1), false),
        ((32, 64, 2), true),
        ((32, 63, 2), false),
    ] {
        let (m, k, n) = shape;
        let whole = gemm_axpy_route(m, k, n) == GemmAxpyRoute::WholeGemm;
        assert_eq!(whole, pays, "{shape:?}");
        check_schur(CLASSICAL, field.one(), shape, lane, pays);
        check_schur(CLASSICAL, Gf2mWide::<1, Octic>::new([1]), shape, true, pays);
        check_schur(CLASSICAL, Gf256::<Poly11d>::new(1), shape, true, false);
    }
}

/// The solve whose right-hand-side updates are 128 × 128 × 1 and 64 × 64 × 1.
#[test]
fn single_column_solves_agree_across_admissions() {
    let field = Gf2mField::gf256();
    let n = 256;
    let mut state = 0x8de1_7051_u64;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        field.element((state >> 20) % 256)
    };
    let mut factor = |lower: bool| {
        FieldMatrix::from_row_major(
            n,
            n,
            (0..n * n)
                .map(|p| {
                    let (i, j) = (p / n, p % n);
                    let v = next();
                    if i == j {
                        field.one()
                    } else if (i > j) == lower {
                        v
                    } else {
                        field.zero()
                    }
                })
                .collect(),
        )
    };
    let a = gemm(&factor(true), &factor(false));
    let b: FieldVec<Gf2mElement> = (0..n).map(|_| next()).collect();
    let x = a.solve(&b).expect("a product of unit triangles");
    assert_eq!(a.matvec(&x), b);
    for routes in [
        CLASSICAL,
        forced(CLASSICAL, 1),
        forced(CLASSICAL, usize::MAX),
    ] {
        assert_eq!(routes.on(&a).solve(&b).as_ref(), Some(&x), "{routes:?}");
    }
}

struct Quartic;

impl Gf2mWideConfig<1> for Quartic {
    const M: usize = 4;
    const MODULUS: [u64; 1] = [3];
}

struct Quadratic;

impl Gf2mWideConfig<1> for Quadratic {
    const M: usize = 2;
    const MODULUS: [u64; 1] = [3];
}

struct Septic;

impl Gf2mWideConfig<1> for Septic {
    const M: usize = 7;
    const MODULUS: [u64; 1] = [3];
}

fn check_tables<F: FiniteField>(one: F, shape: (usize, usize, usize), pays: bool) {
    check_schur(Routes::AUTOMATIC, one, shape, true, pays);
}

#[test]
fn coefficient_tables_amortize_across_rows() {
    for (m, pays) in [(1, false), (8, true)] {
        check_tables(Gf2mByte::<Quartic>::new(1), (m, 7, 4), pays);
        check_tables(Gf2mByte::<Quartic>::new(1), (m, 7, 9), pays);
    }
}

#[test]
fn single_columns_pay_for_table_indices() {
    let one = Gf2mWide::<1, Quadratic>::new([1]);
    check_tables(one, (64, 64, 1), false);
    check_tables(one, (64, 64, 8), true);
}

#[test]
fn coefficient_tables_replace_reduced_products() {
    for (shape, pays) in [
        ((1, 16, 16), false),
        ((2, 16, 128), false),
        ((16, 16, 16), true),
        ((16, 16, 128), true),
    ] {
        check_tables(Gf2mWide::<1, Septic>::new([1]), shape, pays);
        check_tables(Gf2mByte::<Septic>::new(1), shape, pays);
    }
}

/// Each width carries the automatic decision with a vector strip and the one
/// of the portable kernel, whose strip is a single byte.
fn check_triangular_leaf<F: FiniteField>(one: F, order: usize, widths: &[(usize, bool, bool)]) {
    let zero = one.zero_like();
    let a = FieldMatrix::new(order, order, one.clone());
    for &(n, vector, portable) in widths {
        let pays = if gf256_gemm_strip() == 1 {
            portable
        } else {
            vector
        };
        let b = FieldMatrix::new(order, n, one.clone());
        for (route, want) in [
            (CLASSICAL, pays),
            (forced(CLASSICAL, 1), true),
            (forced(CLASSICAL, usize::MAX), false),
        ] {
            let mut out = b.clone();
            assert_eq!(
                F::try_triangular_leaf::<false>(
                    route,
                    &a.submat(.., ..),
                    &mut out.submat_mut(.., ..),
                    None,
                    UnitDiag::Stored
                ),
                want,
                "{order} by {n}, {route:?}"
            );
            for i in 0..order {
                let expected = if !want || i == 0 { &one } else { &zero };
                assert!(out.row(i).iter().all(|v| v == expected));
            }
        }
    }
}

#[test]
fn byte_leaf_pays_for_the_codec() {
    check_triangular_leaf(
        Gf256::<Poly11d>::new(1),
        8,
        &[(8, false, false), (48, true, true), (64, true, true)],
    );
}

#[test]
fn quartic_leaf_pays_for_the_codec() {
    check_triangular_leaf(
        Gf2mByte::<Quartic>::new(1),
        8,
        &[(8, false, false), (31, false, true), (32, true, true)],
    );
}

#[test]
fn packed_substitution_replaces_reduced_products() {
    let one = Gf2mWide::<1, Quartic>::new([1]);
    check_triangular_leaf(one, 4, &[(1, false, false), (32, true, false)]);
    check_triangular_leaf(
        one,
        8,
        &[(1, false, false), (8, true, true), (64, true, true)],
    );
    check_triangular_leaf(one, 64, &[(1, true, true), (8, true, true)]);
}

/// A leaf of the runtime carrier replaces carry-less row updates, so one
/// column pays from order 12 and two columns from order 7.
#[test]
fn runtime_leaf_prices_one_column() {
    let field = Gf2mField::gf256();
    if !runtime_lane(&field) {
        return;
    }
    check_triangular_leaf(field.one(), 6, &[(2, false, false), (32, true, true)]);
    check_triangular_leaf(
        field.one(),
        8,
        &[(1, false, false), (2, true, true), (3, true, true)],
    );
    check_triangular_leaf(field.one(), 11, &[(1, false, false)]);
    check_triangular_leaf(field.one(), 12, &[(1, true, true), (2, true, true)]);
}

#[test]
fn runtime_packing_and_inner_products_decide_separately() {
    let field = Gf2mField::gf256();
    let vector = gf2_core::gf2m::Gf2mElement::simd_ple_panel_lane(
        Gf256Product::Automatic,
        Some(&field.one()),
    )
    .is_some();
    for (m, n, packed, product) in [
        (8, 3, false, false),
        (8, 32, true, false),
        (32, 15, true, false),
        (32, 16, true, true),
        (32, 32, true, true),
        (32, 63, true, true),
    ] {
        let a = FieldMatrix::new(m, m, field.one());
        let mut b = FieldMatrix::new(m, n, field.one());
        take_packed_triangular_runs();
        take_last_gf256_gemm_route();
        reference::trsm_lower(Routes::AUTOMATIC, a.submat(.., ..), b.submat_mut(.., ..));
        assert_eq!(
            take_packed_triangular_runs(),
            usize::from(vector && packed),
            "{m} by {n}"
        );
        assert_eq!(
            take_last_gf256_gemm_route().is_some(),
            vector && product,
            "{m} by {n}"
        );
        for i in 0..m {
            assert!(b.row(i).iter().all(|v| v.value() == u64::from(i == 0)));
        }
    }
}

#[test]
fn triangle_products_match_scalar_substitution_at_strip_edges() {
    let field = Gf2mField::gf256();
    let vector = gf2_core::gf2m::Gf2mElement::simd_ple_panel_lane(
        Gf256Product::Automatic,
        Some(&field.one()),
    )
    .is_some();
    for m in [32, 64] {
        for stride in [Some(1), Some(13), None] {
            let a = FieldMatrix::from_row_major(
                m,
                m,
                (0..m * m)
                    .map(|p| {
                        let (i, j) = (p / m, p % m);
                        if i == j {
                            field.one()
                        } else if i > j && stride.is_some_and(|s| (p + 1).is_multiple_of(s)) {
                            field.element(2 + (p % 251) as u64)
                        } else {
                            field.zero()
                        }
                    })
                    .collect(),
            );
            for n in [4, 31, 32, 33, 34, 40, 63, 64, 65, 66, 67] {
                let input = FieldMatrix::from_row_major(
                    m,
                    n,
                    (0..m * n)
                        .map(|p| field.element((p % 256) as u64))
                        .collect(),
                );
                let mut expected = input.clone();
                for i in 0..m {
                    for j in 0..n {
                        let mut value = input.get(i, j);
                        for t in 0..i {
                            value -= &(a.get(i, t) * expected.get(t, j));
                        }
                        expected.set(i, j, value);
                    }
                }
                for route in [
                    forced(Routes::AUTOMATIC, m * m * n),
                    forced(Routes::AUTOMATIC, 1),
                    Routes::AUTOMATIC,
                ] {
                    let mut out = input.clone();
                    take_last_gf256_gemm_route();
                    reference::trsm_lower(route, a.submat(.., ..), out.submat_mut(.., ..));
                    assert_eq!(out, expected);
                    let product = if route == Routes::AUTOMATIC {
                        gf2_core::field::matrix::gemm_axpy_route(m / 2, m / 2, n)
                            == gf2_core::field::matrix::GemmAxpyRoute::WholeGemm
                    } else {
                        route == forced(Routes::AUTOMATIC, 1)
                    };
                    assert_eq!(
                        take_last_gf256_gemm_route().is_some(),
                        vector && product,
                        "{m} by {n}, {route:?}"
                    );
                }
            }
        }
    }
}

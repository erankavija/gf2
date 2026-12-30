//! Dispatch of binary extension field operations.

use gf2_core::bench_seed::{
    field_matrix_from_seed, field_matrix_with_rank_from_seed, gf2m_wide_1_matrix_from_seed,
};
use gf2_core::field::axiom_tests::{
    gf2m_wide_strategy, test_const_field_axioms, test_const_field_axioms_with_cases,
    test_field_axioms_with_cases,
};
use gf2_core::field::matrix::{
    gemm, gemm_axpy_route, last_gemm_axpy_dispatch_route, FieldMatrix, GemmAxpyRoute, UnitDiag,
};
use gf2_core::field::panel_gemm::PanelThreshold;
use gf2_core::field::ple::{
    max_effective_panel_dispatch_cols, reset_max_effective_panel_dispatch_cols,
};
use gf2_core::field::sparse_matrix::SpFieldMatrix;
use gf2_core::field::vec::{max_effective_dot_chunk_len, reset_max_effective_dot_chunk_len};
use gf2_core::field::{FieldVec, FiniteField, PlePanelLane};
use gf2_core::gf2m::{
    take_last_gf256_gemm_route, DvbT2Degree16, Gf256, Gf256GemmRoute, Gf2mByte, Gf2mElement,
    Gf2mElement_, Gf2mField, Gf2mField_, Gf2mWide, Gf2mWideConfig, Poly11b, Poly11d,
    ScalarDispatch,
};
use gf2_core::gf2m::{take_last_word_dot_lane, WordDotLane};
use gf2_core::reference::{
    self, Extent, FusedAdmission, Gf256Product, Routes, SkinnyOutput, SlicedProduct,
};
use proptest::prelude::*;
use std::num::NonZeroUsize;

const FORCED: Routes = Routes::AUTOMATIC.with_skinny_output(SkinnyOutput::Force {
    tile_cols: Extent::Automatic,
    slab_bytes: Extent::Automatic,
});
const SLICED: Routes =
    Routes::AUTOMATIC.with_sliced_product(SlicedProduct::FromOrder(NonZeroUsize::MIN));

const MIN_VOLUME: FusedAdmission = FusedAdmission::MinVolume(NonZeroUsize::MIN);
/// The byte product forced and declined, on every worker.
const CLASSICAL: Routes = Routes::AUTOMATIC.with_gf256_product(Gf256Product::Classical);
const PER_CELL: Routes = Routes::AUTOMATIC.with_gf256_product(Gf256Product::PerCell);
const FORCE_FUSED: Routes = Routes::AUTOMATIC.with_fused_admission(MIN_VOLUME);

struct BinaryModulus<const DEGREE: usize, const LOW: u64>;

impl<const DEGREE: usize, const LOW: u64> Gf2mWideConfig<1> for BinaryModulus<DEGREE, LOW> {
    const M: usize = DEGREE;
    const MODULUS: [u64; 1] = [LOW];
}

type Degree4 = BinaryModulus<4, 0x3>;
type Poly12b = BinaryModulus<8, 0x2b>;
type DenseDegree9 = BinaryModulus<9, 0x17f>;
type Degree32 = BinaryModulus<32, 0x8299>;
type Scalar = Gf2mElement_<u128>;

// The u128 runtime carrier uses schoolbook arithmetic and has no whole-GEMM hook here.
fn scalar_field<C: Gf2mWideConfig<1>>() -> Gf2mField_<u128> {
    Gf2mField_::new(C::M, (1 << C::M) | u128::from(C::MODULUS[0]))
}

#[test]
fn field_laws_and_products_match_scalar() {
    fn check<C: Gf2mWideConfig<1>>() {
        let order = 1u64 << C::M;
        test_const_field_axioms((0..order).prop_map(Gf2mWide::<1, C>::from_u64).boxed(), 2);
        let field = scalar_field::<C>();
        let values: Vec<_> = if C::M == 4 {
            (0..order).collect()
        } else {
            [0, order - 1]
                .into_iter()
                .chain((0..C::M).map(|i| 1 << i))
                .collect()
        };
        for &a in &values {
            for &b in &values {
                let expected = field.element(a.into()) * field.element(b.into());
                let product = Gf2mWide::<1, C>::from_u64(a).mul_ref(&Gf2mWide::from_u64(b));
                assert_eq!(
                    u128::from(product.words()[0]),
                    expected.value(),
                    "degree {}, {a:#x} × {b:#x}",
                    C::M
                );
            }
        }
    }

    check::<Degree4>();
    check::<Poly11b>();
    check::<Poly11d>();
    check::<DvbT2Degree16>();
    check::<Degree32>();
}

fn map_matrix<F: FiniteField, G: FiniteField>(
    a: &FieldMatrix<F>,
    zero: G,
    map: impl Fn(&F) -> G,
) -> FieldMatrix<G> {
    let mut out = FieldMatrix::new(a.rows(), a.cols(), zero);
    for i in 0..a.rows() {
        for (dst, src) in out.row_mut(i).iter_mut().zip(a.row(i)) {
            *dst = map(src);
        }
    }
    out
}

fn check_matrices<C: Gf2mWideConfig<1>>() {
    check_routes::<C>(Routes::AUTOMATIC, SkinnyOutput::Automatic);
}

fn check_routes<C: Gf2mWideConfig<1>>(routes: Routes, skinny: SkinnyOutput) {
    let routes = routes.with_skinny_output(skinny);
    let field = scalar_field::<C>();
    let to_scalar = |a: &FieldMatrix<Gf2mWide<1, C>>| {
        map_matrix(a, field.element(0), |x| field.element(x.words()[0].into()))
    };
    let to_wide = |a: &FieldMatrix<Scalar>| {
        map_matrix(
            a,
            Gf2mWide::zero(),
            |x| Gf2mWide::from_u64(x.value() as u64),
        )
    };
    let classical = cfg!(feature = "simd")
        && match C::M {
            8 => gf2_kernels_simd::gf256_region::detect().is_some(),
            16 | 32 => gf2_kernels_simd::gf2m_gemm::detect().is_some(),
            _ => false,
        };

    for n in [0usize, 1, 63, 64, 65] {
        let a = gf2m_wide_1_matrix_from_seed::<C>(n, n, 0xc0ffee);
        let b = gf2m_wide_1_matrix_from_seed::<C>(n, n, 0xc0ffee + 1);
        let product = gemm(&to_scalar(&a), &to_scalar(&b));
        assert_eq!(
            to_scalar(&reference::gemm(routes, &a, &b)),
            product,
            "degree {}, order {n}",
            C::M
        );

        let one = Gf2mWide::one();
        let mut trailing = b.clone();
        reference::panel_gemm_axpy_into_view(
            routes,
            one,
            &a.submat(.., ..),
            &b.submat(.., ..),
            one,
            trailing.submat_mut(.., ..),
            PanelThreshold::Structural,
        );
        let route = if classical && gemm_axpy_route(n, n, n) == GemmAxpyRoute::WholeGemm {
            GemmAxpyRoute::WholeGemm
        } else {
            GemmAxpyRoute::PerCell
        };
        assert_eq!(
            last_gemm_axpy_dispatch_route(),
            Some(route),
            "degree {}, order {n}",
            C::M
        );
        let expected = product + to_scalar(&b);
        assert_eq!(to_scalar(&trailing), expected);

        if (2..=7).contains(&C::M) {
            let eligible = n != 0 && skinny != SkinnyOutput::Baseline;
            for admission in [FusedAdmission::Automatic, MIN_VOLUME] {
                let mut schur = b.clone();
                let used = Gf2mWide::try_simd_schur_update(
                    routes.with_fused_admission(admission),
                    &a.submat(.., ..),
                    &b.submat(.., ..),
                    &mut schur.submat_mut(.., ..),
                    None,
                );
                if admission == MIN_VOLUME || !eligible {
                    assert_eq!(
                        used,
                        eligible,
                        "Schur update over degree {}, order {n}",
                        C::M
                    );
                }
                if used {
                    assert_eq!(to_scalar(&schur), expected);
                } else {
                    assert_eq!(schur, b);
                }
            }
        }

        for rank in [n, n.saturating_sub(1)] {
            let scalar = field_matrix_with_rank_from_seed(&field.element(0), n, n, rank, 0xbeef);
            let wide = to_wide(&scalar);
            let factors = scalar.clone().ple();
            let r = factors.rank();
            let (p, l, e) = factors.into_factors();
            let factors = routes.on(&wide).ple();
            let wr = factors.rank();
            let (wp, wl, we) = factors.into_factors();
            assert_eq!(r, rank);
            assert_eq!((wp, to_scalar(&wl), to_scalar(&we), wr), (p, l, e, r));
            let (reduced, expected) = (
                routes.on(&wide).rref_with_metadata(),
                scalar.rref_with_metadata(),
            );
            assert_eq!(to_scalar(&reduced.matrix), expected.matrix);
            assert_eq!(
                (reduced.rank, reduced.pivot_cols, reduced.row_perm),
                (expected.rank, expected.pivot_cols, expected.row_perm)
            );
            assert_eq!(routes.on(&wide).inv().as_ref().map(to_scalar), scalar.inv());
        }
    }
}

fn check_sliced_rectangles<C: Gf2mWideConfig<1>>() -> Vec<Vec<u8>> {
    let field = scalar_field::<C>();
    let to_scalar = |a: &FieldMatrix<Gf2mWide<1, C>>| {
        map_matrix(a, field.element(0), |x| field.element(x.words()[0].into()))
    };
    let mut products = Vec::new();
    for (m, k, n) in [
        (0, 0, 0),
        (1, 1, 1),
        (63, 63, 63),
        (64, 64, 64),
        (65, 65, 65),
        (65, 63, 1),
        (1, 64, 65),
    ] {
        let a = gf2m_wide_1_matrix_from_seed::<C>(m, k, 0x4005_f675);
        let b = gf2m_wide_1_matrix_from_seed::<C>(k, n, 0x4005_f676);
        let expected = gemm(&to_scalar(&a), &to_scalar(&b));
        let actual = reference::gemm(SLICED, &a, &b);
        assert_eq!(
            to_scalar(&actual),
            expected,
            "degree {}, shape ({m}, {k}, {n})",
            C::M
        );
        let mut bytes = Vec::new();
        for row in 0..actual.rows() {
            for value in actual.row(row) {
                bytes.extend(value.words()[0].to_le_bytes());
            }
        }
        products.push(bytes);
    }
    products
}

fn check_runtime_element_products() -> Vec<Vec<u8>> {
    let degree = 9;
    let low = 0x17f;
    let field = Gf2mField::new(degree, (1 << degree) | low);
    assert!(field.is_irreducible_rabin());
    let scalar = Gf2mField_::<u128>::new(degree, (1 << degree) | u128::from(low));
    let to_scalar = |a: &FieldMatrix<Gf2mElement>| {
        map_matrix(a, scalar.element(0), |x| {
            scalar.element(u128::from(x.value()))
        })
    };
    let mut products = Vec::new();
    for (m, k, n) in [
        (0, 0, 0),
        (1, 1, 1),
        (63, 63, 63),
        (64, 64, 64),
        (65, 65, 65),
        (65, 63, 1),
        (1, 64, 65),
    ] {
        let a = field_matrix_from_seed(&field.element(0), m, k, 0x4005_f675);
        let b = field_matrix_from_seed(&field.element(0), k, n, 0x4005_f676);
        let expected = gemm(&to_scalar(&a), &to_scalar(&b));
        let actual = reference::gemm(SLICED, &a, &b);
        assert_eq!(
            to_scalar(&actual),
            expected,
            "runtime degree {degree}, shape ({m}, {k}, {n})"
        );
        let mut bytes = Vec::new();
        for row in 0..actual.rows() {
            for value in actual.row(row) {
                bytes.extend(value.value().to_le_bytes());
            }
        }
        products.push(bytes);
    }
    products
}

mod sliced_karatsuba {
    use super::*;

    #[test]
    fn sliced_karatsuba_matches_scalar_across_worker_counts() {
        let check = || {
            for field in [
                Gf2mField::new(9, (1 << 9) | 0x17f),
                Gf2mField::gf65536(),
                Gf2mField::new(32, (1 << 32) | 0x8299),
            ] {
                assert!(field.is_irreducible_rabin());
            }
            check_routes::<DvbT2Degree16>(SLICED, SkinnyOutput::Automatic);
            check_routes::<Degree32>(SLICED, SkinnyOutput::Automatic);
            check_routes::<DenseDegree9>(SLICED, SkinnyOutput::Automatic);
            check_routes::<Degree64>(SLICED, SkinnyOutput::Automatic);
            [
                check_sliced_rectangles::<DvbT2Degree16>(),
                check_sliced_rectangles::<Degree32>(),
                check_sliced_rectangles::<DenseDegree9>(),
                check_sliced_rectangles::<Degree64>(),
                check_runtime_element_products(),
            ]
            .concat()
        };

        #[cfg(feature = "parallel")]
        {
            let run = |workers| {
                rayon::ThreadPoolBuilder::new()
                    .num_threads(workers)
                    .build()
                    .unwrap()
                    .install(check)
            };
            assert_eq!(run(1), run(2));
        }
        #[cfg(not(feature = "parallel"))]
        let _ = check();
    }
}

macro_rules! for_each_small_degree {
    ($check:ident) => {
        $check::<BinaryModulus<2, 0x3>>();
        $check::<BinaryModulus<3, 0x3>>();
        $check::<Degree4>();
        $check::<BinaryModulus<5, 0x5>>();
        $check::<BinaryModulus<6, 0x3>>();
        $check::<BinaryModulus<7, 0x3>>();
    };
}

#[test]
fn scalar_dispatch_declines_the_small_degree_hooks() {
    fn check<C: Gf2mWideConfig<1>>() {
        let n = 32;
        let word = |index: usize| ((index * 7 + 3) as u64) & ((1 << C::M) - 1);
        let a = FieldMatrix::<Gf2mWide<1, C>>::from_row_major(
            n,
            n,
            (0..n * n).map(|i| Gf2mWide::from_u64(word(i))).collect(),
        );
        let forced_words: Vec<Gf2mWide<1, ScalarDispatch<C>>> =
            (0..n * n).map(|i| Gf2mWide::from_u64(word(i))).collect();
        let forced = FieldMatrix::from_row_major(n, n, forced_words.iter().copied().collect());
        let mut out = a.clone();
        let used = Gf2mWide::try_simd_schur_update(
            FORCE_FUSED,
            &a.submat(.., ..),
            &a.submat(.., ..),
            &mut out.submat_mut(.., ..),
            None,
        );
        assert!(used, "admitted Schur, degree {}", C::M);

        let mut forced_out = forced.clone();
        assert!(
            !Gf2mWide::try_simd_schur_update(
                FORCE_FUSED,
                &forced.submat(.., ..),
                &forced.submat(.., ..),
                &mut forced_out.submat_mut(.., ..),
                None,
            ),
            "forced Schur, degree {}",
            C::M
        );
        assert_eq!(forced_out, forced);

        let mut part = Default::default();
        for lend in [false, true] {
            let mut product = vec![Gf2mWide::one(); n * n];
            assert!(
                !Gf2mWide::<1, ScalarDispatch<C>>::try_simd_gemm_row_major(
                    gf2_core::reference::Routes::AUTOMATIC,
                    &forced_words,
                    &forced_words,
                    n,
                    n,
                    n,
                    &mut product,
                    lend.then_some(&mut part),
                ),
                "forced GEMM, degree {}",
                C::M
            );
            assert_eq!(product, vec![Gf2mWide::one(); n * n]);
        }
    }
    for_each_small_degree!(check);
}

#[test]
fn scalar_dispatch_declines_the_word_gemm_kernels() {
    fn check<C: Gf2mWideConfig<1>>() {
        let n = 8;
        let words: Vec<Gf2mWide<1, ScalarDispatch<C>>> = (0..n * n)
            .map(|i| Gf2mWide::from_u64((i as u64 * 0x9e37) & ((1 << C::M) - 1)))
            .collect();
        assert!(
            !Gf2mWide::<1, ScalarDispatch<C>>::gemm_capability(
                gf2_core::reference::Routes::AUTOMATIC,
                n,
                n,
                n
            )
            .classical,
            "capability, degree {}",
            C::M
        );
        let mut part = Default::default();
        for lend in [false, true] {
            let mut product = vec![Gf2mWide::one(); n * n];
            assert!(
                !Gf2mWide::<1, ScalarDispatch<C>>::try_simd_gemm_row_major(
                    gf2_core::reference::Routes::AUTOMATIC,
                    &words,
                    &words,
                    n,
                    n,
                    n,
                    &mut product,
                    lend.then_some(&mut part),
                ),
                "row-major GEMM, degree {}",
                C::M
            );
            assert_eq!(product, vec![Gf2mWide::one(); n * n]);
        }
    }
    check::<DvbT2Degree16>();
    check::<Degree32>();
}

/// The word dot-product hook of every one-word carrier, dispatched or under
/// scalar dispatch, gives the per-element scalar sum.
#[test]
fn word_dot_product_matches_scalar_sum_on_every_lane() {
    #[cfg(feature = "simd")]
    gf2_kernels_simd::contract::require_detected(
        "pclmulqdq+sse4.1",
        gf2_kernels_simd::gf2m::detect(),
    );
    fn check<C: Gf2mWideConfig<1>>() {
        let len = 65;
        let word = |i: usize, step: u64| (i as u64 * step + 3) & ((1 << C::M) - 1);
        let a: Vec<Gf2mWide<1, C>> = (0..len)
            .map(|i| Gf2mWide::from_u64(word(i, 0x9e37)))
            .collect();
        let b: Vec<Gf2mWide<1, C>> = (0..len)
            .map(|i| Gf2mWide::from_u64(word(i, 0x7f4b)))
            .collect();
        let sum = Gf2mWide::try_gf2m_word_dot_product(&a, &b, &Gf2mWide::zero())
            .expect("the dispatched carrier accepts");
        let forced = |v: &[Gf2mWide<1, C>]| -> Vec<Gf2mWide<1, ScalarDispatch<C>>> {
            v.iter().map(|x| Gf2mWide::from_u64(x.words()[0])).collect()
        };
        let (fa, fb) = (forced(&a), forced(&b));
        let forced_sum = Gf2mWide::try_gf2m_word_dot_product(&fa, &fb, &Gf2mWide::zero())
            .expect("the portable lane accepts");
        let scalar = fa
            .iter()
            .zip(&fb)
            .fold(Gf2mWide::zero(), |acc, (x, y)| acc + x.mul_ref(y));
        assert_eq!(scalar.words(), sum.words(), "degree {}", C::M);
        assert_eq!(scalar.words(), forced_sum.words(), "degree {}", C::M);

        let field = Gf2mField::new(C::M, (1 << C::M) | C::MODULUS[0]);
        let scalar_field = field.clone().with_scalar_dispatch(true);
        let runtime = |f: &Gf2mField, v: &[Gf2mWide<1, C>]| -> Vec<Gf2mElement> {
            v.iter().map(|x| f.element(x.words()[0])).collect()
        };
        for f in [&field, &scalar_field] {
            assert!(Gf2mElement::try_gf2m_word_dot_product(
                &runtime(f, &a),
                &runtime(f, &b),
                &f.zero(),
            )
            .is_some_and(|v| v.value() == sum.words()[0]));
        }
    }
    check::<Poly11d>();
    check::<DvbT2Degree16>();
    check::<Degree32>();
}

/// The one-byte carrier declines its byte-region hooks under scalar dispatch
/// and its products equal the dispatched carrier's.
#[test]
fn scalar_dispatch_declines_the_gf256_byte_hooks() {
    type Dispatched = Gf256<Poly11d>;
    type Forced = Gf256<ScalarDispatch<Poly11d>>;
    let n = 65;
    let bytes = |step: usize| -> Vec<u8> { (0..n * n).map(|i| (i * step + 7) as u8).collect() };
    let (left, right) = (bytes(37), bytes(53));
    let a: Vec<Dispatched> = left.iter().map(|&v| Gf256::new(v)).collect();
    let b: Vec<Dispatched> = right.iter().map(|&v| Gf256::new(v)).collect();
    let fa: Vec<Forced> = left.iter().map(|&v| Gf256::new(v)).collect();
    let fb: Vec<Forced> = right.iter().map(|&v| Gf256::new(v)).collect();

    assert_eq!(Forced::try_simd_dot_product(&fa[..n], &fb[..n]), None);
    let mut y = b[..n].to_vec();
    assert!(Dispatched::try_simd_axpy(
        gf2_core::reference::Routes::AUTOMATIC,
        &mut y,
        &a[1],
        &a[..n]
    ));
    let mut fy = fb[..n].to_vec();
    assert!(
        !Forced::try_simd_axpy(
            gf2_core::reference::Routes::AUTOMATIC,
            &mut fy,
            &fa[1],
            &fa[..n]
        ),
        "forced axpy"
    );
    assert_eq!(fy, fb[..n], "a declined axpy leaves its destination");

    y.copy_from_slice(&b[..n]);
    assert!(Dispatched::try_simd_scale(&mut y, &a[1]));
    assert!(!Forced::try_simd_scale(&mut fy, &fa[1]));
    assert_eq!(fy, fb[..n], "a declined scale leaves its destination");
    let mut row = FieldMatrix::from_rows(vec![fy.into()]);
    row.scale_row(0, fa[1]);
    for (actual, expected) in row.row(0).iter().zip(y) {
        assert_eq!(actual.value(), expected.value());
    }

    let mut out = vec![Dispatched::zero(); n * n];
    // A lent part serves one field type.
    let mut part = Default::default();
    let mut forced_part = Default::default();
    for lend in [false, true] {
        assert!(Dispatched::try_simd_gemm_row_major(
            gf2_core::reference::Routes::AUTOMATIC,
            &a,
            &b,
            n,
            n,
            n,
            &mut out,
            lend.then_some(&mut part)
        ));
        let mut fout = vec![Forced::one(); n * n];
        assert!(
            !Forced::try_simd_gemm_row_major(
                gf2_core::reference::Routes::AUTOMATIC,
                &fa,
                &fb,
                n,
                n,
                n,
                &mut fout,
                lend.then_some(&mut forced_part)
            ),
            "forced row-major GEMM"
        );
        assert!(
            !Forced::try_simd_gemm_classical(
                gf2_core::reference::Routes::AUTOMATIC,
                &fa,
                &fb,
                n,
                n,
                n,
                &mut fout,
                lend.then_some(&mut forced_part)
            ),
            "forced classical GEMM"
        );
        assert_eq!(fout, vec![Forced::one(); n * n]);
    }

    let product = gemm(
        &FieldMatrix::from_row_major(n, n, a.into()),
        &FieldMatrix::from_row_major(n, n, b.into()),
    );
    let forced = gemm(
        &FieldMatrix::from_row_major(n, n, fa.into()),
        &FieldMatrix::from_row_major(n, n, fb.into()),
    );
    for i in 0..n {
        let expected: Vec<u8> = product.row(i).iter().map(|v| v.value()).collect();
        let got: Vec<u8> = forced.row(i).iter().map(|v| v.value()).collect();
        assert_eq!(got, expected, "row {i}");
    }
}

/// A scalar-dispatch runtime field keeps its byte products and its vector
/// dot product off the vector kernels the dispatched field runs.
#[test]
fn scalar_dispatch_keeps_the_runtime_field_off_the_vector_kernels() {
    let field = Gf2mField::gf256();
    let scalar_field = field.clone().with_scalar_dispatch(true);
    let n = 65;
    let a: Vec<u8> = (0..n * n).map(|i| (i * 37 + 13) as u8).collect();
    let b: Vec<u8> = (0..n * n).map(|i| (i * 53 + 7) as u8).collect();
    let vector_host = cfg!(feature = "simd")
        && gf2_kernels_simd::gf256_region::detect().is_some_and(|fns| fns.gemm_strip > 1);

    let mut c = vec![0; n * n];
    field.gf256_gemm(n, n, n, &a, &b, &mut c);
    if vector_host {
        assert_eq!(take_last_gf256_gemm_route(), Some(Gf256GemmRoute::Vector));
    }
    let mut forced = vec![0; n * n];
    scalar_field.gf256_gemm(n, n, n, &a, &b, &mut forced);
    assert_eq!(
        take_last_gf256_gemm_route(),
        Some(Gf256GemmRoute::Scalar),
        "forced byte product"
    );
    assert_eq!(forced, c);
    scalar_field.gf256_gemm_transposed(n, n, n, &a, &b, &mut forced);
    assert_eq!(
        take_last_gf256_gemm_route(),
        Some(Gf256GemmRoute::Scalar),
        "forced transposed byte product"
    );

    // A field without tables multiplies through its cached kernels.
    let plain = Gf2mField::new(16, (1 << 16) | DvbT2Degree16::MODULUS[0]);
    let scalar_plain = plain.clone().with_scalar_dispatch(true);
    let clmul_host = cfg!(feature = "simd")
        && gf2_kernels_simd::gf2m::detect()
            .is_some_and(|fns| fns.clmul_fn.is_some() && fns.clmul_batch_fn.is_some());
    let vector = |f: &Gf2mField, step: u64| -> FieldVec<Gf2mElement> {
        (0..300u64)
            .map(|i| f.element((i * step + 5) & 0xffff))
            .collect()
    };
    reset_max_effective_dot_chunk_len();
    let dot = vector(&plain, 37).simd_dot(&vector(&plain, 53));
    assert_eq!(max_effective_dot_chunk_len() > 0, clmul_host);
    reset_max_effective_dot_chunk_len();
    let forced_dot = vector(&scalar_plain, 37).simd_dot(&vector(&scalar_plain, 53));
    assert_eq!(
        max_effective_dot_chunk_len(),
        0,
        "forced vector dot product"
    );
    assert_eq!(forced_dot.value(), dot.value());
}

#[test]
fn runtime_degree_eight_dispatches_packed_elimination() {
    {
        let field = Gf2mField::gf256();
        assert_eq!(
            Gf2mElement::simd_ple_panel_lane(Gf256Product::Classical, None),
            None
        );
        assert_eq!(
            Gf2mElement::simd_ple_panel_lane(Gf256Product::Classical, Some(&field.element(0))),
            Some(PlePanelLane::Byte)
        );
        let mut panel = [
            field.element(9),
            field.element(0),
            field.element(7),
            field.element(1),
        ];
        let mut perm = [0, 1];
        let mut pivots = vec![0];
        assert_eq!(
            Gf2mElement::try_simd_ple_panel_base(
                Gf256Product::Classical,
                &mut panel,
                2,
                2,
                1,
                2,
                &mut perm,
                &mut pivots,
                None,
            ),
            Some(1)
        );
        assert_eq!(perm, [1, 0]);
        assert_eq!(pivots, [0, 1]);
        assert_eq!(panel.map(|cell| cell.value()), [7, 1, 9, 0]);
        let mut zero_panel = [field.element(0), field.element(0)];
        assert_eq!(
            Gf2mElement::try_simd_ple_panel_base(
                Gf256Product::Classical,
                &mut zero_panel,
                1,
                2,
                0,
                1,
                &mut perm,
                &mut pivots,
                None,
            ),
            Some(0)
        );
        assert_eq!(perm, [1, 0]);
        assert_eq!(pivots, [0, 1]);
        for field in [
            Gf2mField::new(8, 0x12b),
            field.clone(),
            Gf2mField::new(8, 0x100 | Poly11b::MODULUS[0]),
        ] {
            check_runtime_schur(CLASSICAL, &field, true);
        }
        check_runtime_declines(
            Routes::AUTOMATIC,
            Gf256Product::Classical,
            field.with_scalar_dispatch(true).element(5),
        );
        check_runtime_declines(
            Routes::AUTOMATIC,
            Gf256Product::Classical,
            Gf2mField::new(4, 0x13).element(5),
        );
        check_runtime_declines(
            Routes::AUTOMATIC,
            Gf256Product::Classical,
            Gf2mField::gf65536().element(5),
        );
        check_runtime_declines(
            Routes::AUTOMATIC,
            Gf256Product::Classical,
            scalar_field::<Poly11d>().element(5),
        );
    }

    {
        let field = Gf2mField::gf256();
        check_runtime_declines(Routes::AUTOMATIC, Gf256Product::PerCell, field.element(5));
        check_runtime_schur(PER_CELL, &field, false);
        reset_max_effective_panel_dispatch_cols();
        check_runtime_elimination::<Poly11d>(PER_CELL, false);
    }
}

fn check_runtime_declines<F: FiniteField>(routes: Routes, product: Gf256Product, sample: F) {
    let routes = routes.with_gf256_product(product);
    assert_eq!(F::simd_ple_panel_lane(product, Some(&sample)), None);
    let panel = [sample.zero_like(), sample.clone()];
    let mut actual = panel.clone();
    let mut perm = [0, 1];
    let mut pivots = vec![9];
    assert_eq!(
        F::try_simd_ple_panel_base(
            product,
            &mut actual,
            1,
            2,
            0,
            1,
            &mut perm,
            &mut pivots,
            None
        ),
        None
    );
    assert_eq!(actual, panel);
    assert_eq!(perm, [0, 1]);
    assert_eq!(pivots, [9]);

    let n = 65;
    let a = FieldMatrix::new(n, n, sample);
    let mut out = a.clone();
    for choice in [routes, routes.with_fused_admission(MIN_VOLUME)] {
        assert!(!F::try_simd_schur_update(
            choice,
            &a.submat(.., ..),
            &a.submat(.., ..),
            &mut out.submat_mut(.., ..),
            None,
        ));
        assert_eq!(out, a);
    }
    for diagonal in [UnitDiag::Stored, UnitDiag::Implicit] {
        assert!(!leaf::<F, true>(routes, &a, &mut out, diagonal));
        assert!(!leaf::<F, false>(routes, &a, &mut out, diagonal));
    }
    assert_eq!(out, a);
}

fn bytes<F: FiniteField>(m: &FieldMatrix<F>, byte: impl Fn(&F) -> u8) -> Vec<u8> {
    (0..m.rows())
        .flat_map(|i| m.row(i).iter().map(&byte))
        .collect()
}

/// Offers `a · x = b` to the triangular leaf hook, which solves in place of `b`.
fn leaf<F: FiniteField, const UPPER: bool>(
    routes: Routes,
    a: &FieldMatrix<F>,
    b: &mut FieldMatrix<F>,
    diagonal: UnitDiag,
) -> bool {
    F::try_triangular_leaf::<UPPER>(
        routes.with_fused_admission(MIN_VOLUME),
        &a.submat(.., ..),
        &mut b.submat_mut(.., ..),
        None,
        diagonal,
    )
}

/// A seeded `n × n` matrix over GF(2^8) whose diagonal is nonzero, or zero in
/// every third row when `singular`. The triangle a solve leaves unread keeps
/// its seeded entries.
fn triangular_fixture(n: usize, singular: bool) -> FieldMatrix<Gf256<Poly11d>> {
    let mut a = field_matrix_from_seed(&Gf256::<Poly11d>::zero(), n, n, 0x13);
    for i in 0..n {
        let diagonal = if singular && i % 3 == 1 {
            0
        } else {
            a.get(i, i).value().max(1)
        };
        a.set(i, i, Gf256::new(diagonal));
    }
    a
}

fn check_runtime_leaf<const UPPER: bool>(
    field: &Gf2mField,
    a: &FieldMatrix<Gf256<Poly11d>>,
    b: &FieldMatrix<Gf256<Poly11d>>,
    diagonal: UnitDiag,
) {
    let to_runtime = |m: &FieldMatrix<Gf256<Poly11d>>| {
        map_matrix(m, field.element(0), |x| field.element(x.value().into()))
    };
    let solve = |a: FieldMatrix<Gf2mElement>, b: FieldMatrix<Gf2mElement>| {
        std::panic::catch_unwind(move || {
            let mut x = b;
            let used = leaf::<_, UPPER>(CLASSICAL, &a, &mut x, diagonal);
            (used, bytes(&x, |v| v.value() as u8))
        })
        .map_err(|_| ())
    };
    let constant = std::panic::catch_unwind(|| {
        let mut x = b.clone();
        let used = leaf::<_, UPPER>(CLASSICAL, a, &mut x, diagonal);
        (used, bytes(&x, |v| v.value()))
    })
    .map_err(|_| ());
    let runtime = solve(to_runtime(a), to_runtime(b));
    let n = a.rows();
    let context = format!("upper {UPPER}, order {n}, {diagonal:?}");
    assert_eq!(runtime, constant, "{context}");
    let singular = diagonal == UnitDiag::Stored && (0..n).any(|i| a.get(i, i).is_zero());
    assert_eq!(runtime.is_err(), singular, "{context}");
    if let Ok((used, _)) = &runtime {
        assert_eq!(*used, n != 0, "{context}");
    }
    if let Ok((false, x)) = &runtime {
        assert_eq!(x, &bytes(b, |v| v.value()));
    }
    // The generic substitution of the scalar-dispatch field agrees.
    if diagonal == UnitDiag::Stored && matches!(runtime, Ok((true, _))) {
        let scalar = field.clone().with_scalar_dispatch(true);
        let a = map_matrix(a, scalar.element(0), |x| scalar.element(x.value().into()));
        let mut x = map_matrix(b, scalar.element(0), |x| scalar.element(x.value().into()));
        if UPPER {
            gf2_core::field::triangular::trsm_upper(a.submat(.., ..), x.submat_mut(.., ..));
        } else {
            gf2_core::field::triangular::trsm_lower(a.submat(.., ..), x.submat_mut(.., ..));
        }
        let generic = bytes(&x, |v| v.value() as u8);
        assert_eq!(runtime.map(|r| r.1), Ok(generic), "{context}");
    }
}

#[test]
fn runtime_degree_eight_takes_packed_triangular_leaf() {
    let field = Gf2mField::gf256();
    for n in [0usize, 1, 63, 64, 65] {
        let b = field_matrix_from_seed(&Gf256::<Poly11d>::zero(), n, n + 2, 0x31);
        for singular in [false, true] {
            let a = triangular_fixture(n, singular);
            for diagonal in [UnitDiag::Stored, UnitDiag::Implicit] {
                check_runtime_leaf::<true>(&field, &a, &b, diagonal);
                check_runtime_leaf::<false>(&field, &a, &b, diagonal);
            }
        }
    }
}

/// Writes `cell` at `(row, col)` of the triangle an `UPPER` solve reads.
fn set_read<F: FiniteField, const UPPER: bool>(
    a: &mut FieldMatrix<F>,
    (row, col): (usize, usize),
    cell: F,
) {
    if UPPER {
        a.set(col, row, cell);
    } else {
        a.set(row, col, cell);
    }
}

fn check_runtime_leaf_contexts<const UPPER: bool>() {
    let field = Gf2mField::gf256();
    let n = 65;
    let to_runtime = |m: &FieldMatrix<Gf256<Poly11d>>| {
        map_matrix(m, field.element(0), |x| field.element(x.value().into()))
    };
    let a = to_runtime(&triangular_fixture(n, false));
    let b = to_runtime(&field_matrix_from_seed(
        &Gf256::<Poly11d>::zero(),
        n,
        n + 2,
        0x31,
    ));
    // `(row, col)` with `row >= col` lies in the lower triangle.
    let in_a = [(0, 0), (n / 2, n / 2), (n - 1, 0), (n / 2, n / 4)];
    let in_b = [(n / 2, n / 2), (0, n + 1), (n - 1, 0)];
    let run = |a: &FieldMatrix<Gf2mElement>, b: &FieldMatrix<Gf2mElement>| {
        let mut x = b.clone();
        (leaf::<_, UPPER>(CLASSICAL, a, &mut x, UnitDiag::Stored), x)
    };
    let expected = run(&a, &b);
    assert!(expected.0);
    for at in in_a {
        let mut foreign_a = a.clone();
        let cell = foreign(&field);
        set_read::<_, UPPER>(&mut foreign_a, at, cell);
        assert_eq!(run(&foreign_a, &b), (false, b.clone()), "a at {at:?}");
    }
    for (row, col) in in_b {
        let mut foreign_b = b.clone();
        foreign_b.set(row, col, foreign(&field));
        assert_eq!(
            run(&a, &foreign_b),
            (false, foreign_b.clone()),
            "b at {:?}",
            (row, col)
        );
    }
    // A separately constructed equal field stays on the packed path.
    let separate = Gf2mField::gf256();
    for (row, col) in in_a {
        let (i, j) = if UPPER { (col, row) } else { (row, col) };
        let mut mixed_a = a.clone();
        mixed_a.set(i, j, separate.element(a.get(i, j).value()));
        let mut mixed_b = b.clone();
        mixed_b.set(row, col, separate.element(b.get(row, col).value()));
        assert_eq!(
            run(&mixed_a, &mixed_b),
            expected,
            "separate field at {:?}",
            (i, j)
        );
    }
}

#[test]
fn runtime_triangular_leaf_declines_interior_foreign_context() {
    check_runtime_leaf_contexts::<true>();
    check_runtime_leaf_contexts::<false>();
}

fn check_runtime_schur(routes: Routes, field: &Gf2mField, accepted: bool) {
    for choice in [routes, routes.with_fused_admission(MIN_VOLUME)] {
        check_runtime_schur_under(choice, field, accepted);
    }
}

fn check_runtime_schur_under(routes: Routes, field: &Gf2mField, accepted: bool) {
    let n = 65;
    let a = field_matrix_from_seed(&field.element(0), n + 2, n + 3, 0x13);
    let b = field_matrix_from_seed(&field.element(0), n + 2, n + 3, 0x31);
    let mut out = FieldMatrix::new(n + 2, n + 3, field.element(5));
    let mut expected = out.clone();
    let rows = 1..n + 1;
    let cols = 2..n + 2;
    let av = a.submat(rows.clone(), cols.clone());
    let bv = b.submat(rows.clone(), cols.clone());

    if accepted {
        let scalar = field.clone().with_scalar_dispatch(true);
        let as_scalar = |matrix: &FieldMatrix<Gf2mElement>| {
            map_matrix(matrix, scalar.element(0), |x| scalar.element(x.value()))
        };
        let product = gemm(&as_scalar(&av.to_owned()), &as_scalar(&bv.to_owned()));
        for row in 0..n {
            for col in 0..n {
                expected.set(
                    row + 1,
                    col + 2,
                    field.element(5 ^ product.get(row, col).value()),
                );
            }
        }
    }
    assert_eq!(
        Gf2mElement::try_simd_schur_update(
            routes,
            &av,
            &bv,
            &mut out.submat_mut(rows.clone(), cols.clone()),
            None,
        ),
        accepted,
    );
    assert_eq!(out, expected);

    if accepted {
        // A separately constructed equal field stays on the packed path.
        let separate = Gf2mField::new(8, 0x100 | field.modulus_tail());
        for operand in 0..3 {
            let run = |cell: Gf2mElement| {
                let (mut a, mut b, mut out) = (a.clone(), b.clone(), out.clone());
                [&mut a, &mut b, &mut out][operand].set(n, 2, cell);
                let used = Gf2mElement::try_simd_schur_update(
                    routes,
                    &a.submat(rows.clone(), cols.clone()),
                    &b.submat(rows.clone(), cols.clone()),
                    &mut out.submat_mut(rows.clone(), cols.clone()),
                    None,
                );
                (used, out)
            };
            let packed = run(separate.element(5));
            assert!(packed.0, "operand {operand}");
            assert_eq!(packed, run(field.element(5)));
        }
    }
}

/// An element of another degree-8 field.
fn foreign(field: &Gf2mField) -> Gf2mElement {
    let [d, b] = [Poly11d::MODULUS[0], Poly11b::MODULUS[0]];
    let tail = if field.modulus_tail() == d { b } else { d };
    Gf2mField::new(8, 0x100 | tail).element(7)
}

#[test]
fn runtime_schur_declines_interior_foreign_context() {
    let field = Gf2mField::gf256();
    let n = 65;
    let a = field_matrix_from_seed(&field.element(0), n, n, 0x13);
    let b = field_matrix_from_seed(&field.element(0), n, n, 0x31);
    let out = FieldMatrix::new(n, n, field.element(5));
    for operand in 0..3 {
        for (row, col) in [(n / 2, n / 2), (0, n - 1), (n - 1, 1)] {
            let (mut a, mut b, mut out) = (a.clone(), b.clone(), out.clone());
            [&mut a, &mut b, &mut out][operand].set(row, col, foreign(&field));
            let expected = out.clone();
            assert!(
                !Gf2mElement::try_simd_schur_update(
                    CLASSICAL.with_fused_admission(MIN_VOLUME),
                    &a.submat(.., ..),
                    &b.submat(.., ..),
                    &mut out.submat_mut(.., ..),
                    None,
                ),
                "operand {operand} at ({row}, {col})"
            );
            assert_eq!(out, expected);
        }
    }
}

#[test]
fn runtime_panel_declines_interior_foreign_context() {
    let field = Gf2mField::gf256();
    let (m, cols) = (4, 5);
    let panel: Vec<_> = (0..m * cols).map(|i| field.element(1 + i as u64)).collect();
    for (row, col) in [(1, 2), (3, 1), (0, 3)] {
        let mut actual = panel.clone();
        actual[row * cols + col] = foreign(&field);
        let before = actual.clone();
        let mut perm = [0, 1, 2, 3];
        let mut pivots = vec![];
        assert_eq!(
            Gf2mElement::try_simd_ple_panel_base(
                Gf256Product::Classical,
                &mut actual,
                cols,
                m,
                0,
                cols,
                &mut perm,
                &mut pivots,
                None
            ),
            None,
            "foreign element at ({row}, {col})"
        );
        assert_eq!(actual, before);
        assert_eq!(perm, [0, 1, 2, 3]);
        assert!(pivots.is_empty());
    }
}

/// Elimination over a matrix holding an element of another field fails as the
/// scalar path does, wherever the element sits.
#[test]
fn runtime_elimination_with_foreign_element_matches_scalar_path() {
    let field = Gf2mField::gf256();
    let scalar = field.clone().with_scalar_dispatch(true);
    let n = 65;
    let base = field_matrix_with_rank_from_seed(&Gf256::<Poly11d>::zero(), n, n, n, 0x13);
    for (row, col) in [(n / 2, n / 2), (n - 1, n - 2)] {
        for op in 0..3 {
            let outcome = |field: &Gf2mField| {
                let mut m =
                    map_matrix(&base, field.element(0), |x| field.element(x.value().into()));
                m.set(row, col, foreign(field));
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match op {
                    0 => format!("{:?}", CLASSICAL.on(&m).ple().into_factors().1),
                    1 => format!("{:?}", CLASSICAL.on(&m).rref_with_metadata()),
                    _ => format!("{:?}", CLASSICAL.on(&m).inv()),
                }))
                .map_err(|_| ())
            };
            assert_eq!(
                outcome(&field),
                outcome(&scalar),
                "op {op}, foreign element at ({row}, {col})"
            );
        }
    }
}

#[test]
fn runtime_panel_of_equal_separate_fields_matches_const_type() {
    let field = Gf2mField::gf256();
    let separate = Gf2mField::gf256();
    let (m, cols) = (4, 5);
    let bytes: Vec<u8> = (0..m * cols).map(|i| (37 * i + 1) as u8).collect();
    let mut runtime: Vec<_> = bytes
        .iter()
        .enumerate()
        .map(|(i, &b)| [&field, &separate][usize::from(i == 7)].element(b.into()))
        .collect();
    let mut constant: Vec<_> = bytes.iter().map(|&b| Gf256::<Poly11d>::new(b)).collect();
    let (mut runtime_perm, mut const_perm) = ([0, 1, 2, 3], [0, 1, 2, 3]);
    let (mut runtime_pivots, mut const_pivots) = (vec![], vec![]);
    let rank = Gf2mElement::try_simd_ple_panel_base(
        Gf256Product::Classical,
        &mut runtime,
        cols,
        m,
        0,
        cols,
        &mut runtime_perm,
        &mut runtime_pivots,
        None,
    );
    assert!(rank.is_some());
    assert_eq!(
        rank,
        Gf256::<Poly11d>::try_simd_ple_panel_base(
            Gf256Product::Classical,
            &mut constant,
            cols,
            m,
            0,
            cols,
            &mut const_perm,
            &mut const_pivots,
            None,
        )
    );
    assert_eq!((runtime_perm, runtime_pivots), (const_perm, const_pivots));
    let values = |v: &[Gf2mElement]| v.iter().map(|x| x.value() as u8).collect::<Vec<_>>();
    assert_eq!(
        values(&runtime),
        constant.iter().map(|x| x.value()).collect::<Vec<_>>()
    );
}

fn check_runtime_elimination<C: Gf2mWideConfig<1>>(routes: Routes, classical: bool) {
    type Runtime = FieldMatrix<Gf2mElement>;
    let field = Gf2mField::new(8, 0x100 | C::MODULUS[0]);
    let scalar = field.clone().with_scalar_dispatch(true);
    let narrow = |a: &Runtime| map_matrix(a, Gf256::<C>::zero(), |x| Gf256::new(x.value() as u8));
    for (n, rank, gaps) in [0usize, 1, 63, 64, 65]
        .into_iter()
        .flat_map(|n| [(n, 0), (n, n / 2), (n, n)])
        .flat_map(|(n, rank)| [(n, rank, false), (n, rank, true)])
    {
        let mut a = field_matrix_with_rank_from_seed(&Gf256::<C>::zero(), n, n, rank, 0x13);
        if n > 1 {
            a.swap_rows(0, n - 1);
        }
        if gaps {
            // Zero columns split the pivots into runs.
            for (i, j) in (0..n).flat_map(|i| (0..n).step_by(5).map(move |j| (i, j))) {
                a.set(i, j, Gf256::zero());
            }
        }
        let (p, l, e) = a.clone().ple().into_factors();
        let rank = e.rows();
        let rref = a.rref_with_metadata();
        let inv = a.inv();
        for (field, expect_panel) in [(&field, classical), (&scalar, false)] {
            let runtime = map_matrix(&a, field.element(0), |x| field.element(x.value().into()));
            reset_max_effective_panel_dispatch_cols();
            let ple = routes.on(&runtime).ple();
            if n == 65 && rank == n {
                assert_eq!(max_effective_panel_dispatch_cols().is_some(), expect_panel);
            }
            assert_eq!(ple.rank(), rank);
            let (rp, rl, re) = ple.into_factors();
            assert_eq!(
                (rp, narrow(&rl), narrow(&re)),
                (p.clone(), l.clone(), e.clone())
            );
            let reduced = routes.on(&runtime).rref_with_metadata();
            assert_eq!(narrow(&reduced.matrix), rref.matrix);
            assert_eq!(reduced.rank, rref.rank);
            assert_eq!(reduced.pivot_cols, rref.pivot_cols);
            assert_eq!(reduced.row_perm, rref.row_perm);
            assert_eq!(routes.on(&runtime).inv().as_ref().map(narrow), inv);
        }
    }
}

#[test]
fn runtime_elimination_matches_const_on_identical_fixtures() {
    check_runtime_elimination::<Poly11d>(CLASSICAL, true);
    check_runtime_elimination::<Poly12b>(CLASSICAL, true);
    check_runtime_elimination::<Poly11b>(CLASSICAL, true);
}

mod forced_skinny {
    use super::*;

    #[test]
    fn runtime_forced_skinny_elimination() {
        let forced = FORCED.with_gf256_product(Gf256Product::PerCell);
        let field = Gf2mField::new(8, 0x12b);
        check_runtime_schur(forced, &field, true);
        check_runtime_declines(
            FORCED,
            Gf256Product::PerCell,
            field.with_scalar_dispatch(true).element(5),
        );
        check_runtime_elimination::<Poly11d>(forced, false);
        check_runtime_elimination::<Poly12b>(forced, false);

        check_forced_solves();
    }

    /// The forced route replaces the byte product in the updates of a solve.
    fn check_forced_solves() {
        use gf2_core::field::matrix::{MatView, MatViewMut};
        use gf2_core::reference::{trsm_lower, trsm_upper};
        type Solve = fn(Routes, MatView<'_, Gf2mElement>, MatViewMut<'_, Gf2mElement>);
        let (field, n) = (Gf2mField::gf256(), 64);
        let b = field_matrix_from_seed(&field.element(0), n, n, 0x31);
        for (upper, solve) in [(false, trsm_lower as Solve), (true, trsm_upper)] {
            let mut a = field_matrix_from_seed(&field.element(0), n, n, 0x13);
            for i in 0..n {
                a.set(i, i, field.element(3));
                for j in (0..n).filter(|&j| j != i && (j < i) == upper) {
                    a.set(i, j, field.element(0));
                }
            }
            let mut x = b.clone();
            take_last_gf256_gemm_route();
            solve(
                FORCED.with_gf256_product(Gf256Product::Classical),
                a.submat(.., ..),
                x.submat_mut(.., ..),
            );
            assert_eq!(take_last_gf256_gemm_route(), None, "upper {upper}");
            assert_eq!(gemm(&a, &x), b, "upper {upper}");
        }
    }
}

mod forced_skinny_foreign {
    use super::*;

    #[test]
    fn runtime_forced_skinny_schur_declines_interior_foreign_context() {
        let forced = FORCED.with_gf256_product(Gf256Product::PerCell);
        let field = Gf2mField::new(8, 0x12b);
        // The AXPY threshold is independent of Schur admission.
        assert_eq!(gemm_axpy_route(16, 16, 16), GemmAxpyRoute::WholeGemm);
        assert_eq!(gemm_axpy_route(15, 15, 15), GemmAxpyRoute::PerCell);
        for n in [65, 16, 15] {
            let a = field_matrix_from_seed(&field.element(0), n, n, 0x13);
            let b = field_matrix_from_seed(&field.element(0), n, n, 0x31);
            let out = FieldMatrix::new(n, n, field.element(5));
            for (in_a, in_b, in_out) in [
                (true, false, false),
                (false, true, false),
                (true, true, false),
                (false, false, true),
            ] {
                for (row, col) in [(n / 2, n / 2), (0, n - 1), (n - 1, 1)] {
                    let (mut a, mut b, mut out) = (a.clone(), b.clone(), out.clone());
                    for (hit, matrix) in [(in_a, &mut a), (in_b, &mut b), (in_out, &mut out)] {
                        if hit {
                            matrix.set(row, col, foreign(&field));
                        }
                    }
                    let expected = out.clone();
                    for routes in [forced, forced.with_fused_admission(MIN_VOLUME)] {
                        assert!(
                            !Gf2mElement::try_simd_schur_update(
                                routes,
                                &a.submat(.., ..),
                                &b.submat(.., ..),
                                &mut out.submat_mut(.., ..),
                                None,
                            ),
                            "order {n}, a {in_a}, b {in_b}, out {in_out} at ({row}, {col})"
                        );
                        assert_eq!(out, expected);
                    }
                }
            }
        }
    }
}

#[test]
fn matrix_products_and_elimination_match_scalar_across_worker_counts() {
    let check = || {
        for_each_small_degree!(check_matrices);
        check_matrices::<Poly11b>();
        check_matrices::<Poly11d>();
        check_matrices::<DvbT2Degree16>();
        check_matrices::<Degree32>();
    };
    #[cfg(feature = "parallel")]
    for workers in [1, 2] {
        rayon::ThreadPoolBuilder::new()
            .num_threads(workers)
            .build()
            .unwrap()
            .install(check);
    }
    #[cfg(not(feature = "parallel"))]
    check();
}

#[test]
fn small_degree_elimination_per_cell_fallback_matches_scalar() {
    fn baseline<C: Gf2mWideConfig<1>>() {
        check_routes::<C>(Routes::AUTOMATIC, SkinnyOutput::Baseline);
    }
    for_each_small_degree!(baseline);
}

fn check_byte_matrices<C: Gf2mWideConfig<1>>() {
    let narrow =
        |a: &FieldMatrix<Gf2mWide<1, C>>| map_matrix(a, Gf2mByte::zero(), |x| Gf2mByte::from(*x));
    assert_eq!(
        Gf2mByte::<C>::simd_ple_panel_lane(Gf256Product::Automatic, None),
        Gf2mWide::<1, C>::simd_ple_panel_lane(Gf256Product::Automatic, None)
    );
    for n in [0usize, 1, 15, 16, 17, 63, 64, 65] {
        let w = gf2m_wide_1_matrix_from_seed::<C>(n, n, 0x13);
        let b = gf2m_wide_1_matrix_from_seed::<C>(n, n, 0x31);
        assert_eq!(gemm(&narrow(&w), &narrow(&b)), narrow(&gemm(&w, &b)));
        let rhs = gf2_core::bench_seed::gf2m_wide_1_vec_from_seed::<C>(n, 123);
        let to_byte = |x: &Gf2mWide<1, C>| Gf2mByte::from(*x);
        for rank in [n, n.saturating_sub(1)] {
            let mut w =
                field_matrix_with_rank_from_seed(&Gf2mWide::<1, C>::zero(), n, n, rank, 0x13);
            if n > 1 {
                w.swap_rows(0, n - 1);
            }
            let a = narrow(&w);
            let wide = w.clone().ple();
            let byte = a.clone().ple();
            assert_eq!((wide.rank(), byte.rank()), (rank, rank));
            let (p, l, e) = wide.into_factors();
            assert_eq!(byte.into_factors(), (p, narrow(&l), narrow(&e)));
            let (reduced, r) = w.rref();
            assert_eq!(a.rref(), (narrow(&reduced), r));
            assert_eq!(a.inv(), w.inv().as_ref().map(narrow));
            assert_eq!(
                a.solve(&rhs.map(to_byte)),
                w.solve(&rhs).map(|v| v.map(to_byte))
            );
        }
    }
}

#[test]
fn byte_matrices_agree_with_wide_at_boundary_orders() {
    for_each_small_degree!(check_byte_matrices);
    check_byte_matrices::<Poly11d>();
}

#[test]
fn scalar_byte_hooks_decline() {
    fn check_hooks<F: gf2_core::field::ConstField>() {
        let n = 65;
        let a = FieldMatrix::new(n, n, F::one());
        let mut out = a.clone();
        let x = a.row(0);
        assert_eq!(F::try_simd_dot_product(x, x), None);
        assert!(!F::try_simd_axpy(
            gf2_core::reference::Routes::AUTOMATIC,
            out.row_mut(0),
            &F::one(),
            x
        ));
        let mut part = Default::default();
        for lend in [false, true] {
            assert!(!F::try_simd_gemm_row_major(
                gf2_core::reference::Routes::AUTOMATIC,
                x,
                x,
                1,
                n,
                1,
                &mut out.row_mut(0)[..1],
                lend.then_some(&mut part)
            ));
            assert_eq!(out, a);
            assert!(!F::try_simd_gemm_classical(
                gf2_core::reference::Routes::AUTOMATIC,
                x,
                x,
                1,
                n,
                1,
                &mut out.row_mut(0)[..1],
                lend.then_some(&mut part)
            ));
            assert_eq!(out, a);
        }
        assert!(F::simd_ple_panel_lane(Gf256Product::Automatic, None).is_none());
        assert_eq!(
            F::try_simd_ple_panel_base(
                Gf256Product::Automatic,
                out.row_mut(0),
                n,
                1,
                0,
                n,
                &mut [0],
                &mut vec![],
                None
            ),
            None
        );
        let view = a.submat(.., ..);
        assert!(!F::try_simd_schur_update(
            FORCE_FUSED,
            &view,
            &view,
            &mut out.submat_mut(.., ..),
            None
        ));
        for diagonal in [UnitDiag::Stored, UnitDiag::Implicit] {
            assert!(!F::try_triangular_leaf::<true>(
                FORCE_FUSED,
                &view,
                &mut out.submat_mut(.., ..),
                None,
                diagonal
            ));
            assert!(!F::try_triangular_leaf::<false>(
                FORCE_FUSED,
                &view,
                &mut out.submat_mut(.., ..),
                None,
                diagonal
            ));
        }
        assert_eq!(out, a);
    }
    fn check<C: Gf2mWideConfig<1>>() {
        check_hooks::<Gf2mByte<ScalarDispatch<C>>>();
    }
    for_each_small_degree!(check);
    check::<Poly11d>();
}

#[test]
fn checked_byte_views_reject_out_of_range_coefficients() {
    fn check<C: Gf2mWideConfig<1>>() {
        let order = 1u8 << C::M;
        for invalid in [order, 255] {
            let bytes = [0, order - 1, invalid];
            assert!(std::panic::catch_unwind(|| Gf2mByte::<C>::from_byte_slice(&bytes)).is_err());
            assert!(std::panic::catch_unwind(|| {
                let mut input = bytes;
                let _ = Gf2mByte::<C>::from_byte_slice_mut(&mut input);
            })
            .is_err());
            assert!(
                std::panic::catch_unwind(|| Gf2mByte::<C>::from_byte_vec(bytes.to_vec())).is_err()
            );
        }
    }
    for_each_small_degree!(check);
}

#[test]
fn quartic_unchecked_views_reuse_storage() {
    type F = Gf2mByte<Degree4>;
    let mut bytes = vec![0, 1, 15];
    let ptr = bytes.as_ptr();
    assert_eq!(
        F::from_byte_slice_unchecked(&bytes),
        F::from_byte_slice(&bytes)
    );
    F::from_byte_slice_mut_unchecked(&mut bytes)[1] = F::new(9);
    assert_eq!(bytes, [0, 9, 15]);
    let elements = F::from_byte_vec_unchecked(bytes);
    assert_eq!(F::as_byte_slice(&elements).as_ptr(), ptr);
    assert_eq!(F::into_byte_vec(elements), [0, 9, 15]);
}

type Degree31 = BinaryModulus<31, 0b1001>;
type Degree63 = BinaryModulus<63, 0b11>;
type Degree64 = BinaryModulus<64, 0x1b>;

#[path = "binary_extension_dispatch/two_word.rs"]
mod two_word;

type Degree65 = TwoWordModulus<65, 0x40001>;
type Degree127 = TwoWordModulus<127, 3>;
type Degree128 = TwoWordModulus<128, 0x87>;

/// A binary modulus `x^DEGREE + LOW` on two words.
struct TwoWordModulus<const DEGREE: usize, const LOW: u64>;

impl<const DEGREE: usize, const LOW: u64> Gf2mWideConfig<2> for TwoWordModulus<DEGREE, LOW> {
    const M: usize = DEGREE;
    const MODULUS: [u64; 2] = [LOW, 0];
}

/// Uniform elements of a run-time field of degree at most 64.
fn runtime_strategy(field: &Gf2mField) -> BoxedStrategy<Gf2mElement> {
    let field = field.clone();
    let mask = u64::MAX >> (64 - field.extension_degree());
    any::<u64>()
        .prop_map(move |v| field.element(v & mask))
        .boxed()
}

/// One- and two-word binary fields with partial and full high words.
#[test]
fn field_laws_and_product_sums_at_word_degrees() {
    test_const_field_axioms_with_cases(gf2m_wide_strategy::<1, BinaryModulus<2, 0b11>>(), 2, 200);
    test_const_field_axioms_with_cases(gf2m_wide_strategy::<1, DvbT2Degree16>(), 2, 200);
    test_const_field_axioms_with_cases(
        gf2m_wide_strategy::<1, ScalarDispatch<DvbT2Degree16>>(),
        2,
        200,
    );
    test_const_field_axioms_with_cases(gf2m_wide_strategy::<1, Degree31>(), 2, 200);
    test_const_field_axioms_with_cases(gf2m_wide_strategy::<1, Degree63>(), 2, 200);
    test_const_field_axioms_with_cases(gf2m_wide_strategy::<1, Degree64>(), 2, 200);
    test_const_field_axioms_with_cases(gf2m_wide_strategy::<1, ScalarDispatch<Degree64>>(), 2, 200);
    test_const_field_axioms_with_cases(gf2m_wide_strategy::<2, Degree65>(), 2, 100);
    test_const_field_axioms_with_cases(gf2m_wide_strategy::<2, Degree127>(), 2, 100);
    test_const_field_axioms_with_cases(gf2m_wide_strategy::<2, Degree128>(), 2, 100);
}

/// The run-time carrier at degrees 31, 33 and 63, and at degree 16 without
/// tables under scalar dispatch.
#[test]
fn runtime_field_laws_and_product_sums_at_word_degrees() {
    for (m, low) in [(31, 0b1001u64), (33, 1 << 13 | 1), (63, 0b11)] {
        let field = Gf2mField::new(m, 1 << m | low);
        test_field_axioms_with_cases(runtime_strategy(&field), 2, 200);
    }
    let field = Gf2mField::gf65536().with_scalar_dispatch(true);
    test_field_axioms_with_cases(runtime_strategy(&field), 2, 200);
}

/// Sparse matrix-vector and sparse-times-dense products and dense
/// matrix-vector products over `F` of degree `m` take the one-word
/// delayed-reduction route on `lane`, or on either lane when `lane` is `None`.
fn check_word_route<F: FiniteField>(
    m: usize,
    element: impl Fn(u64) -> F,
    lane: Option<WordDotLane>,
) {
    let (rows, cols) = (3, 5);
    let entry = |i: usize| element(i as u64 * 0x9e37 + 1);
    let triplets = (0..rows * cols)
        .filter(|k| k % 3 != 1)
        .map(|k| (k / cols, k % cols, entry(k)));
    let sparse = SpFieldMatrix::from_coo(rows, cols, triplets);
    let dense = FieldMatrix::from_row_major(rows, cols, (0..rows * cols).map(entry).collect());
    let x: FieldVec<F> = (0..cols).map(|i| entry(i + 7)).collect();
    let b = FieldMatrix::from_row_major(cols, 2, (0..2 * cols).map(|i| entry(i + 3)).collect());
    let check = |what: &str| {
        let taken = take_last_word_dot_lane();
        assert!(
            taken.is_some(),
            "degree {m}, {what}: the one-word route was not taken"
        );
        if lane.is_some() {
            assert_eq!(taken, lane, "degree {m}, {what}");
        }
    };
    take_last_word_dot_lane();
    let _ = sparse.matvec(&x);
    check("sparse matvec");
    let _ = sparse.matmat(&b);
    check("sparse matmat");
    let _ = dense.matvec(&x);
    check("dense matvec");
}

/// Degrees above 16, where packed log tables leave sparse products to the
/// native routes.
#[test]
fn public_products_take_the_word_route() {
    fn check<C: Gf2mWideConfig<1>>() {
        check_word_route(C::M, Gf2mWide::<1, C>::from_u64, None);
        check_word_route(
            C::M,
            Gf2mWide::<1, ScalarDispatch<C>>::from_u64,
            Some(WordDotLane::Portable),
        );
    }
    check::<Degree31>();
    check::<Degree63>();
    check::<Degree64>();
    for (m, low) in [(31, 0b1001u64), (33, 1 << 13 | 1), (63, 0b11)] {
        let field = Gf2mField::new(m, 1 << m | low);
        let mask = u64::MAX >> (64 - m);
        check_word_route(m, |v| field.element(v & mask), None);
        let scalar = field.with_scalar_dispatch(true);
        check_word_route(m, |v| scalar.element(v & mask), Some(WordDotLane::Portable));
    }
}

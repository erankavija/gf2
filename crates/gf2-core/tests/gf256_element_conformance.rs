//! The one-byte GF(2^8) element `Gf256<Cfg>` on the shared field-law suite,
//! its products under the provided configs against the runtime `Gf2mField` of
//! each modulus, and the generic `FieldVec` and `FieldMatrix` API over it
//! against the same operations over `Gf2mWide<1, Cfg>` and against the
//! byte-region API, under the 0x11B and 0x11D moduli.

#![cfg(feature = "test-support")]

use gf2_core::field::axiom_tests::test_const_field_axioms;
use gf2_core::field::matrix::{gemm, FieldMatrix};
use gf2_core::field::{FieldVec, FiniteField};
use gf2_core::gf2m::{Gf256, Gf2mField, Gf2mWide, Gf2mWideConfig, Poly11b, Poly11d};
use gf2_core::rng::Lcg;
use proptest::prelude::*;

fn byte(rng: &mut Lcg) -> u8 {
    (rng.next_u64() >> 56) as u8
}

fn narrow<Cfg: Gf2mWideConfig<1>>(bytes: &[u8]) -> FieldVec<Gf256<Cfg>> {
    bytes.iter().map(|&b| Gf256::new(b)).collect()
}

fn wide<Cfg: Gf2mWideConfig<1>>(bytes: &[u8]) -> FieldVec<Gf2mWide<1, Cfg>> {
    bytes
        .iter()
        .map(|&b| Gf2mWide::from_u64(b.into()))
        .collect()
}

fn narrow_bytes<Cfg: Gf2mWideConfig<1>>(v: &FieldVec<Gf256<Cfg>>) -> Vec<u8> {
    v.iter().map(|e| e.value()).collect()
}

fn wide_bytes<Cfg: Gf2mWideConfig<1>>(v: &FieldVec<Gf2mWide<1, Cfg>>) -> Vec<u8> {
    v.iter().map(|e| e.words()[0] as u8).collect()
}

fn matrix<F: gf2_core::field::FiniteField>(
    rows: usize,
    cols: usize,
    values: Vec<F>,
) -> FieldMatrix<F> {
    FieldMatrix::from_rows(
        values
            .chunks(cols.max(1))
            .take(rows)
            .map(|r| r.to_vec().into())
            .collect(),
    )
}

const LENGTHS: [usize; 21] = [
    0, 1, 7, 8, 9, 15, 16, 17, 31, 32, 33, 63, 64, 65, 127, 128, 129, 2051, 4095, 4096, 4097,
];

#[test]
fn the_element_is_one_byte_and_passes_the_field_laws() {
    assert_eq!(core::mem::size_of::<Gf256<Poly11d>>(), 1);
    test_const_field_axioms(any::<u8>().prop_map(Gf256::<Poly11b>::new).boxed(), 2);
    test_const_field_axioms(any::<u8>().prop_map(Gf256::<Poly11d>::new).boxed(), 2);
}

fn every_product_inverse_and_quotient_matches<Cfg: Gf2mWideConfig<1>>(field: &Gf2mField) {
    for a in 0..=255u8 {
        let (narrow, runtime) = (Gf256::<Cfg>::new(a), field.element(a.into()));
        let inverse = runtime.inv();
        assert_eq!(
            narrow.inv().map(|value| u64::from(value.value())),
            inverse.as_ref().map(|value| value.value()),
        );
        for b in 0..=255u8 {
            if let Some(reciprocal) = &inverse {
                assert_eq!(
                    u64::from((Gf256::new(b) / narrow).value()),
                    (&field.element(b.into()) * reciprocal).value(),
                    "{b:#04x} / {a:#04x}"
                );
            }
            assert_eq!(
                u64::from((narrow * Gf256::new(b)).value()),
                (&runtime * &field.element(b.into())).value(),
                "{a:#04x} * {b:#04x}"
            );
        }
    }
}

#[test]
fn byte_arithmetic_matches_the_runtime_field_of_each_modulus() {
    every_product_inverse_and_quotient_matches::<Poly11d>(&Gf2mField::gf256());
    every_product_inverse_and_quotient_matches::<Poly11b>(&Gf2mField::new(
        8,
        0x100 | Poly11b::MODULUS[0],
    ));
}

fn vector_operations_agree<Cfg: Gf2mWideConfig<1>>(field: &Gf2mField, seed: u64) {
    let mut rng = Lcg::new(seed);
    for len in LENGTHS {
        let c = byte(&mut rng);
        let x: Vec<u8> = (0..len).map(|_| byte(&mut rng)).collect();
        let y: Vec<u8> = (0..len).map(|_| byte(&mut rng)).collect();

        let mut narrow_y = narrow::<Cfg>(&y);
        narrow_y.axpy(&Gf256::new(c), &narrow::<Cfg>(&x));
        let mut wide_y = wide::<Cfg>(&y);
        wide_y.axpy(&Gf2mWide::from_u64(c.into()), &wide::<Cfg>(&x));
        let mut bytes = y.clone();
        field.gf256_axpy(c, &x, &mut bytes);
        assert_eq!(
            narrow_bytes(&narrow_y),
            wide_bytes(&wide_y),
            "axpy len {len}"
        );
        assert_eq!(narrow_bytes(&narrow_y), bytes, "axpy len {len}");

        // The dot product rejects empty vectors.
        if len == 0 {
            continue;
        }
        let dot = narrow::<Cfg>(&x).dot(&narrow::<Cfg>(&y));
        let wide_dot = wide::<Cfg>(&x).dot(&wide::<Cfg>(&y));
        assert_eq!(Gf2mWide::from(dot), wide_dot, "dot len {len}");
    }
}

#[test]
fn vector_operations_match_the_wide_representation_and_the_byte_api() {
    vector_operations_agree::<Poly11d>(&Gf2mField::gf256(), 1);
    vector_operations_agree::<Poly11b>(&Gf2mField::new(8, 0x100 | Poly11b::MODULUS[0]), 2);
}

fn matrix_operations_agree<Cfg: Gf2mWideConfig<1>>(field: &Gf2mField, seed: u64) {
    let mut rng = Lcg::new(seed);
    for (m, k, n) in [
        (1, 1, 1),
        (3, 7, 31),
        (5, 33, 65),
        (4, 257, 3),
        (9, 70, 1030),
    ] {
        let a: Vec<u8> = (0..m * k).map(|_| byte(&mut rng)).collect();
        let b: Vec<u8> = (0..k * n).map(|_| byte(&mut rng)).collect();
        let x: Vec<u8> = (0..k).map(|_| byte(&mut rng)).collect();

        let narrow_a = matrix(m, k, narrow::<Cfg>(&a).into_iter().collect());
        let narrow_b = matrix(k, n, narrow::<Cfg>(&b).into_iter().collect());
        let wide_a = matrix(m, k, wide::<Cfg>(&a).into_iter().collect());
        let wide_b = matrix(k, n, wide::<Cfg>(&b).into_iter().collect());

        let product = gemm(&narrow_a, &narrow_b);
        let wide_product = gemm(&wide_a, &wide_b);
        let mut bytes = vec![0u8; m * n];
        field.gf256_gemm(m, k, n, &a, &b, &mut bytes);
        for i in 0..m {
            for j in 0..n {
                let value = product.get(i, j).value();
                assert_eq!(
                    value,
                    wide_product.get(i, j).words()[0] as u8,
                    "{m}x{k}x{n}"
                );
                assert_eq!(value, bytes[i * n + j], "{m}x{k}x{n}");
            }
        }

        let image = narrow_a.matvec(&narrow::<Cfg>(&x));
        let wide_image = wide_a.matvec(&wide::<Cfg>(&x));
        assert_eq!(
            narrow_bytes(&image),
            wide_bytes(&wide_image),
            "matvec {m}x{k}"
        );
    }
}

#[test]
fn matrix_operations_match_the_wide_representation_and_the_byte_api() {
    matrix_operations_agree::<Poly11d>(&Gf2mField::gf256(), 3);
    matrix_operations_agree::<Poly11b>(&Gf2mField::new(8, 0x100 | Poly11b::MODULUS[0]), 4);
}

/// Shapes with an empty dimension, each paired with an extent past one or both
/// cache blocks of the product.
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

fn degenerate_products_are_zero<Cfg: Gf2mWideConfig<1>>() {
    for (m, k, n) in DEGENERATE_SHAPES {
        let a = FieldMatrix::new(m, k, Gf256::<Cfg>::new(0x37));
        let b = FieldMatrix::new(k, n, Gf256::<Cfg>::new(0x91));
        let product = gemm(&a, &b);
        assert_eq!((product.rows(), product.cols()), (m, n), "{m}x{k}x{n}");
        for i in 0..m {
            for j in 0..n {
                assert!(product.get(i, j).is_zero(), "{m}x{k}x{n} at {i},{j}");
            }
        }

        // The whole-product hooks themselves, which the generic product
        // guards against these shapes.
        let a = vec![Gf256::<Cfg>::new(0x37); m * k];
        let b = vec![Gf256::<Cfg>::new(0x91); k * n];
        let mut part = Default::default();
        for lend in [false, true] {
            let mut out = vec![Gf256::<Cfg>::new(0xc3); m * n];
            assert!(Gf256::try_simd_gemm_row_major(
                gf2_core::reference::Routes::AUTOMATIC,
                &a,
                &b,
                m,
                k,
                n,
                &mut out,
                lend.then_some(&mut part)
            ));
            assert!(out.iter().all(Gf256::is_zero), "row-major {m}x{k}x{n}");
            let mut out = vec![Gf256::<Cfg>::new(0xc3); m * n];
            assert!(Gf256::try_simd_gemm_classical(
                gf2_core::reference::Routes::AUTOMATIC,
                &a,
                &b,
                m,
                k,
                n,
                &mut out,
                lend.then_some(&mut part)
            ));
            assert!(out.iter().all(Gf256::is_zero), "classical {m}x{k}x{n}");
        }
    }
}

#[test]
fn degenerate_products_are_the_empty_or_zero_matrix() {
    degenerate_products_are_zero::<Poly11d>();
    degenerate_products_are_zero::<Poly11b>();
}

#[test]
fn the_wide_representation_round_trips() {
    for v in 0..=255u8 {
        let element = Gf256::<Poly11d>::new(v);
        assert_eq!(Gf256::from(Gf2mWide::from(element)), element);
    }
}

#[test]
fn the_byte_views_alias_the_caller_storage() {
    let mut bytes: Vec<u8> = (0..=255).collect();
    let address = bytes.as_ptr();
    let elements = Gf256::<Poly11d>::from_byte_slice(&bytes);
    assert_eq!(elements.len(), 256);
    assert!(elements.iter().zip(0..=255u8).all(|(e, v)| e.value() == v));
    assert_eq!(Gf256::as_byte_slice(elements).as_ptr(), address);

    let elements = Gf256::<Poly11d>::from_byte_slice_mut(&mut bytes);
    elements[7] = Gf256::new(0xa5);
    Gf256::as_byte_slice_mut(elements)[8] = 0x5a;
    assert_eq!(elements[8].value(), 0x5a);
    assert_eq!((bytes[7], bytes[8]), (0xa5, 0x5a));
}

/// A caller's byte buffer becomes `FieldVec` and `FieldMatrix` storage and
/// comes back in the same allocation, with the results of the byte API.
fn byte_storage_runs_the_element_api<Cfg: Gf2mWideConfig<1>>(field: &Gf2mField, seed: u64) {
    let mut rng = Lcg::new(seed);
    for len in [0, 1, 63, 64, 65, 4097] {
        let c = byte(&mut rng);
        let x: Vec<u8> = (0..len).map(|_| byte(&mut rng)).collect();
        let mut y: Vec<u8> = Vec::with_capacity(len + 3);
        y.extend((0..len).map(|_| byte(&mut rng)));
        let (address, capacity) = (y.as_ptr(), y.capacity());
        let mut expected = y.clone();
        field.gf256_axpy(c, &x, &mut expected);

        let mut vector: FieldVec<Gf256<Cfg>> = Gf256::from_byte_vec(y).into();
        vector.axpy(&Gf256::new(c), &narrow::<Cfg>(&x));
        let y = Gf256::into_byte_vec(vector.into());
        assert_eq!((y.as_ptr(), y.capacity()), (address, capacity));
        assert_eq!(y, expected, "axpy len {len}");
    }

    let (m, k, n) = (5, 33, 65);
    let a: Vec<u8> = (0..m * k).map(|_| byte(&mut rng)).collect();
    let b: Vec<u8> = (0..k * n).map(|_| byte(&mut rng)).collect();
    let mut expected = vec![0u8; m * n];
    field.gf256_gemm(m, k, n, &a, &b, &mut expected);
    let a_address = a.as_ptr();
    let a = FieldMatrix::<Gf256<Cfg>>::from_row_major(m, k, Gf256::from_byte_vec(a).into());
    let b = FieldMatrix::from_row_major(k, n, Gf256::from_byte_vec(b).into());
    assert_eq!(
        gemm(&a, &b)
            .into_row_major()
            .iter()
            .map(|e| e.value())
            .collect::<Vec<_>>(),
        expected
    );
    let a = Gf256::into_byte_vec(a.into_row_major().into());
    assert_eq!(a.as_ptr(), a_address);
}

#[test]
fn a_byte_buffer_runs_field_vec_and_field_matrix_operations_in_place() {
    byte_storage_runs_the_element_api::<Poly11d>(&Gf2mField::gf256(), 5);
    byte_storage_runs_the_element_api::<Poly11b>(
        &Gf2mField::new(8, 0x100 | Poly11b::MODULUS[0]),
        6,
    );
}

#[test]
#[should_panic(expected = "data length does not match shape")]
fn row_major_storage_must_match_the_shape() {
    let _ = FieldMatrix::<Gf256<Poly11d>>::from_row_major(2, 3, FieldVec::zeros(5));
}

#[test]
fn nonleading_pivots_and_panel_row_swaps_preserve_the_factors() {
    fn check<F: gf2_core::field::FieldIdentity>(zero: F) {
        use gf2_core::bench_seed::field_matrix_with_rank_from_seed;
        use gf2_core::reference::{Gf256Product, Routes};

        let mut a = field_matrix_with_rank_from_seed(&zero, 131, 131, 131, 12648430);
        for i in 0..a.rows() {
            a.set(i, 0, zero.clone());
        }
        // The zero row forces swaps across the panel boundary.
        a.row_mut(0).fill(zero.clone());
        a.swap_rows(1, 130);
        a.swap_rows(2, 129);
        let run = |product| {
            let routes = Routes::AUTOMATIC.with_gf256_product(product);
            let a = routes.on(&a);
            (a.ple().into_factors(), a.rref(), a.inv())
        };
        let generic = run(Gf256Product::PerCell);
        assert!(generic.2.is_none());
        assert_eq!(run(Gf256Product::Classical), generic);
    }
    check(Gf256::<Poly11b>::zero());
    check(Gf256::<Poly11d>::zero());
    check(Gf2mWide::<1, Poly11b>::zero());
    check(Gf2mWide::<1, Poly11d>::zero());
}

#[test]
fn triangular_leaves_preserve_strided_rhs_padding() {
    use gf2_core::bench_seed::field_matrix_from_seed;
    use gf2_core::reference::{trsm_lower, trsm_upper, Gf256Product, Routes};

    fn check<F: gf2_core::field::FieldIdentity>(nonunit: F) {
        let mut a = field_matrix_from_seed(&nonunit, 11, 12, 123);
        for i in 0..8 {
            a.set(
                i + 1,
                i + 2,
                if i % 2 == 0 {
                    nonunit.clone()
                } else {
                    nonunit.one_like()
                },
            );
        }
        let rhs = field_matrix_from_seed(&nonunit, 10, 136, 456);
        for solve in [trsm_lower::<F>, trsm_upper::<F>] {
            let run = |product| {
                let mut out = rhs.clone();
                solve(
                    Routes::AUTOMATIC.with_gf256_product(product),
                    a.submat(1..9, 2..10),
                    out.submat_mut(1..9, 3..132),
                );
                out
            };
            assert_eq!(run(Gf256Product::Classical), run(Gf256Product::PerCell));
        }
    }
    check(Gf256::<Poly11b>::new(57));
    check(Gf256::<Poly11d>::new(57));
    check(Gf2mWide::<1, Poly11b>::from_u64(57));
    check(Gf2mWide::<1, Poly11d>::from_u64(57));
}

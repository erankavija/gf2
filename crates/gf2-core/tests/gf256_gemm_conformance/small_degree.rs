use gf2_core::field::axiom_tests::test_const_field_axioms;
use gf2_core::field::matrix::{gemm, FieldMatrix};
use gf2_core::gf2m::{Gf2mByte, Gf2mWide, Gf2mWideConfig};
use proptest::prelude::*;

use super::{binary_schoolbook_gemm, conformance_shapes, seeded_bytes, wide_gemm};

pub(super) struct Config<const DEGREE: usize, const MODULUS: u16>;

impl<const DEGREE: usize, const MODULUS: u16> Gf2mWideConfig<1> for Config<DEGREE, MODULUS> {
    const M: usize = DEGREE;
    const MODULUS: [u64; 1] = [(MODULUS ^ (1 << DEGREE)) as u64];
}

pub(super) type Shape = (usize, usize, usize);

macro_rules! for_each_config {
    ($check:ident $(, $arg:expr)?) => {
        $check::<Config<2, 0x07>>($($arg)?);
        $check::<Config<3, 0x0b>>($($arg)?);
        $check::<Config<3, 0x0d>>($($arg)?);
        $check::<Config<4, 0x13>>($($arg)?);
        $check::<Config<4, 0x19>>($($arg)?);
        $check::<Config<5, 0x25>>($($arg)?);
        $check::<Config<5, 0x29>>($($arg)?);
        $check::<Config<6, 0x43>>($($arg)?);
        $check::<Config<6, 0x61>>($($arg)?);
        $check::<Config<7, 0x83>>($($arg)?);
        $check::<Config<7, 0x89>>($($arg)?);
    };
}

#[test]
fn one_word_small_degree_field_laws() {
    fn check<Cfg: Gf2mWideConfig<1>>() {
        let residues = (0..1u64 << Cfg::M)
            .prop_map(Gf2mWide::<1, Cfg>::from_u64)
            .boxed();
        test_const_field_axioms(residues, 2);
    }
    for_each_config!(check);
}

#[test]
fn byte_carriers_pass_the_shared_field_laws() {
    fn check<Cfg: Gf2mWideConfig<1>>() {
        let mask = ((1u16 << Cfg::M) - 1) as u8;
        assert_eq!(size_of::<Gf2mByte<Cfg>>(), 1);
        test_const_field_axioms((0..=mask).prop_map(Gf2mByte::<Cfg>::new).boxed(), 2);
    }
    for_each_config!(check);
    check::<gf2_core::gf2m::Poly11d>();
}

#[test]
fn quartic_byte_products_match_schoolbook() {
    type F = Gf2mByte<Config<4, 0x13>>;
    for n in [0, 1, 15, 16, 17, 63, 64, 65] {
        let input = |seed| {
            let bytes: Vec<_> = seeded_bytes(seed, n * n)
                .into_iter()
                .map(|b| b & 15)
                .collect();
            let matrix = FieldMatrix::from_row_major(n, n, F::from_byte_vec(bytes.clone()).into());
            (bytes, matrix)
        };
        let (left, a) = input(0x13);
        let (right, b) = input(0x31);
        let product = gemm(&a, &b).into_row_major();
        assert_eq!(
            F::as_byte_slice(product.as_slice()),
            binary_schoolbook_gemm(&left, &right, (n, n, n), 4, 0x13)
        );
    }
}

pub(super) fn check_products(observe: impl Fn(usize, Shape) + Copy) {
    for_each_config!(check_field_products, observe);
}

fn check_field_products<Cfg: Gf2mWideConfig<1>>(observe: impl Fn(usize, Shape)) {
    let order = 1 << Cfg::M;
    let mask = (order - 1) as u8;
    let min_rows = order + Cfg::M;
    let full_modulus = (order | Cfg::MODULUS[0] as usize) as u16;
    let seed = u64::from(full_modulus);
    let check = |shape, a: &[u8], b: &[u8]| {
        check_product::<Cfg>(shape, a, b, || observe(Cfg::M, shape));
    };

    let mut shapes = conformance_shapes();
    for size in [0, 1, 8, 31, 32, 33, 63, 64, 65] {
        shapes.extend([(size, 3, 9), (3, size, 9), (min_rows, 5, size)]);
    }
    shapes.extend([(min_rows - 1, 7, 8), (137, 129, 8), (min_rows, 67, 32)]);
    for shape @ (m, k, n) in shapes {
        let mut a = seeded_bytes(0x9eed_0012 ^ seed, m * k);
        let mut b = seeded_bytes(0x9eed_0013 ^ seed, k * n);
        for value in a.iter_mut().chain(&mut b) {
            *value &= mask;
        }
        check(shape, &a, &b);
    }

    let values: Vec<_> = (0..=mask).collect();
    if Cfg::M == 4 {
        let a: Vec<_> = values.iter().copied().cycle().take(min_rows).collect();
        check((min_rows, 1, order), &a, &values);
    }

    let size = Cfg::M;
    let basis: Vec<_> = (0..size * size)
        .map(|i| 1 << ((i / size + i % size) % size))
        .collect();
    let mut identity = vec![0; size * size];
    for i in 0..size {
        identity[i * size + i] = 1;
    }
    let square = (size, size, size);
    check(square, &basis, &identity);
    check(square, &identity, &basis);
    check(square, &basis, &vec![0; size * size]);
    check((1, 2, size), &[mask, mask], &basis[..size].repeat(2));
}

pub(super) fn check_product<Cfg: Gf2mWideConfig<1>>(
    shape: Shape,
    left: &[u8],
    right: &[u8],
    observe: impl Fn(),
) {
    let (m, k, n) = shape;
    let modulus = (1 << Cfg::M) | Cfg::MODULUS[0] as u16;
    let expected = binary_schoolbook_gemm(left, right, shape, Cfg::M, modulus);
    assert_eq!(wide_gemm::<Cfg>(shape, left, right), expected);
    observe();

    let matrix = |rows, cols, bytes: &[u8]| {
        FieldMatrix::from_row_major(
            rows,
            cols,
            Gf2mByte::<Cfg>::from_byte_vec(bytes.to_vec()).into(),
        )
    };
    let product = gemm(&matrix(m, k, left), &matrix(k, n, right));
    assert_eq!((product.rows(), product.cols()), (m, n));
    assert_eq!(
        Gf2mByte::as_byte_slice(product.into_row_major().as_slice()),
        expected
    );
    observe();
}

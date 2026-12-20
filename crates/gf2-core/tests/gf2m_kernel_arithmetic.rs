//! Field laws of GF(2^m) arithmetic over the multiplication kernels.

use std::ops::{Add, AddAssign, Div, Mul, MulAssign, Neg, Sub, SubAssign};

use gf2_core::field::axiom_tests::test_field_axioms_with_cases;
use gf2_core::field::{prove_irreducible, FieldPoly, FiniteField};
use gf2_core::gf2m::{Gf2mField_, Gf2mWideConfig, Poly11b};
use gf2_core::gfp::Fp;
use gf2_kernels_simd::gf2m::{detect, Gf2mMulFn};
use proptest::prelude::*;

#[test]
#[cfg(target_arch = "x86_64")]
fn test_gf256_mul() {
    use std::arch::is_x86_feature_detected;

    gf2_kernels_simd::contract::require(&[(
        "pclmulqdq+sse4.1",
        is_x86_feature_detected!("pclmulqdq") && is_x86_feature_detected!("sse4.1"),
    )]);

    let fns = detect().unwrap();

    let m = 8;
    let p = 0x100 | Poly11b::MODULUS[0];

    assert_eq!((fns.mul_fn)(1, 5, m, p), 5);
    assert_eq!((fns.mul_fn)(5, 1, m, p), 5);

    assert_eq!((fns.mul_fn)(0, 5, m, p), 0);
    assert_eq!((fns.mul_fn)(5, 0, m, p), 0);

    let a = 0x53;
    let b = 0xCA;
    let result = (fns.mul_fn)(a, b, m, p);
    assert_eq!(result, scalar_reference_mul(a, b, m, p));
}

#[test]
#[cfg(target_arch = "x86_64")]
fn test_gf16_mul() {
    use std::arch::is_x86_feature_detected;

    gf2_kernels_simd::contract::require(&[(
        "pclmulqdq+sse4.1",
        is_x86_feature_detected!("pclmulqdq") && is_x86_feature_detected!("sse4.1"),
    )]);

    let fns = detect().unwrap();
    let m = 4;
    let p = 0x13; // x^4 + x + 1

    // (x^2 + 1) * (x^3 + x) in GF(16)
    let a = 0b0101;
    let b = 0b1010;
    let result = (fns.mul_fn)(a, b, m, p);
    assert_eq!(result, scalar_reference_mul(a, b, m, p));
}

/// Whether `x^m` plus the polynomial with coefficient word `low` is
/// irreducible over GF(2).
fn is_irreducible(m: usize, low: u64) -> bool {
    let one = Fp::<2>::new(1);
    let coeffs = (0..m)
        .map(|i| Fp::<2>::new((low >> i) & 1))
        .chain([one])
        .collect();
    prove_irreducible(&FieldPoly::new(coeffs), &one).is_ok()
}

fn low_mask(m: usize) -> u64 {
    u64::MAX >> (64 - m)
}

/// The irreducible degree-`m` generators with the smallest and the
/// largest coefficient word below `x^m`: a sparse one and a dense one.
fn generators(m: usize) -> [u64; 2] {
    let odd = || (0..=low_mask(m) >> 1).map(|k| 2 * k + 1);
    let pick = |found: Option<u64>| found.expect("an irreducible polynomial of every degree");
    [
        pick(odd().find(|&low| is_irreducible(m, low))),
        pick(odd().rev().find(|&low| is_irreducible(m, low))),
    ]
}

/// Schoolbook product in `u128` storage, which takes no kernel: the one
/// scalar reference of these tests. `poly` carries the leading coefficient.
fn scalar_reference_mul(a: u64, b: u64, m: usize, poly: u64) -> u64 {
    let field = Gf2mField_::<u128>::new(m, u128::from(poly));
    (&field.element(a.into()) * &field.element(b.into())).value() as u64
}

fn kernel_mul() -> Gf2mMulFn {
    gf2_kernels_simd::contract::require_detected("gf2m::detect()", detect()).mul_fn
}

/// `mul_fn` against schoolbook multiplication in `u128` storage, which
/// takes no kernel, with the leading coefficient both implied and given.
#[test]
fn mul_fn_matches_the_scalar_reference_at_every_degree() {
    let mul = kernel_mul();
    for m in 1..=64 {
        let mask = low_mask(m);
        for low in generators(m) {
            let field = Gf2mField_::<u128>::new(m, (1u128 << m) | u128::from(low));
            let mut rng = gf2_core::rng::Lcg::new(m as u64);
            let mut operand = || rng.next_u64() >> (64 - m);
            let edges = [1, mask, mask ^ 1, 1 << (m - 1)];
            let pairs = edges
                .iter()
                .flat_map(|&a| edges.iter().map(move |&b| (a, b)))
                .chain((0..256).map(|_| (operand(), operand())));
            for (a, b) in pairs {
                let expected = (&field.element(a.into()) * &field.element(b.into())).value() as u64;
                assert_eq!(
                    mul(a, b, m, low),
                    expected,
                    "m={m} generator={low:#x} a={a:#x} b={b:#x}"
                );
                if m < 64 {
                    assert_eq!(
                        mul(a, b, m, low | (1 << m)),
                        expected,
                        "m={m} generator={low:#x} with x^m given, a={a:#x} b={b:#x}"
                    );
                }
            }
        }
    }
}

/// GF(2^m) element whose product is the detected `mul_fn`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct KernelElement {
    value: u64,
    m: usize,
    low: u64,
}

impl KernelElement {
    fn with_value(self, value: u64) -> Self {
        Self { value, ..self }
    }
}

#[allow(clippy::suspicious_arithmetic_impl)]
impl Add for KernelElement {
    type Output = Self;
    fn add(self, rhs: Self) -> Self {
        self.with_value(self.value ^ rhs.value)
    }
}

impl Mul for KernelElement {
    type Output = Self;
    fn mul(self, rhs: Self) -> Self {
        self.with_value(kernel_mul()(self.value, rhs.value, self.m, self.low))
    }
}

#[allow(clippy::suspicious_arithmetic_impl)]
impl Sub for KernelElement {
    type Output = Self;
    fn sub(self, rhs: Self) -> Self {
        self + rhs
    }
}

#[allow(clippy::suspicious_arithmetic_impl)]
impl Div for KernelElement {
    type Output = Self;
    fn div(self, rhs: Self) -> Self {
        self * rhs.inv().expect("division by zero")
    }
}

impl Neg for KernelElement {
    type Output = Self;
    fn neg(self) -> Self {
        self
    }
}

impl AddAssign for KernelElement {
    fn add_assign(&mut self, rhs: Self) {
        *self = *self + rhs;
    }
}

macro_rules! by_reference {
    ($($op:ident :: $method:ident),*) => {$(
        impl $op<&KernelElement> for KernelElement {
            type Output = Self;
            fn $method(self, rhs: &Self) -> Self {
                $op::$method(self, *rhs)
            }
        }
    )*};
}
by_reference!(Add::add, Sub::sub, Mul::mul, Div::div);

impl AddAssign<&KernelElement> for KernelElement {
    fn add_assign(&mut self, rhs: &Self) {
        *self += *rhs;
    }
}

impl SubAssign<&KernelElement> for KernelElement {
    fn sub_assign(&mut self, rhs: &Self) {
        *self = *self - *rhs;
    }
}

impl MulAssign<&KernelElement> for KernelElement {
    fn mul_assign(&mut self, rhs: &Self) {
        *self = *self * *rhs;
    }
}

impl FiniteField for KernelElement {
    type Cells = gf2_core::field::FieldVec<Self>;
    type Characteristic = u64;
    type Wide = Self;

    fn characteristic(&self) -> u64 {
        2
    }

    fn extension_degree(&self) -> usize {
        self.m
    }

    fn is_zero(&self) -> bool {
        self.value == 0
    }

    fn is_one(&self) -> bool {
        self.value == 1
    }

    /// `a^(2^m - 2)`, the product of `a^(2^i)` over `1 <= i < m`.
    fn inv(&self) -> Option<Self> {
        if self.is_zero() {
            return None;
        }
        let mut power = *self;
        let mut inverse = self.one_like();
        for _ in 1..self.m {
            power = power * power;
            inverse = inverse * power;
        }
        Some(inverse)
    }

    fn zero_like(&self) -> Self {
        self.with_value(0)
    }

    fn one_like(&self) -> Self {
        self.with_value(1)
    }

    fn to_wide(&self) -> Self {
        *self
    }

    fn mul_to_wide(&self, rhs: &Self) -> Self {
        *self * *rhs
    }

    fn reduce_wide(wide: &Self) -> Self {
        *wide
    }

    fn max_unreduced_additions() -> usize {
        usize::MAX
    }
}

#[test]
fn mul_fn_satisfies_the_field_laws_at_every_degree() {
    for m in 1..=64 {
        for low in generators(m) {
            let strategy = any::<u64>()
                .prop_map(move |word| KernelElement {
                    value: word & low_mask(m),
                    m,
                    low,
                })
                .boxed();
            test_field_axioms_with_cases(strategy, 2, 64);
        }
    }
}

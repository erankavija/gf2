use std::ops::{Add, AddAssign, Div, Mul, Neg, Sub};

use gf2_core::field::{
    prove_irreducible, select_modulus, FieldError, FieldId, FieldIdentity, FieldPoly, FiniteField,
    FiniteFieldExt, ModulusSelectionError,
};
use gf2_core::gfp::Fp;

pub(crate) fn select(p: u64, degree: usize) -> Result<Vec<u64>, ModulusSelectionError> {
    if p == 2 {
        let polynomial = select_modulus(&Fp::<2>::new(0), degree)?;
        return Ok(polynomial
            .iter()
            .map(|coefficient| coefficient.value())
            .collect());
    }
    let polynomial = select_modulus(&Prime { p, value: 0 }, degree)?;
    Ok(polynomial
        .iter()
        .map(|coefficient| coefficient.value)
        .collect())
}

// For the 2-by-3 tower, x^2 = y and y^3 = alpha. Choose the first
// positive alpha for which the composed power-basis modulus is irreducible.
pub(crate) fn tower(p: u64) -> Result<Option<Vec<u64>>, FieldError> {
    if p % 6 != 1 {
        return Ok(None);
    }
    let base = Prime { p, value: 0 };
    for alpha in 1..p {
        let polynomial = FieldPoly::monomial(base.one_like(), 6)
            - FieldPoly::constant(Prime { p, value: alpha });
        match prove_irreducible(&polynomial, &base) {
            Ok(_) => return Ok(Some(polynomial.iter().map(|c| c.value).collect())),
            Err(FieldError::ReducibleModulus { .. }) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(None)
}

// The draw knows p at run time. The measured carriers use Fp<P>.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Prime {
    p: u64,
    value: u64,
}

impl Prime {
    fn with_value(self, value: u64) -> Self {
        Self { value, ..self }
    }

    fn product(self, rhs: Self) -> Self {
        self.with_value(
            (u128::from(self.value) * u128::from(rhs.value) % u128::from(self.p)) as u64,
        )
    }
}

macro_rules! op {
    ($trait:ident, $method:ident, |$left:ident, $right:ident| $body:expr) => {
        impl $trait for Prime {
            type Output = Self;
            fn $method(self, rhs: Self) -> Self {
                let ($left, $right) = (self, rhs);
                $body
            }
        }
        impl $trait<&Self> for Prime {
            type Output = Self;
            fn $method(self, rhs: &Self) -> Self {
                self.$method(*rhs)
            }
        }
    };
}

op!(Add, add, |a, b| a.with_value((a.value + b.value) % a.p));
op!(Sub, sub, |a, b| a
    .with_value((a.p + a.value - b.value) % a.p));
op!(Mul, mul, |a, b| a.product(b));
op!(Div, div, |a, b| a
    .product(b.inv().expect("nonzero divisor")));

impl Neg for Prime {
    type Output = Self;
    fn neg(self) -> Self {
        self.zero_like() - self
    }
}

impl AddAssign for Prime {
    fn add_assign(&mut self, rhs: Self) {
        *self = *self + rhs;
    }
}

impl AddAssign<&Self> for Prime {
    fn add_assign(&mut self, rhs: &Self) {
        *self += *rhs;
    }
}

impl FiniteField for Prime {
    type Characteristic = u64;
    type Wide = Self;

    fn characteristic(&self) -> u64 {
        self.p
    }
    fn extension_degree(&self) -> usize {
        1
    }
    fn is_zero(&self) -> bool {
        self.value == 0
    }
    fn is_one(&self) -> bool {
        self.value == 1
    }
    fn inv(&self) -> Option<Self> {
        (!self.is_zero()).then(|| self.pow(self.p - 2))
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
        self.product(*rhs)
    }
    fn reduce_wide(wide: &Self) -> Self {
        *wide
    }
    fn max_unreduced_additions() -> usize {
        usize::MAX
    }
}

impl FieldIdentity for Prime {
    fn field_id(&self) -> FieldId {
        FieldId::prime(self.p).expect("configured characteristic is in range")
    }
    fn write_prime_coords(&self, out: &mut Vec<u64>) {
        out.clear();
        out.push(self.value);
    }
    fn from_prime_coords(&self, coords: &[u64]) -> Result<Self, FieldError> {
        let &[value] = coords else {
            return Err(FieldError::CoordinateCountMismatch {
                expected: 1,
                found: coords.len(),
            });
        };
        if value >= self.p {
            return Err(FieldError::CoordinateOutOfRange {
                index: 0,
                value,
                characteristic: self.p,
            });
        }
        Ok(self.with_value(value))
    }
}

use std::ops::{Add, AddAssign, Div, Mul, MulAssign, Neg, Sub, SubAssign};

use super::extension::{is_prime_u64, modular_mul, modular_pow};
use super::{FieldError, FieldId, FieldIdentity, FiniteField};

/// An element of a prime field with a runtime-selected characteristic.
///
/// The element stores its characteristic and its canonical residue. Wide
/// arithmetic also uses reduced residues, allowing any number of additions.
///
/// # Panics
///
/// Binary arithmetic panics if the operands have different characteristics.
/// Division also panics if the divisor is zero.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct RuntimePrime {
    p: u64,
    value: u64,
}

impl RuntimePrime {
    /// Validates the characteristic and reduces `value` modulo it.
    ///
    /// Use [`FieldIdentity::from_prime_coords`] on an existing element to
    /// construct more elements from canonical residues in the same field.
    ///
    /// # Errors
    ///
    /// Returns [`FieldError::CharacteristicOutOfRange`] outside
    /// `1 < p <= 2^63` and [`FieldError::CompositeCharacteristic`] for a
    /// composite characteristic within that range.
    ///
    /// # Complexity
    ///
    /// Uses O(log p) modular multiplications for deterministic Miller–Rabin.
    pub(super) fn new(p: u64, value: u64) -> Result<Self, FieldError> {
        FieldId::prime(p)?;
        if !is_prime_u64(p) {
            return Err(FieldError::CompositeCharacteristic { characteristic: p });
        }
        Ok(Self {
            p,
            value: value % p,
        })
    }

    /// Returns the canonical residue in `[0, p)`.
    pub(super) fn value(self) -> u64 {
        self.value
    }

    pub(super) fn with_coordinate(self, index: usize, value: u64) -> Result<Self, FieldError> {
        if value >= self.p {
            return Err(FieldError::CoordinateOutOfRange {
                index,
                value,
                characteristic: self.p,
            });
        }
        Ok(self.with_value(value))
    }

    fn with_value(self, value: u64) -> Self {
        Self { value, ..self }
    }
}

macro_rules! op {
    ($trait:ident, $method:ident, |$left:ident, $right:ident| $body:expr) => {
        impl $trait for RuntimePrime {
            type Output = Self;
            fn $method(self, rhs: Self) -> Self {
                assert_eq!(self.p, rhs.p, "prime field characteristic mismatch");
                let ($left, $right) = (self, rhs);
                $body
            }
        }

        impl $trait<&Self> for RuntimePrime {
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
op!(Mul, mul, |a, b| a
    .with_value(modular_mul(a.value, b.value, a.p)));
op!(Div, div, |a, b| a * b.inv().expect("nonzero divisor"));

impl Neg for RuntimePrime {
    type Output = Self;

    fn neg(self) -> Self {
        self.zero_like() - self
    }
}

impl AddAssign for RuntimePrime {
    fn add_assign(&mut self, rhs: Self) {
        *self = *self + rhs;
    }
}

impl AddAssign<&Self> for RuntimePrime {
    fn add_assign(&mut self, rhs: &Self) {
        *self += *rhs;
    }
}

impl SubAssign<&Self> for RuntimePrime {
    fn sub_assign(&mut self, rhs: &Self) {
        *self = *self - *rhs;
    }
}

impl MulAssign<&Self> for RuntimePrime {
    fn mul_assign(&mut self, rhs: &Self) {
        *self = *self * *rhs;
    }
}

impl FiniteField for RuntimePrime {
    type Cells = crate::field::FieldVec<Self>;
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
        (!self.is_zero()).then(|| self.with_value(modular_pow(self.value, self.p - 2, self.p)))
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
        *self * rhs
    }

    fn reduce_wide(wide: &Self) -> Self {
        *wide
    }

    fn max_unreduced_additions() -> usize {
        usize::MAX
    }
}

impl FieldIdentity for RuntimePrime {
    fn field_id(&self) -> FieldId {
        FieldId::prime(self.p).expect("validated characteristic")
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
        self.with_coordinate(0, value)
    }
}

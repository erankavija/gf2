//! Packed polynomials over GF(2) (@/issue/19b3870c). For `n` coefficient words let
//! `M(n) = O(n^log2(3))` denote the cost of the dispatched long product.
//! Division by the zero polynomial is the only arithmetic domain error and panics.

mod division;
mod gcd;

use std::ops::{Add, Mul};

use crate::field::FieldPoly;
use crate::gf2m::wide::{clmul_slice_overwrite_with, ClmulSplit};
use crate::gfp::Fp;
use crate::kernels::ops::xor_inplace;
use crate::{packed_window, BitVec};

/// A polynomial with coefficient of `x^i` in bit `i % 64` of word `i / 64`.
/// The zero polynomial has no words. Addition costs O(n), multiplication costs
/// O(M(n)), and neither operation has mathematical preconditions.
///
/// Conversion from a [`BitVec`] remembers its length, including high zero
/// coefficients, for conversion back. Width has no effect on arithmetic or
/// equality. Arithmetic results use their minimal bit length. Conversion to and from [`FieldPoly`] costs O(degree + 1).
///
/// Test the trinomial `x^7 + x + 1` for irreducibility over GF(2).
///
/// ```
/// use gf2_core::BitPoly;
///
/// let trinomial = BitPoly::from_exponents(&[7, 1, 0]);
/// assert!(trinomial.is_irreducible());
/// ```
#[derive(Clone, Debug, Default)]
pub struct BitPoly {
    words: Vec<u64>,
    bitvec_width: usize,
}

impl PartialEq for BitPoly {
    fn eq(&self, other: &Self) -> bool {
        self.words == other.words
    }
}

impl Eq for BitPoly {}

/// Inclusive schoolbook cutoffs, in 64-bit coefficient words. Zero requests
/// recursion down to its mathematical base case. `usize::MAX` selects
/// schoolbook throughout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BitPolyThresholds {
    /// Use long division when the divisor or quotient fits in this width.
    pub division_words: usize,
    /// Use Euclid when the larger polynomial fits in this width.
    pub gcd_words: usize,
}

impl Default for BitPolyThresholds {
    /// Division switches when both widths exceed the product's schoolbook
    /// basecase. Half-gcd switches when a degree half can exceed that basecase.
    fn default() -> Self {
        let base = ClmulSplit::structural().basecase_words();
        Self {
            division_words: base,
            gcd_words: 2 * base,
        }
    }
}

impl BitPoly {
    /// The zero polynomial, in O(1).
    pub fn zero() -> Self {
        Self::default()
    }

    /// The constant polynomial 1, in O(1).
    pub fn one() -> Self {
        Self::from_words(vec![1])
    }

    /// Takes ascending coefficient words, discarding high zero words in O(n).
    pub fn from_words(words: Vec<u64>) -> Self {
        let mut poly = Self {
            words,
            bitvec_width: 0,
        };
        poly.trim();
        poly
    }

    /// Sums the monomials `x^e` for the supplied exponents. Repeated exponents
    /// cancel in pairs, and the empty slice denotes zero.
    ///
    /// Costs O(exponents.len() + n), where n is the word count through the
    /// largest supplied exponent.
    pub fn from_exponents(exponents: &[usize]) -> Self {
        let Some(&highest) = exponents.iter().max() else {
            return Self::zero();
        };
        let mut words = vec![0; highest / 64 + 1];
        for &exponent in exponents {
            words[exponent / 64] ^= 1 << (exponent % 64);
        }
        Self::from_words(words)
    }

    /// Packs `len` canonical binary coefficients in ascending order.
    pub(crate) fn from_binary_coefficients(
        len: usize,
        coefficients: impl Iterator<Item = u64>,
    ) -> Self {
        let mut words = vec![0; len.div_ceil(64)];
        for (i, coefficient) in coefficients.enumerate() {
            words[i / 64] |= coefficient << (i % 64);
        }
        Self::from_words(words)
    }

    /// Borrows the canonical coefficient words in O(1).
    pub fn words(&self) -> &[u64] {
        &self.words
    }

    fn trim(&mut self) {
        while self.words.last() == Some(&0) {
            self.words.pop();
        }
    }

    fn coefficients(&self) -> Self {
        Self {
            words: self.words.clone(),
            bitvec_width: 0,
        }
    }

    fn bits(&self) -> usize {
        self.words
            .last()
            .map_or(0, |w| self.words.len() * 64 - w.leading_zeros() as usize)
    }

    /// The greatest exponent with nonzero coefficient, or `None` for zero, in O(1).
    pub fn degree(&self) -> Option<usize> {
        self.bits().checked_sub(1)
    }

    /// Tests for the zero polynomial in O(1).
    pub fn is_zero(&self) -> bool {
        self.words.is_empty()
    }

    /// Tests irreducibility over GF(2) by Rabin's criterion (`@/citation/Rabin1980`).
    /// Zero and one return `false`. Both linear polynomials return `true`.
    ///
    /// For degree `n > 1`, uses at most `n` modular squares, a root check
    /// and at most one gcd per distinct prime divisor of `n`.
    pub fn is_irreducible(&self) -> bool {
        crate::field::irreducibility::is_irreducible_binary(self)
    }

    /// Multiplies with the dispatched carry-less product in O(M(n)) word
    /// operations. Unequal widths use blocks of the shorter operand's width.
    pub fn mul(&self, rhs: &Self) -> Self {
        self.mul_split(rhs, ClmulSplit::structural())
    }

    /// Returns the product reduced modulo `modulus` using one multiplication
    /// and one division.
    ///
    /// # Panics
    ///
    /// Panics if the modulus is zero.
    pub fn mul_mod(&self, rhs: &Self, modulus: &Self) -> Self {
        self.mul(rhs).div_rem(modulus).1
    }

    /// Returns the square reduced modulo `modulus`, at the cost of one
    /// [`Self::mul_mod`].
    ///
    /// # Panics
    ///
    /// Panics if the modulus is zero.
    pub fn square_mod(&self, modulus: &Self) -> Self {
        self.mul_mod(self, modulus)
    }

    /// Raises this polynomial to `exponent` modulo `modulus`. Exponent zero
    /// returns `1 mod modulus`. Binary exponentiation takes one initial
    /// reduction and O(log(exponent + 1)) modular products.
    ///
    /// # Panics
    ///
    /// Panics if the modulus is zero.
    pub fn pow_mod(&self, mut exponent: u128, modulus: &Self) -> Self {
        let mut result = Self::one();
        if exponent == 0 {
            return result.div_rem(modulus).1;
        }
        let mut power = self.div_rem(modulus).1;
        while exponent != 0 {
            if exponent & 1 == 1 {
                result = result.mul_mod(&power, modulus);
            }
            exponent >>= 1;
            if exponent != 0 {
                power = power.square_mod(modulus);
            }
        }
        result
    }

    /// [`BitPoly::mul`] with its products held on the portable lane when
    /// `scalar_only`.
    #[cfg(any(test, feature = "test-support"))]
    pub fn mul_with_choice(&self, rhs: &Self, scalar_only: bool) -> Self {
        self.mul_split(rhs, ClmulSplit::structural_for(scalar_only))
    }

    fn mul_split(&self, rhs: &Self, split: ClmulSplit) -> Self {
        let (short, long) = if self.words.len() <= rhs.words.len() {
            (self, rhs)
        } else {
            (rhs, self)
        };
        let n = short.words.len();
        if n == 0 {
            return BitPoly::zero();
        }
        if n == long.words.len() {
            let mut out = vec![0; 2 * n];
            clmul_slice_overwrite_with(&short.words, &long.words, &mut out, split);
            return BitPoly::from_words(out);
        }

        // Rectangular product: adjacent n-word blocks overlap by n words.
        let mut out = vec![0; n + long.words.len()];
        let mut product = vec![0; 2 * n];
        for (i, chunk) in long.words.chunks(n).enumerate() {
            if chunk.len() == n {
                clmul_slice_overwrite_with(&short.words, chunk, &mut product, split);
            } else {
                let mut padded = vec![0; n];
                padded[..chunk.len()].copy_from_slice(chunk);
                clmul_slice_overwrite_with(&short.words, &padded, &mut product, split);
            }
            let len = n + chunk.len();
            xor_inplace(&mut out[i * n..i * n + len], &product[..len]);
        }
        BitPoly::from_words(out)
    }

    /// Returns `self(x + 1)` in O(n log(n + 1)) word operations.
    pub fn translate_one(&self) -> Self {
        let mut words = self.words.clone();
        // For each power of two h, (x + 1)^h = x^h + 1. Add the upper
        // h coefficients of every block to its lower h coefficients.
        for w in &mut words {
            for h in [1, 2, 4, 8, 16, 32] {
                let low_halves = u64::MAX / ((1 << h) + 1);
                *w ^= (*w >> h) & low_halves;
            }
        }
        let mut half = 1;
        while half < words.len() {
            for block in words.chunks_mut(2 * half) {
                if block.len() > half {
                    let (lo, hi) = block.split_at_mut(half);
                    xor_inplace(&mut lo[..hi.len()], hi);
                }
            }
            half *= 2;
        }
        Self::from_words(words)
    }

    /// Drops the low `shift` coefficients.
    fn high(&self, shift: usize) -> Self {
        let len = self.bits().saturating_sub(shift).div_ceil(64);
        Self::from_words(
            (0..len)
                .map(|i| packed_window(&self.words, shift + 64 * i))
                .collect(),
        )
    }

    fn low(&self, bits: usize) -> Self {
        let mut words = self.words[..self.words.len().min(bits.div_ceil(64))].to_vec();
        if words.len() * 64 > bits {
            *words.last_mut().unwrap() &= u64::MAX >> (64 - bits % 64);
        }
        Self::from_words(words)
    }

    /// Adds `other * x^shift` in place, cancelling a leading term during
    /// long division or applying the same row operation to Bézout coefficients.
    fn xor_shifted(&mut self, other: &Self, shift: usize) {
        self.bitvec_width = 0;
        if other.is_zero() {
            return;
        }
        let end = (other.bits() + shift).div_ceil(64);
        self.words.resize(end.max(self.words.len()), 0);
        let dst = &mut self.words[shift / 64..end];
        let offset = shift % 64;
        if offset == 0 {
            xor_inplace(dst, &other.words);
        } else {
            let mut carry = 0;
            for (dst_word, &src) in dst.iter_mut().zip(&other.words) {
                *dst_word ^= (src << offset) | carry;
                carry = src >> (64 - offset);
            }
            if dst.len() > other.words.len() {
                dst[other.words.len()] ^= carry;
            }
        }
        self.trim();
    }
}

impl Add<&BitPoly> for BitPoly {
    type Output = BitPoly;

    /// Adds coefficients in O(n) word operations.
    fn add(mut self, rhs: &BitPoly) -> BitPoly {
        self.xor_shifted(rhs, 0);
        self
    }
}

impl Add for &BitPoly {
    type Output = BitPoly;

    fn add(self, rhs: Self) -> BitPoly {
        self.clone() + rhs
    }
}

impl Add for BitPoly {
    type Output = Self;

    fn add(self, rhs: Self) -> Self {
        self + &rhs
    }
}

impl Add<BitPoly> for &BitPoly {
    type Output = BitPoly;

    fn add(self, rhs: BitPoly) -> BitPoly {
        rhs + self
    }
}

impl Mul for BitPoly {
    type Output = Self;

    fn mul(self, rhs: Self) -> Self {
        &self * &rhs
    }
}

impl Mul<&BitPoly> for BitPoly {
    type Output = Self;

    fn mul(self, rhs: &Self) -> Self {
        &self * rhs
    }
}

impl Mul<BitPoly> for &BitPoly {
    type Output = BitPoly;

    fn mul(self, rhs: BitPoly) -> BitPoly {
        self * &rhs
    }
}

impl Mul for &BitPoly {
    type Output = BitPoly;

    fn mul(self, rhs: Self) -> BitPoly {
        BitPoly::mul(self, rhs)
    }
}

impl From<&BitVec> for BitPoly {
    /// Packs the vector's coefficients in O(vector words).
    fn from(bits: &BitVec) -> Self {
        let mut poly = Self::from_words(bits.words().to_vec());
        poly.bitvec_width = bits.len();
        poly
    }
}

impl From<&BitPoly> for BitVec {
    /// Exports the coefficient bits in O(output words), preserving an imported
    /// vector's width. A polynomial constructed from words uses its bit length.
    fn from(poly: &BitPoly) -> Self {
        let width = poly.bits().max(poly.bitvec_width);
        let mut words = poly.words.clone();
        words.resize(width.div_ceil(64), 0);
        Self::from_words(words, width)
    }
}

impl From<&FieldPoly<Fp<2>>> for BitPoly {
    /// Packs ascending coefficients in O(number of coefficients).
    fn from(poly: &FieldPoly<Fp<2>>) -> Self {
        Self::from_binary_coefficients(poly.len(), poly.iter().map(|c| c.value()))
    }
}

impl From<&BitPoly> for FieldPoly<Fp<2>> {
    /// Unpacks ascending coefficients in O(number of coefficients).
    fn from(poly: &BitPoly) -> Self {
        Self::new(
            (0..poly.bits())
                .map(|i| Fp::new((poly.words[i / 64] >> (i % 64)) & 1))
                .collect(),
        )
    }
}

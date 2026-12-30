use super::{BitPoly, BitPolyThresholds};

impl BitPoly {
    /// Returns the quotient and remainder in O(M(n)) word operations for
    /// fixed cutoffs, where n is the dividend width. A nonzero remainder has
    /// degree strictly less than the divisor.
    ///
    /// # Panics
    ///
    /// Panics if the divisor is zero.
    pub fn div_rem(&self, divisor: &Self) -> (Self, Self) {
        self.div_rem_with(divisor, BitPolyThresholds::default())
    }

    /// Division with the caller's schoolbook cutoff. Schoolbook costs
    /// O(quotient bits × divisor words), Newton division O(M(n)).
    ///
    /// # Panics
    ///
    /// Panics if the divisor is zero.
    pub fn div_rem_with(&self, divisor: &Self, thresholds: BitPolyThresholds) -> (Self, Self) {
        let d = divisor.bits();
        assert_ne!(d, 0, "division by zero polynomial");
        let n = self.bits();
        if n < d {
            return (Self::zero(), self.coefficients());
        }
        if d == 1 {
            return (self.coefficients(), Self::zero());
        }
        let precision = n - d + 1;
        if divisor.words.len().min(precision.div_ceil(64)) <= thresholds.division_words {
            let mut r = self.coefficients();
            let mut q = vec![0; precision.div_ceil(64)];
            r.cancel_terms(divisor, |shift| q[shift / 64] |= 1 << (shift % 64));
            return (Self::from_words(q), r);
        }

        // Reversing a = bq + r puts the remainder above the quotient precision.
        let b = divisor.reverse(d).low(precision);
        let mut inv = Self::one();
        let mut correct = 1;
        while correct < precision {
            let next = (2 * correct).min(precision);
            // Newton in characteristic two: g' = g (2 - bg) = b g² mod x^next.
            inv = (&b.low(next) * &(&inv * &inv)).low(next);
            correct = next;
        }
        let a = self.high(n - precision).reverse(precision);
        let q = (&a * &inv).low(precision).reverse(precision);
        let r = self + &(divisor * &q);
        (q, r)
    }

    /// Reduces in place, emitting the exponents of the quotient in descending order.
    pub(super) fn cancel_terms(&mut self, divisor: &Self, mut term: impl FnMut(usize)) {
        let d = divisor.bits();
        debug_assert_ne!(d, 0);
        while self.bits() >= d {
            let shift = self.bits() - d;
            self.xor_shifted(divisor, shift);
            term(shift);
        }
    }

    /// Reverses exactly `bits` coefficients, including high zero coefficients.
    fn reverse(&self, bits: usize) -> Self {
        let n = bits.div_ceil(64);
        let mut words: Vec<_> = (0..n)
            .rev()
            .map(|i| self.words.get(i).copied().unwrap_or(0).reverse_bits())
            .collect();
        let padding = n * 64 - bits;
        if padding != 0 {
            crate::residual_shift::shift_right::<false>(&mut words, 0, padding as u32);
        }
        Self::from_words(words)
    }
}

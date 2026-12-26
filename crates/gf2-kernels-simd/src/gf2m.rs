//! GF(2^m) field multiplication kernels built on PCLMULQDQ carry-less
//! multiplication.

/// GF(2^m) field multiplication: `(a, b, m, primitive_poly)` to
/// `a * b mod primitive_poly`, for `1 <= m <= 64` and `a`, `b` below `2^m`.
///
/// `primitive_poly` holds the generator's coefficients of `x^0..x^63`. The
/// leading coefficient `x^m` is implied; for `m <= 63` it may also be set.
///
/// # Panics
/// Panics if `m` is outside `1..=64`.
pub type Gf2mMulFn = fn(u64, u64, usize, u64) -> u64;

/// Raw carry-less multiplication: the full 128-bit product of two 64-bit
/// polynomials, without reduction.
pub type ClmulFn = fn(u64, u64) -> u128;

/// Batch carry-less multiplication function (no reduction).
///
/// Computes `out[i] = a[i] * b[i]` (carry-less, no reduction) for each index.
///
/// # Panics
/// Panics if slices have different lengths.
pub type ClmulBatchFn = fn(&[u64], &[u64], &mut [u128]);

/// All-in-one carry-less multiply + Barrett reduce function.
///
/// `(a, b, mu, modulus, degree)` to `a * b mod P(x)`, where `a` and `b` are
/// `m`-bit field elements, `mu = x^(2m) / P(x)` is the Barrett constant,
/// `modulus` is the irreducible `P(x)` and `degree` is `m`. `mu` and
/// `modulus` fit in `u64` for `m <= 63`.
pub type ClmulBarrettFn = fn(u64, u64, u64, u64, u32) -> u64;

/// Bundle of GF(2^m) multiplication functions for different field sizes.
#[non_exhaustive]
pub struct Gf2mFns {
    /// General multiplication (PCLMULQDQ product, then reduction).
    pub mul_fn: Gf2mMulFn,
    /// Raw carry-less multiply (no reduction). Available when PCLMULQDQ is present.
    pub clmul_fn: Option<ClmulFn>,
    /// Batch carry-less multiply (no reduction). `None` if no PCLMULQDQ.
    pub clmul_batch_fn: Option<ClmulBatchFn>,
    /// All-in-one carry-less multiply + Barrett reduce. `None` if no
    /// PCLMULQDQ.
    pub clmul_barrett_fn: Option<ClmulBarrettFn>,
}

table_debug!(Gf2mFns);

/// Detect and return the GF(2^m) function bundle.
///
/// Returns `None` without PCLMULQDQ and SSE4.1; callers use their scalar path.
pub fn detect() -> Option<Gf2mFns> {
    #[cfg(target_arch = "x86_64")]
    if is_x86_feature_detected!("pclmulqdq") && is_x86_feature_detected!("sse4.1") {
        return Some(Gf2mFns {
            mul_fn: gf2m_mul_pclmul_safe,
            clmul_fn: Some(clmul_u64_safe),
            clmul_batch_fn: Some(clmul_batch_safe),
            clmul_barrett_fn: Some(clmul_barrett_reduce_safe),
        });
    }
    None
}

#[cfg(target_arch = "x86_64")]
fn clmul_u64_safe(a: u64, b: u64) -> u128 {
    // SAFETY: `detect` publishes this pointer only with PCLMULQDQ + SSE4.1.
    unsafe { crate::x86::clmul::clmul_u64(a, b) }
}

#[cfg(target_arch = "x86_64")]
fn clmul_batch_safe(a: &[u64], b: &[u64], out: &mut [u128]) {
    // SAFETY: `detect` publishes this pointer only with PCLMULQDQ + SSE4.1.
    unsafe { crate::x86::clmul::clmul_batch(a, b, out) }
}

#[cfg(target_arch = "x86_64")]
fn clmul_barrett_reduce_safe(a: u64, b: u64, mu: u64, modulus: u64, degree: u32) -> u64 {
    // SAFETY: `detect` publishes this pointer only with PCLMULQDQ + SSE4.1.
    unsafe { crate::x86::clmul::clmul_barrett_reduce(a, b, mu, modulus, degree) }
}

#[cfg(target_arch = "x86_64")]
fn gf2m_mul_pclmul_safe(a: u64, b: u64, m: usize, primitive_poly: u64) -> u64 {
    assert!(
        (1..=64).contains(&m),
        "gf2m mul kernel: degree m must be in 1..=64"
    );
    // SAFETY: `detect` publishes this pointer only with PCLMULQDQ + SSE4.1.
    unsafe { gf2m_mul_pclmul(a, b, m, primitive_poly) }
}

/// Multiply two GF(2^m) elements using PCLMULQDQ.
///
/// # Safety
///
/// The host supports PCLMULQDQ and SSE4.1; the product halves are read with
/// `_mm_extract_epi64`. Every argument is a value, so no pointer, length or
/// aliasing condition applies.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "pclmulqdq")]
unsafe fn gf2m_mul_pclmul(a: u64, b: u64, m: usize, primitive_poly: u64) -> u64 {
    use std::arch::x86_64::*;

    if a == 0 || b == 0 {
        return 0;
    }

    let a_reg = _mm_set_epi64x(0, a as i64);
    let b_reg = _mm_set_epi64x(0, b as i64);
    let product = _mm_clmulepi64_si128::<0x00>(a_reg, b_reg);

    let lo = _mm_extract_epi64::<0>(product) as u64;
    let hi = _mm_extract_epi64::<1>(product) as u64;

    match m {
        8 => reduce_gf256(lo, hi, primitive_poly),
        16 => reduce_gf65536(lo, hi, primitive_poly),
        _ => reduce_generic(lo, hi, m, primitive_poly),
    }
}

/// Reduction for GF(2^8).
///
/// # Safety
///
/// No target feature, pointer, length or aliasing condition applies: the body
/// is integer arithmetic on values.
#[inline(always)]
unsafe fn reduce_gf256(lo: u64, hi: u64, primitive_poly: u64) -> u64 {
    // The product has degree at most 14.

    let mut result = lo;

    for bit_idx in (8..15).rev() {
        if (result >> bit_idx) & 1 == 1 {
            result ^= primitive_poly << (bit_idx - 8);
        }
    }

    if hi != 0 {
        for i in 0..7 {
            if (hi >> i) & 1 == 1 {
                result ^= primitive_poly << (64 + i - 8);
            }
        }
    }

    result & 0xFF
}

/// Reduction for GF(2^16).
///
/// # Safety
///
/// No target feature, pointer, length or aliasing condition applies: the body
/// is integer arithmetic on values.
#[inline(always)]
unsafe fn reduce_gf65536(lo: u64, hi: u64, primitive_poly: u64) -> u64 {
    // The product has degree at most 30.
    let mut result = lo;

    for bit_idx in (16..31).rev() {
        if (result >> bit_idx) & 1 == 1 {
            result ^= primitive_poly << (bit_idx - 16);
        }
    }

    if hi != 0 {
        for i in 0..15 {
            if (hi >> i) & 1 == 1 {
                result ^= primitive_poly << (64 + i - 16);
            }
        }
    }

    result & 0xFFFF
}

/// Reduction of the product `hi:lo` for `1 <= m <= 64`: each step cancels
/// the leading term at or above `x^m` with a shifted copy of the generator.
///
/// # Safety
///
/// No target feature, pointer, length or aliasing condition applies: the body
/// is integer arithmetic on values.
#[inline(always)]
unsafe fn reduce_generic(lo: u64, hi: u64, m: usize, primitive_poly: u64) -> u64 {
    let generator = (1u128 << m) | u128::from(primitive_poly);
    let mut product = (u128::from(hi) << 64) | u128::from(lo);

    loop {
        let excess = product >> m;
        if excess == 0 {
            // `product` is below `2^m`, so it fits in 64 bits.
            return product as u64;
        }
        // The generator's `x^m` lands on the leading term of `product`, at
        // most bit 127.
        product ^= generator << excess.ilog2();
    }
}

/// Barrett constants of a one-word modulus `P(x) = x^m + low(x)` of degree
/// `1 <= m <= 64`, with the leading term `x^m` implicit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WordModulus {
    low: u64,
    /// `x^(2m) / P(x)` without its leading term `x^m`.
    mu_low: u64,
    degree: u32,
}

impl WordModulus {
    /// Derives `mu = x^(2m) / P(x)` for `P(x) = x^degree + low(x)`.
    ///
    /// # Panics
    ///
    /// Panics unless `1 <= degree <= 64` and `low < 2^degree`.
    ///
    /// # Complexity
    ///
    /// O(m) for the polynomial long division.
    pub const fn new(low: u64, degree: u32) -> Self {
        assert!(
            degree >= 1 && degree <= 64 && (degree == 64 || low >> degree == 0),
            "WordModulus: degree must be in 1..=64 with the low terms below it"
        );
        // x^(2m) minus x^m · P(x), the quotient's leading term.
        let mut remainder = (low as u128) << degree;
        let mut mu_low = 0u64;
        let mut i = degree;
        while i > 0 {
            i -= 1;
            if (remainder >> (degree + i)) & 1 == 1 {
                mu_low |= 1 << i;
                remainder ^= (1 << (degree + i)) | ((low as u128) << i);
            }
        }
        Self {
            low,
            mu_low,
            degree,
        }
    }

    /// The constants of [`crate::x86::clmul::clmul_barrett_reduce`]'s
    /// `modulus` and `mu`, which carry their leading terms, for `degree <= 63`.
    #[cfg(target_arch = "x86_64")]
    pub(crate) const fn from_leading(modulus: u64, mu: u64, degree: u32) -> Self {
        Self {
            low: modulus ^ (1 << degree),
            mu_low: mu ^ (1 << degree),
            degree,
        }
    }

    /// Reduces `sum`, of degree below `2m`, with the carry-less product
    /// `clmul`. Below that degree the Barrett quotient is exact, so no
    /// correction step follows; other sums give unspecified results.
    #[inline(always)]
    pub(crate) fn reduce_with(self, sum: u128, clmul: impl Fn(u64, u64) -> u128) -> u64 {
        let m = self.degree;
        let high = (sum >> m) as u64;
        if high == 0 {
            return sum as u64;
        }
        // `high · mu / x^m`, with the leading term of `mu` contributing `high`.
        let q = high ^ (clmul(high, self.mu_low) >> m) as u64;
        // `sum + q · P` has degree below m, where `q · x^m` contributes nothing.
        (sum as u64 ^ clmul(q, self.low) as u64) & (u64::MAX >> (64 - m))
    }

    fn reduce_portable(self, sum: u128) -> u64 {
        self.reduce_with(sum, crate::clmul_u64_scalar)
    }
}

/// The operand of a product that an entry comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    /// The first operand.
    Left,
    /// The second operand.
    Right,
}

/// Product sums over one-word GF(2^m), `m <= 64`, that XOR unreduced
/// carry-less products and Barrett-reduce each sum once. Reduction is linear
/// over GF(2), so the result equals the sum of the reduced products.
///
/// Words are field elements below `2^m`; other words give unspecified
/// results.
#[derive(Clone, Copy, Debug)]
pub struct WordDot {
    modulus: WordModulus,
    clmul: bool,
}

impl WordDot {
    /// Runs `modulus` on the PCLMULQDQ lane with a detected bundle, and on the
    /// portable lane without one.
    pub fn new(modulus: WordModulus, fns: Option<&Gf2mFns>) -> Self {
        Self {
            modulus,
            clmul: fns.is_some(),
        }
    }

    /// Whether this sum runs on the PCLMULQDQ lane.
    pub fn is_clmul(self) -> bool {
        self.clmul
    }

    /// Reduces an unreduced product sum of degree at most `2m - 2`.
    pub fn reduce(self, sum: u128) -> u64 {
        #[cfg(target_arch = "x86_64")]
        if self.clmul {
            // SAFETY: `new` takes this lane only from a bundle, and `detect`
            // publishes one only with PCLMULQDQ and SSE4.1.
            return unsafe { crate::x86::clmul::reduce_sum(sum, self.modulus) };
        }
        self.modulus.reduce_portable(sum)
    }

    /// The field product of two words below `2^m`.
    pub fn mul(self, a: u64, b: u64) -> u64 {
        self.dot(&[a], &[b], |_, &x| x)
    }

    /// XORs the unreduced products `factor · word(x[i])` into `sums[i]`, so
    /// that a sequence of updates is reduced once per entry by
    /// [`Self::reduce`].
    ///
    /// # Panics
    ///
    /// Panics if `sums.len() != x.len()`.
    pub fn axpy<T>(self, sums: &mut [u128], factor: u64, x: &[T], word: impl Fn(&T) -> u64) {
        assert_eq!(sums.len(), x.len(), "WordDot::axpy: length mismatch");
        #[cfg(target_arch = "x86_64")]
        if self.clmul {
            // SAFETY: `new` takes this lane only from a bundle, and `detect`
            // publishes one only with PCLMULQDQ and SSE4.1.
            return unsafe { crate::x86::clmul::axpy_unreduced(sums, factor, x, word) };
        }
        for (sum, x) in sums.iter_mut().zip(x) {
            *sum ^= crate::clmul_u64_scalar(factor, word(x));
        }
    }

    /// Returns `Σ word(Left, a[i]) · word(Right, b[i])` reduced modulo the
    /// field polynomial.
    ///
    /// # Panics
    ///
    /// Panics if `a.len() != b.len()`.
    // Selects a lane around a shared kernel; a call would show in short sums.
    #[inline(always)]
    pub fn dot<T>(self, a: &[T], b: &[T], word: impl Fn(Side, &T) -> u64) -> u64 {
        assert_eq!(a.len(), b.len(), "WordDot::dot: length mismatch");
        #[cfg(target_arch = "x86_64")]
        if self.clmul {
            // SAFETY: `new` takes this lane only from a bundle, and `detect`
            // publishes one only with PCLMULQDQ and SSE4.1.
            return unsafe { crate::x86::clmul::dot_barrett(a, b, self.modulus, word) };
        }
        let sum = a.iter().zip(b).fold(0u128, |sum, (x, y)| {
            sum ^ crate::clmul_u64_scalar(word(Side::Left, x), word(Side::Right, y))
        });
        self.modulus.reduce_portable(sum)
    }

    /// Writes the linear combination `Σ factors[t] · word(rows[t][i])` of the
    /// rows to each `out[i]` through `write`, with one reduction per entry.
    ///
    /// # Panics
    ///
    /// Panics if a row differs in length from `out`.
    pub fn combine<T, O, const N: usize>(
        self,
        factors: [u64; N],
        rows: [&[T]; N],
        out: &mut [O],
        word: impl Fn(&T) -> u64,
        mut write: impl FnMut(&mut O, u64),
    ) {
        assert!(
            rows.iter().all(|row| row.len() == out.len()),
            "WordDot::combine: length mismatch"
        );
        #[cfg(target_arch = "x86_64")]
        if self.clmul {
            // SAFETY: `new` selects this lane only with PCLMULQDQ and SSE4.1.
            return unsafe {
                crate::x86::clmul::combine_barrett(factors, rows, out, self.modulus, word, write)
            };
        }
        for (i, cell) in out.iter_mut().enumerate() {
            let sum = factors.iter().zip(rows).fold(0u128, |sum, (&factor, row)| {
                sum ^ crate::clmul_u64_scalar(factor, word(&row[i]))
            });
            write(cell, self.modulus.reduce_portable(sum));
        }
    }

    /// Writes `out = A · rhs` for the CSR matrix `A` (`row_ptr`, `cols`,
    /// `values`) and the row-major `rhs` of `width` columns through `write`,
    /// one reduction per output entry. An empty row writes zeros. `word` reads
    /// the entries of `values` as [`Side::Left`] and of `rhs` as
    /// [`Side::Right`]. `check` receives slices that cover every entry before
    /// `word` reads it.
    ///
    /// `A` has `row_ptr.len() - 1` rows; row `r` holds the entries
    /// `row_ptr[r]..row_ptr[r + 1]` of `cols` and `values`, which have equal
    /// length. `rhs` has `rhs.len() / width` rows, every column of `cols` is
    /// below that count, and `out` has `width` entries per row of `A`. With
    /// `width == 0` nothing is read.
    ///
    /// # Panics
    ///
    /// Panics if `out` has another length, if `cols` and `values` differ in
    /// length, if an entry indexes past `rhs`, or if `row_ptr` is not
    /// nondecreasing within `cols`.
    ///
    /// # Complexity
    ///
    /// One carry-less product per stored entry and output column, and one
    /// reduction per output entry.
    #[allow(clippy::too_many_arguments)]
    pub fn csr<T, O>(
        self,
        row_ptr: &[usize],
        cols: &[usize],
        values: &[T],
        rhs: &[T],
        width: usize,
        out: &mut [O],
        check: impl Fn(&[T]),
        word: impl Fn(Side, &T) -> u64,
        mut write: impl FnMut(&mut O, u64),
    ) {
        let rows = row_ptr.len().saturating_sub(1);
        assert_eq!(
            Some(out.len()),
            rows.checked_mul(width),
            "WordDot::csr: output shape"
        );
        assert_eq!(cols.len(), values.len(), "WordDot::csr: entry count");
        if width == 0 {
            return;
        }
        #[cfg(target_arch = "x86_64")]
        if self.clmul && width == 1 {
            // Single entries cost least when each is checked as it is read.
            let word = |side, x: &T| {
                check(core::slice::from_ref(x));
                word(side, x)
            };
            // SAFETY: `new` selects this lane only with PCLMULQDQ and SSE4.1.
            return unsafe {
                crate::x86::clmul::csr_vector_barrett(
                    row_ptr,
                    cols,
                    values,
                    rhs,
                    out,
                    self.modulus,
                    word,
                    write,
                )
            };
        }
        #[cfg(target_arch = "x86_64")]
        if self.clmul {
            // SAFETY: `new` takes this lane only from a bundle, and `detect`
            // publishes one only with PCLMULQDQ and SSE4.1.
            return unsafe {
                crate::x86::clmul::csr_barrett(
                    row_ptr,
                    cols,
                    values,
                    rhs,
                    width,
                    out,
                    self.modulus,
                    check,
                    word,
                    write,
                )
            };
        }
        let mut sums = vec![0u128; width];
        for (bounds, dst) in row_ptr.windows(2).zip(out.chunks_exact_mut(width)) {
            let range = bounds[0]..bounds[1];
            sums.fill(0);
            check(&values[range.clone()]);
            for (value, &col) in values[range.clone()].iter().zip(&cols[range]) {
                let entry = word(Side::Left, value);
                let row = &rhs[col * width..][..width];
                check(row);
                for (sum, x) in sums.iter_mut().zip(row) {
                    *sum ^= crate::clmul_u64_scalar(entry, word(Side::Right, x));
                }
            }
            for (cell, &sum) in dst.iter_mut().zip(&sums) {
                write(cell, self.modulus.reduce_portable(sum));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `product` modulo `x^degree + low` by long division.
    fn naive_mod(mut product: u128, low: u64, degree: u32) -> u64 {
        let modulus = (1u128 << degree) | u128::from(low);
        while product >> degree != 0 {
            let top = 127 - product.leading_zeros();
            product ^= modulus << (top - degree);
        }
        product as u64
    }

    fn mask(degree: u32) -> u64 {
        u64::MAX >> (64 - degree)
    }

    fn word_lanes(modulus: WordModulus) -> Vec<WordDot> {
        let fns = crate::contract::require_detected("pclmulqdq+sse4.1", detect());
        vec![
            WordDot::new(modulus, None),
            WordDot::new(modulus, Some(&fns)),
        ]
    }

    /// The low terms of a modulus at each degree; reduction holds for any of
    /// them, irreducible or not.
    fn word_moduli() -> impl Iterator<Item = (u64, u32)> {
        let mut state = 0x2545_f491_4f6c_dd1du64;
        [1u32, 2, 7, 8, 16, 31, 32, 33, 62, 63, 64]
            .into_iter()
            .map(move |degree| {
                (
                    (crate::contract::splitmix64(&mut state) & mask(degree)) | 1,
                    degree,
                )
            })
    }

    fn words(count: usize, degree: u32, seed: u64) -> Vec<u64> {
        let mut state = seed;
        (0..count)
            .map(|_| crate::contract::splitmix64(&mut state) & mask(degree))
            .collect()
    }

    #[test]
    fn word_modulus_matches_long_division() {
        // x^4 + x + 1: x^8 = (x^4 + x + 1)(x^4 + x + 1) + x^2 + 1.
        assert_eq!(WordModulus::new(0b11, 4).mu_low, 0b11);
        // x^64 + x^4 + x^3 + x + 1: x^128 = (x^64 + x^4 + x^3 + x + 1)^2 + ...
        assert_eq!(WordModulus::new(0x1b, 64).mu_low, 0x1b);
        assert!(std::panic::catch_unwind(|| WordModulus::new(1, 65)).is_err());
        assert!(std::panic::catch_unwind(|| WordModulus::new(1, 0)).is_err());
        assert!(std::panic::catch_unwind(|| WordModulus::new(0b1011, 3)).is_err());
    }

    #[test]
    fn word_dot_sums_reduced_products() {
        for (modulus, degree) in word_moduli() {
            let a = words(65, degree, modulus);
            let b = words(65, degree, modulus.rotate_left(7));
            for dot in word_lanes(WordModulus::new(modulus, degree)) {
                for n in [0, 1, 2, 63, 64, 65] {
                    let expected = a[..n].iter().zip(&b[..n]).fold(0, |sum, (&x, &y)| {
                        sum ^ naive_mod(crate::clmul_u64_scalar(x, y), modulus, degree)
                    });
                    assert_eq!(
                        dot.dot(&a[..n], &b[..n], |_, &x| x),
                        expected,
                        "degree {degree}, length {n}, clmul {}",
                        dot.is_clmul()
                    );
                }
            }
        }
    }

    #[test]
    fn word_axpy_sequence_reduces_once_per_entry() {
        for (modulus, degree) in word_moduli() {
            let x = words(65, degree, modulus ^ 3);
            let factors = words(3, degree, modulus ^ 17);
            for dot in word_lanes(WordModulus::new(modulus, degree)) {
                for n in [0, 1, 63, 64, 65] {
                    let mut sums = vec![0u128; n];
                    for &factor in &factors {
                        dot.axpy(&mut sums, factor, &x[..n], |&w| w);
                    }
                    for (i, &sum) in sums.iter().enumerate() {
                        let expected = factors.iter().fold(0, |acc, &f| {
                            acc ^ naive_mod(crate::clmul_u64_scalar(f, x[i]), modulus, degree)
                        });
                        assert_eq!(dot.reduce(sum), expected, "degree {degree}, length {n}");
                    }
                }
                let (a, b) = (factors[0], factors[1]);
                let product = naive_mod(crate::clmul_u64_scalar(a, b), modulus, degree);
                assert_eq!(dot.mul(a, b), product, "degree {degree}");
            }
        }
    }

    #[test]
    fn word_combination_matches_reduced_products() {
        fn check<const N: usize>(dot: WordDot, modulus: u64, degree: u32) {
            let factors: [u64; N] = std::array::from_fn(|t| words(N, degree, modulus ^ 7)[t]);
            let rows: [_; N] = std::array::from_fn(|t| words(65, degree, modulus ^ (t as u64 + 9)));
            for n in [0, 1, 63, 64, 65] {
                let mut out = vec![u64::MAX; n];
                let parts = std::array::from_fn(|t| &rows[t][..n]);
                dot.combine(factors, parts, &mut out, |&x| x, |o, v| *o = v);
                for (i, &value) in out.iter().enumerate() {
                    let expected = (0..N).fold(0, |sum, t| {
                        let product = crate::clmul_u64_scalar(factors[t], rows[t][i]);
                        sum ^ naive_mod(product, modulus, degree)
                    });
                    assert_eq!(value, expected, "degree {degree}, {N} terms, length {n}");
                }
            }
        }
        for (modulus, degree) in word_moduli() {
            for dot in word_lanes(WordModulus::new(modulus, degree)) {
                check::<1>(dot, modulus, degree);
                check::<2>(dot, modulus, degree);
                check::<3>(dot, modulus, degree);
            }
        }
        for dot in word_lanes(WordModulus::new(0b11, 4)) {
            for second in [&[1][..], &[1, 2, 3]] {
                let rows = [&[1, 2][..], second];
                let unequal = || dot.combine([1, 1], rows, &mut [0, 0], |&x| x, |o, v| *o = v);
                assert!(std::panic::catch_unwind(unequal).is_err());
            }
        }
    }

    #[test]
    fn word_csr_matches_reduced_products_with_empty_rows() {
        let row_lengths = [0usize, 1, 0, 63, 64, 65, 2, 0];
        let mut row_ptr = vec![0];
        for len in row_lengths {
            row_ptr.push(row_ptr.last().unwrap() + len);
        }
        let nnz = *row_ptr.last().unwrap();
        let rhs_rows = 70;
        let cols: Vec<usize> = words(nnz, 32, 99)
            .into_iter()
            .map(|w| w as usize % rhs_rows)
            .collect();
        for (modulus, degree) in word_moduli() {
            let values = words(nnz, degree, modulus ^ 5);
            for width in [0, 1, 3, 8, 9, 16, 17] {
                let rhs = words(rhs_rows * width, degree, modulus ^ 11);
                let mut expected = vec![0u64; row_lengths.len() * width];
                for (r, dst) in expected.chunks_exact_mut(width.max(1)).enumerate() {
                    for k in row_ptr[r]..row_ptr[r + 1] {
                        for (j, cell) in dst.iter_mut().enumerate().take(width) {
                            let product =
                                crate::clmul_u64_scalar(values[k], rhs[cols[k] * width + j]);
                            *cell ^= naive_mod(product, modulus, degree);
                        }
                    }
                }
                for dot in word_lanes(WordModulus::new(modulus, degree)) {
                    let mut out = vec![u64::MAX; row_lengths.len() * width];
                    dot.csr(
                        &row_ptr,
                        &cols,
                        &values,
                        &rhs,
                        width,
                        &mut out,
                        |_| {},
                        |_, &x| x,
                        |o, v| *o = v,
                    );
                    assert_eq!(out, expected, "degree {degree}, width {width}");
                }
            }
        }
    }

    /// Every entry of a right row is read once after each check of the row.
    #[test]
    fn word_csr_checks_entries_before_it_reads_them() {
        use std::{cell::RefCell, collections::HashSet, ptr::from_ref};

        let row_ptr = [0, 3, 3, 4, 8];
        let cols = [0, 2, 0, 1, 2, 2, 1, 0];
        let values = words(cols.len(), 8, 5);
        for width in [1, 3, 8, 9, 16, 17] {
            let rhs = words(3 * width, 8, 11);
            for dot in word_lanes(WordModulus::new(0x1d, 8)) {
                let checked = RefCell::new(HashSet::new());
                let mut out = vec![0; (row_ptr.len() - 1) * width];
                dot.csr(
                    &row_ptr,
                    &cols,
                    &values,
                    &rhs,
                    width,
                    &mut out,
                    |entries| checked.borrow_mut().extend(entries.iter().map(from_ref)),
                    |side, x| {
                        let known = match side {
                            Side::Left => checked.borrow().contains(&from_ref(x)),
                            Side::Right => checked.borrow_mut().remove(&from_ref(x)),
                        };
                        assert!(known, "{side:?}, width {width}, clmul {}", dot.is_clmul());
                        *x
                    },
                    |o, v| *o = v,
                );
            }
        }
    }

    #[test]
    fn clmul_batch_checks_the_slice_lengths() {
        let fns = crate::contract::require_detected("pclmulqdq+sse4.1", detect());
        let batch = fns.clmul_batch_fn.unwrap();
        assert!(std::panic::catch_unwind(|| batch(&[1], &[], &mut [0])).is_err());
        assert!(std::panic::catch_unwind(|| batch(&[1], &[1], &mut [])).is_err());
    }

    #[test]
    fn test_detection() {
        let fns = detect();
        #[cfg(target_arch = "x86_64")]
        {
            use std::arch::is_x86_feature_detected;
            if is_x86_feature_detected!("pclmulqdq") && is_x86_feature_detected!("sse4.1") {
                assert!(fns.is_some());
            }
        }
    }
}

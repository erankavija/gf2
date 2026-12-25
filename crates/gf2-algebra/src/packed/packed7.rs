//! Packed `F_7` element / vector encoding.
//!
//! # Encoding
//!
//! Each `u64` packs 16 elements at 4-bit slots; slot `i` occupies bits
//! `[4i .. 4i+4)` and holds a canonical value `0..=6`, so bit `4i+3` is
//! always zero. Binary ops go through three 64 KiB compile-time lookup
//! tables indexed by `a_byte | (b_byte << 8)`, each byte holding two adjacent
//! slots: 8 lookups per `u64`. A byte pair containing a slot value ≥ 7 maps
//! to 0.

use core::fmt;

use gf2_core::gfp::Fp;

use super::{fmt_lanes, PackedField, PackedFieldVec, PackedMatrix};

use gf2_kernels_simd::bipedal::packed7::{build_add7_lut, build_mul7_lut, build_sub7_lut};

/// Packed-byte addition modulo 7 using the [kernel table layout](gf2_kernels_simd::bipedal::packed7::ADD7_LUT).
pub static ADD_LUT: [u8; 65536] = build_add7_lut();

/// Packed-byte subtraction modulo 7 using the [kernel table layout](gf2_kernels_simd::bipedal::packed7::SUB7_LUT).
pub static SUB_LUT: [u8; 65536] = build_sub7_lut();

/// Packed-byte multiplication modulo 7 using the [kernel table layout](gf2_kernels_simd::bipedal::packed7::MUL7_LUT).
pub static MUL_LUT: [u8; 65536] = build_mul7_lut();

/// Apply a binary LUT op to one pair of packed `u64` words: 8 lookups.
#[inline]
fn binary_op_word(a: u64, b: u64, lut: &[u8; 65536]) -> u64 {
    let mut r: u64 = 0;
    let mut i = 0;
    while i < 8 {
        let ap = ((a >> (8 * i)) & 0xff) as usize;
        let bp = ((b >> (8 * i)) & 0xff) as usize;
        let key = ap | (bp << 8);
        r |= (lut[key] as u64) << (8 * i);
        i += 1;
    }
    r
}

/// 16 `F_7` lanes in one `u64`, encoded as in the [module docs](self).
#[derive(Copy, Clone, Eq, PartialEq)]
pub struct Packed7 {
    w: u64,
}

impl fmt::Debug for Packed7 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt_lanes(f, "Packed7", (0..LANES).map(|i| self.lane(i).value()))
    }
}

/// Number of F_7 lanes packed into one [`Packed7`].
pub const LANES: usize = 16;

impl Packed7 {
    /// Product of the first `n` lanes; lanes `n..LANES` are ignored.
    ///
    /// # Panics
    ///
    /// Panics if `n == 0` or `n > LANES`.
    ///
    /// # Complexity
    ///
    /// `O(n)` scalar multiplications.
    pub fn fold_mul_first_n(self, n: usize) -> Fp<7> {
        assert!(
            (1..=LANES).contains(&n),
            "Packed7::fold_mul_first_n: n must satisfy 1 <= n <= {LANES}; got n = {n}"
        );
        let mut acc = Fp::<7>::new(1);
        for i in 0..n {
            acc = acc * self.lane(i);
        }
        acc
    }
}

impl Packed7 {
    /// [`PackedField::add`] as an inherent method: a fixed proof target for
    /// `proofs/Gf2Algebra/Proofs/Packed7Correctness.lean`, independent of
    /// trait dispatch.
    #[inline]
    pub fn add_inherent(self, rhs: Self) -> Self {
        <Self as PackedField<Fp<7>>>::add(self, rhs)
    }

    /// [`PackedField::sub`] as an inherent proof target; see
    /// [`Self::add_inherent`].
    #[inline]
    pub fn sub_inherent(self, rhs: Self) -> Self {
        <Self as PackedField<Fp<7>>>::sub(self, rhs)
    }

    /// [`PackedField::mul`] as an inherent proof target; see
    /// [`Self::add_inherent`].
    #[inline]
    pub fn mul_inherent(self, rhs: Self) -> Self {
        <Self as PackedField<Fp<7>>>::mul(self, rhs)
    }

    /// [`PackedField::neg`] as an inherent proof target; see
    /// [`Self::add_inherent`].
    #[inline]
    pub fn neg_inherent(self) -> Self {
        <Self as PackedField<Fp<7>>>::neg(self)
    }
}

impl PackedField<Fp<7>> for Packed7 {
    const LANES: usize = LANES;

    #[inline]
    fn zero() -> Self {
        Self { w: 0 }
    }

    #[inline]
    fn one() -> Self {
        Self {
            w: 0x1111_1111_1111_1111u64,
        }
    }

    #[inline]
    fn splat(x: Fp<7>) -> Self {
        Self {
            w: x.value().wrapping_mul(0x1111_1111_1111_1111u64),
        }
    }

    #[inline]
    fn add(self, rhs: Self) -> Self {
        Self {
            w: binary_op_word(self.w, rhs.w, &ADD_LUT),
        }
    }

    #[inline]
    fn sub(self, rhs: Self) -> Self {
        Self {
            w: binary_op_word(self.w, rhs.w, &SUB_LUT),
        }
    }

    /// `0 - self` through `SUB_LUT`.
    #[inline]
    fn neg(self) -> Self {
        Self {
            w: binary_op_word(0u64, self.w, &SUB_LUT),
        }
    }

    #[inline]
    fn mul(self, rhs: Self) -> Self {
        Self {
            w: binary_op_word(self.w, rhs.w, &MUL_LUT),
        }
    }

    #[inline]
    fn lane(self, i: usize) -> Fp<7> {
        assert!(
            i < LANES,
            "Packed7::lane: index {i} out of range (LANES = {LANES})"
        );
        Fp::<7>::new((self.w >> (4 * i)) & 0xf)
    }

    #[inline]
    fn with_lane(self, i: usize, x: Fp<7>) -> Self {
        assert!(
            i < LANES,
            "Packed7::with_lane: index {i} out of range (LANES = {LANES})"
        );
        let mask = 0xfu64 << (4 * i);
        Self {
            w: (self.w & !mask) | (x.value() << (4 * i)),
        }
    }

    #[inline]
    fn all_zero(self) -> bool {
        self.w == 0
    }
}

/// Variable-length packed `F_7` vector: `len_lanes` elements in a `Vec<u64>`,
/// 16 elements per word at 4-bit slots.
///
/// # Mask-tail invariant
///
/// Slots beyond `len_lanes` in the last word are zero; every mutating
/// operation restores this through `Packed7Vec::mask_tail`.
///
/// # Complexity
///
/// Lane-wise operations are `O(ceil(len_lanes / 16))`; `get` is `O(1)`.
#[derive(Clone)]
pub struct Packed7Vec {
    words: Vec<u64>,
    len_lanes: usize,
}

impl Packed7Vec {
    #[inline]
    fn n_words(len: usize) -> usize {
        len.div_ceil(16)
    }

    /// Zero all slots beyond `self.len_lanes` in the last word.
    fn mask_tail(&mut self) {
        let n = self.words.len();
        if n == 0 {
            return;
        }
        let used = self.len_lanes - 16 * (n - 1); // lanes in last word
        if used == 16 {
            return; // full word; no padding to mask
        }
        let mask = (1u64 << (4 * used)) - 1;
        self.words[n - 1] &= mask;
    }

    /// Lane-wise in-place additive inverse: `self[i] = -self[i]` for every `i`.
    pub fn neg_assign(&mut self) {
        for w in self.words.iter_mut() {
            *w = binary_op_word(0u64, *w, &SUB_LUT);
        }
        self.mask_tail();
    }
}

impl PartialEq for Packed7Vec {
    /// Canonical-decode equality: two vectors are equal iff they have the
    /// same `len_lanes` and every decoded lane is equal.
    ///
    /// The mask-tail invariant makes the word-by-word comparison exact.
    fn eq(&self, other: &Self) -> bool {
        self.len_lanes == other.len_lanes && self.words == other.words
    }
}

impl Eq for Packed7Vec {}

impl fmt::Debug for Packed7Vec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt_lanes(
            f,
            "Packed7Vec",
            (0..self.len_lanes).map(|i| self.get(i).value()),
        )
    }
}

impl PackedFieldVec<Fp<7>> for Packed7Vec {
    type Element = Packed7;

    fn zeros(len: usize) -> Self {
        let n_words = Self::n_words(len);
        Self {
            words: vec![0u64; n_words],
            len_lanes: len,
        }
    }

    fn from_field_slice(xs: &[Fp<7>]) -> Self {
        let len = xs.len();
        let n_words = Self::n_words(len);
        let mut words = vec![0u64; n_words];
        for (i, &x) in xs.iter().enumerate() {
            let w = i / 16;
            let s = i % 16;
            words[w] |= x.value() << (4 * s);
        }
        let mut out = Self {
            words,
            len_lanes: len,
        };
        out.mask_tail();
        out
    }

    #[inline]
    fn len(&self) -> usize {
        self.len_lanes
    }

    fn get(&self, i: usize) -> Fp<7> {
        assert!(
            i < self.len_lanes,
            "Packed7Vec::get: index {i} out of range (len = {})",
            self.len_lanes
        );
        Fp::<7>::new((self.words[i / 16] >> (4 * (i % 16))) & 0xf)
    }

    fn add_assign(&mut self, rhs: &Self) {
        assert_eq!(
            self.len_lanes, rhs.len_lanes,
            "Packed7Vec::add_assign: length mismatch ({} != {})",
            self.len_lanes, rhs.len_lanes
        );
        for i in 0..self.words.len() {
            self.words[i] = binary_op_word(self.words[i], rhs.words[i], &ADD_LUT);
        }
        self.mask_tail();
    }

    fn sub_assign(&mut self, rhs: &Self) {
        assert_eq!(
            self.len_lanes, rhs.len_lanes,
            "Packed7Vec::sub_assign: length mismatch ({} != {})",
            self.len_lanes, rhs.len_lanes
        );
        for i in 0..self.words.len() {
            self.words[i] = binary_op_word(self.words[i], rhs.words[i], &SUB_LUT);
        }
        self.mask_tail();
    }

    fn mul_assign(&mut self, rhs: &Self) {
        assert_eq!(
            self.len_lanes, rhs.len_lanes,
            "Packed7Vec::mul_assign: length mismatch ({} != {})",
            self.len_lanes, rhs.len_lanes
        );
        for i in 0..self.words.len() {
            self.words[i] = binary_op_word(self.words[i], rhs.words[i], &MUL_LUT);
        }
        self.mask_tail();
    }

    fn all_zero(&self) -> bool {
        self.words.iter().all(|&w| w == 0)
    }
}

/// `F_7` matrix with [`Packed7Vec`] columns.
pub type Packed7Matrix = PackedMatrix<7, Packed7Vec>;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packed::tests::check_arithmetic;

    fn pack(lanes: &[Fp<7>]) -> Packed7 {
        lanes
            .iter()
            .enumerate()
            .fold(Packed7::zero(), |packed, (i, &x)| packed.with_lane(i, x))
    }

    fn scalar_add(a: u64, b: u64) -> u64 {
        (a + b) % 7
    }
    fn scalar_sub(a: u64, b: u64) -> u64 {
        (a + 7 - b) % 7
    }
    fn scalar_mul(a: u64, b: u64) -> u64 {
        (a * b) % 7
    }
    fn scalar_neg(a: u64) -> u64 {
        (7 - a) % 7
    }

    #[test]
    fn test_add_lut_spot_check() {
        let a_byte: usize = (5 << 4) | 3;
        let b_byte: usize = (2 << 4) | 4;
        let key = a_byte | (b_byte << 8);
        let result = ADD_LUT[key];
        assert_eq!(result & 0xf, scalar_add(3, 4) as u8, "add low nibble");
        assert_eq!(
            (result >> 4) & 0xf,
            scalar_add(5, 2) as u8,
            "add high nibble"
        );

        let a2: usize = (6 << 4) | 6;
        let b2: usize = (1 << 4) | 1;
        let key2 = a2 | (b2 << 8);
        let r2 = ADD_LUT[key2];
        assert_eq!(r2 & 0xf, scalar_add(6, 1) as u8);
        assert_eq!((r2 >> 4) & 0xf, scalar_add(6, 1) as u8);
    }

    #[test]
    fn test_sub_lut_spot_check() {
        let a_byte: usize = (2 << 4) | 1;
        let b_byte: usize = (5 << 4) | 4;
        let key = a_byte | (b_byte << 8);
        let result = SUB_LUT[key];
        assert_eq!(result & 0xf, scalar_sub(1, 4) as u8, "sub low nibble");
        assert_eq!(
            (result >> 4) & 0xf,
            scalar_sub(2, 5) as u8,
            "sub high nibble"
        );
    }

    #[test]
    fn test_mul_lut_spot_check() {
        let a_byte: usize = (4 << 4) | 3;
        let b_byte: usize = (5 << 4) | 4;
        let key = a_byte | (b_byte << 8);
        let result = MUL_LUT[key];
        assert_eq!(
            result & 0xf,
            scalar_mul(3, 4) as u8,
            "mul low nibble (3*4=12%7=5)"
        );
        assert_eq!(
            (result >> 4) & 0xf,
            scalar_mul(4, 5) as u8,
            "mul high nibble (4*5=20%7=6)"
        );
    }

    // Exhaustive LUT contract: the `{add,sub,mul}_lut_spec` axioms of
    // `proofs/Gf2Algebra/Proofs/Packed7Correctness.lean` state exactly what
    // these tests check over all 65536 keys.

    #[test]
    fn test_add_lut_contract_exhaustive() {
        for (key, &got) in ADD_LUT.iter().enumerate() {
            let a0 = (key & 0xf) as u64;
            let a1 = ((key >> 4) & 0xf) as u64;
            let b0 = ((key >> 8) & 0xf) as u64;
            let b1 = ((key >> 12) & 0xf) as u64;
            let expected: u8 = if a0 < 7 && a1 < 7 && b0 < 7 && b1 < 7 {
                (((a0 + b0) % 7) | (((a1 + b1) % 7) << 4)) as u8
            } else {
                0
            };
            assert_eq!(got, expected, "ADD_LUT[{key:#06x}]");
        }
    }

    #[test]
    fn test_sub_lut_contract_exhaustive() {
        for (key, &got) in SUB_LUT.iter().enumerate() {
            let a0 = (key & 0xf) as u64;
            let a1 = ((key >> 4) & 0xf) as u64;
            let b0 = ((key >> 8) & 0xf) as u64;
            let b1 = ((key >> 12) & 0xf) as u64;
            let expected: u8 = if a0 < 7 && a1 < 7 && b0 < 7 && b1 < 7 {
                (((a0 + 7 - b0) % 7) | (((a1 + 7 - b1) % 7) << 4)) as u8
            } else {
                0
            };
            assert_eq!(got, expected, "SUB_LUT[{key:#06x}]");
        }
    }

    #[test]
    fn test_mul_lut_contract_exhaustive() {
        for (key, &got) in MUL_LUT.iter().enumerate() {
            let a0 = (key & 0xf) as u64;
            let a1 = ((key >> 4) & 0xf) as u64;
            let b0 = ((key >> 8) & 0xf) as u64;
            let b1 = ((key >> 12) & 0xf) as u64;
            let expected: u8 = if a0 < 7 && a1 < 7 && b0 < 7 && b1 < 7 {
                (((a0 * b0) % 7) | (((a1 * b1) % 7) << 4)) as u8
            } else {
                0
            };
            assert_eq!(got, expected, "MUL_LUT[{key:#06x}]");
        }
    }

    #[test]
    fn test_lut_non_canonical_yields_zero() {
        let a_byte: usize = 7;
        let b_byte: usize = 0;
        let key = a_byte | (b_byte << 8);
        assert_eq!(ADD_LUT[key] & 0xf, 0, "non-canonical a_lo must yield 0");
    }

    #[test]
    fn test_with_lane_writes_the_nibble_of_its_lane() {
        let packed = pack(&core::array::from_fn::<_, 16, _>(|i| Fp::new(i as u64)));
        assert_eq!(packed.w, 0x1065_4321_0654_3210);
    }

    #[test]
    fn test_lane_all_values() {
        for v in 0u64..7 {
            let p = Packed7::splat(Fp::<7>::new(v));
            for i in 0..16 {
                assert_eq!(p.lane(i).value(), v, "lane {i}");
            }
        }
    }

    #[test]
    #[should_panic(expected = "out of range")]
    fn test_lane_panics_on_16() {
        let _ = Packed7::zero().lane(16);
    }

    #[test]
    #[should_panic(expected = "out of range")]
    fn test_with_lane_panics_on_16() {
        let _ = Packed7::zero().with_lane(16, Fp::<7>::new(1));
    }

    #[test]
    fn test_exhaustive_add() {
        for a in 0u64..7 {
            for b in 0u64..7 {
                let pa = Packed7::splat(Fp::<7>::new(a));
                let pb = Packed7::splat(Fp::<7>::new(b));
                let r = pa.add(pb);
                let exp = scalar_add(a, b);
                for i in 0..16 {
                    assert_eq!(
                        r.lane(i).value(),
                        exp,
                        "add({a},{b}) lane {i}: expected {exp}"
                    );
                }
            }
        }
    }

    #[test]
    fn test_exhaustive_sub() {
        for a in 0u64..7 {
            for b in 0u64..7 {
                let pa = Packed7::splat(Fp::<7>::new(a));
                let pb = Packed7::splat(Fp::<7>::new(b));
                let r = pa.sub(pb);
                let exp = scalar_sub(a, b);
                for i in 0..16 {
                    assert_eq!(
                        r.lane(i).value(),
                        exp,
                        "sub({a},{b}) lane {i}: expected {exp}"
                    );
                }
            }
        }
    }

    #[test]
    fn test_exhaustive_mul() {
        for a in 0u64..7 {
            for b in 0u64..7 {
                let pa = Packed7::splat(Fp::<7>::new(a));
                let pb = Packed7::splat(Fp::<7>::new(b));
                let r = pa.mul(pb);
                let exp = scalar_mul(a, b);
                for i in 0..16 {
                    assert_eq!(
                        r.lane(i).value(),
                        exp,
                        "mul({a},{b}) lane {i}: expected {exp}"
                    );
                }
            }
        }
    }

    #[test]
    fn test_exhaustive_neg() {
        for a in 0u64..7 {
            let pa = Packed7::splat(Fp::<7>::new(a));
            let r = pa.neg();
            let exp = scalar_neg(a);
            for i in 0..16 {
                assert_eq!(r.lane(i).value(), exp, "neg({a}) lane {i}: expected {exp}");
            }
        }
    }

    #[test]
    fn test_per_lane_mixed_add() {
        let a_vals: [u64; 16] = [0, 1, 2, 3, 4, 5, 6, 0, 1, 2, 3, 4, 5, 6, 0, 1];
        let b_vals: [u64; 16] = [6, 5, 4, 3, 2, 1, 0, 6, 5, 4, 3, 2, 1, 0, 6, 5];
        let a_arr: [Fp<7>; 16] = core::array::from_fn(|i| Fp::<7>::new(a_vals[i]));
        let b_arr: [Fp<7>; 16] = core::array::from_fn(|i| Fp::<7>::new(b_vals[i]));
        let pa = pack(&a_arr);
        let pb = pack(&b_arr);
        let r = pa.add(pb);
        for i in 0..16 {
            assert_eq!(
                r.lane(i).value(),
                scalar_add(a_vals[i], b_vals[i]),
                "lane {i}"
            );
        }
    }

    #[test]
    fn test_per_lane_mixed_mul() {
        let a_vals: [u64; 16] = [1, 2, 3, 4, 5, 6, 0, 1, 2, 3, 4, 5, 6, 0, 1, 2];
        let b_vals: [u64; 16] = [2, 3, 4, 5, 6, 0, 1, 2, 3, 4, 5, 6, 0, 1, 2, 3];
        let a_arr: [Fp<7>; 16] = core::array::from_fn(|i| Fp::<7>::new(a_vals[i]));
        let b_arr: [Fp<7>; 16] = core::array::from_fn(|i| Fp::<7>::new(b_vals[i]));
        let pa = pack(&a_arr);
        let pb = pack(&b_arr);
        let r = pa.mul(pb);
        for i in 0..16 {
            assert_eq!(
                r.lane(i).value(),
                scalar_mul(a_vals[i], b_vals[i]),
                "lane {i}"
            );
        }
    }

    #[test]
    fn packed_arithmetic_properties() {
        check_arithmetic::<7, _>(pack);
    }

    fn make_vec(len: usize) -> (Packed7Vec, Packed7Vec) {
        let a_vals: Vec<Fp<7>> = (0..len).map(|i| Fp::<7>::new((i as u64 * 3) % 7)).collect();
        let b_vals: Vec<Fp<7>> = (0..len)
            .map(|i| Fp::<7>::new((i as u64 * 5 + 1) % 7))
            .collect();
        (
            Packed7Vec::from_field_slice(&a_vals),
            Packed7Vec::from_field_slice(&b_vals),
        )
    }

    fn check_op_vec(len: usize, op: &str) {
        let (mut a, b) = make_vec(len);
        let a_vals: Vec<u64> = (0..len).map(|i| a.get(i).value()).collect();
        let b_vals: Vec<u64> = (0..len).map(|i| b.get(i).value()).collect();
        match op {
            "add" => {
                a.add_assign(&b);
                for (i, (&av, &bv)) in a_vals.iter().zip(b_vals.iter()).enumerate() {
                    assert_eq!(
                        a.get(i).value(),
                        scalar_add(av, bv),
                        "add len={len} lane {i}"
                    );
                }
            }
            "sub" => {
                a.sub_assign(&b);
                for (i, (&av, &bv)) in a_vals.iter().zip(b_vals.iter()).enumerate() {
                    assert_eq!(
                        a.get(i).value(),
                        scalar_sub(av, bv),
                        "sub len={len} lane {i}"
                    );
                }
            }
            "mul" => {
                a.mul_assign(&b);
                for (i, (&av, &bv)) in a_vals.iter().zip(b_vals.iter()).enumerate() {
                    assert_eq!(
                        a.get(i).value(),
                        scalar_mul(av, bv),
                        "mul len={len} lane {i}"
                    );
                }
            }
            "neg" => {
                a.neg_assign();
                for (i, &av) in a_vals.iter().enumerate() {
                    assert_eq!(a.get(i).value(), scalar_neg(av), "neg len={len} lane {i}");
                }
            }
            _ => panic!("unknown op"),
        }
    }

    #[test]
    fn test_packed7vec_word_boundaries() {
        for &len in &[0usize, 1, 15, 16, 17, 63, 64, 65, 127, 128, 129] {
            for op in &["add", "sub", "mul", "neg"] {
                check_op_vec(len, op);
            }
        }
    }

    #[test]
    fn test_packed7vec_mask_tail_invariant() {
        for &len in &[1usize, 15, 16, 17, 63, 64, 65, 127, 128, 129] {
            let v = Packed7Vec::zeros(len);
            if !v.words.is_empty() {
                let n = v.words.len();
                let used = len - 16 * (n - 1);
                if used < 16 {
                    let mask = (1u64 << (4 * used)) - 1;
                    assert_eq!(
                        v.words[n - 1] & !mask,
                        0,
                        "padding must be zero for len={len}"
                    );
                }
            }
            let vals: Vec<Fp<7>> = (0..len).map(|i| Fp::<7>::new((i as u64) % 7)).collect();
            let v2 = Packed7Vec::from_field_slice(&vals);
            if !v2.words.is_empty() {
                let n = v2.words.len();
                let used = len - 16 * (n - 1);
                if used < 16 {
                    let mask = (1u64 << (4 * used)) - 1;
                    assert_eq!(
                        v2.words[n - 1] & !mask,
                        0,
                        "padding must be zero after from_field_slice for len={len}"
                    );
                }
            }
        }
    }

    #[test]
    fn test_zero_is_all_zero() {
        assert!(Packed7::zero().all_zero());
        assert!(Packed7Vec::zeros(0).all_zero());
        assert!(Packed7Vec::zeros(17).all_zero());
    }

    #[test]
    fn test_one_has_correct_lanes() {
        let o = Packed7::one();
        for i in 0..16 {
            assert_eq!(o.lane(i), Fp::<7>::new(1), "one lane {i}");
        }
    }

    #[test]
    fn test_splat_zero_is_all_zero() {
        let z = Packed7::splat(Fp::<7>::new(0));
        assert!(z.all_zero());
    }

    #[test]
    fn test_packed_field_trait_lanes() {
        assert_eq!(<Packed7 as PackedField<Fp<7>>>::LANES, 16);
    }

    #[test]
    fn test_packed_field_trait_ops() {
        let a = <Packed7 as PackedField<Fp<7>>>::splat(Fp::<7>::new(4));
        let b = <Packed7 as PackedField<Fp<7>>>::splat(Fp::<7>::new(5));
        assert_eq!(a.add(b).lane(0), Fp::<7>::new(2));
        assert_eq!(a.sub(b).lane(0), Fp::<7>::new(6));
        assert_eq!(a.mul(b).lane(0), Fp::<7>::new(6));
        assert_eq!(a.neg().lane(0), Fp::<7>::new(3));
    }

    #[test]
    fn test_fold_mul_first_n_is_the_product_of_the_leading_lanes() {
        crate::packed::tests::check_fold(Packed7::fold_mul_first_n);
    }

    #[test]
    #[should_panic(expected = "n must satisfy 1 <= n")]
    fn test_fold_mul_first_n_panic_n0() {
        let _ = Packed7::one().fold_mul_first_n(0);
    }

    #[test]
    #[should_panic(expected = "n must satisfy 1 <= n")]
    fn test_fold_mul_first_n_panic_n17() {
        let _ = Packed7::one().fold_mul_first_n(17);
    }

    #[test]
    fn test_add_inherent_matches_trait() {
        for a in 0u64..7 {
            for b in 0u64..7 {
                let pa = Packed7::splat(Fp::<7>::new(a));
                let pb = Packed7::splat(Fp::<7>::new(b));
                let via_inherent = Packed7::add_inherent(pa, pb);
                let via_trait = pa.add(pb);
                assert_eq!(via_inherent, via_trait, "add_inherent({a},{b})");
            }
        }
    }

    #[test]
    fn test_sub_inherent_matches_trait() {
        for a in 0u64..7 {
            for b in 0u64..7 {
                let pa = Packed7::splat(Fp::<7>::new(a));
                let pb = Packed7::splat(Fp::<7>::new(b));
                let via_inherent = Packed7::sub_inherent(pa, pb);
                let via_trait = pa.sub(pb);
                assert_eq!(via_inherent, via_trait, "sub_inherent({a},{b})");
            }
        }
    }

    #[test]
    fn test_mul_inherent_matches_trait() {
        for a in 0u64..7 {
            for b in 0u64..7 {
                let pa = Packed7::splat(Fp::<7>::new(a));
                let pb = Packed7::splat(Fp::<7>::new(b));
                let via_inherent = Packed7::mul_inherent(pa, pb);
                let via_trait = pa.mul(pb);
                assert_eq!(via_inherent, via_trait, "mul_inherent({a},{b})");
            }
        }
    }

    #[test]
    fn test_neg_inherent_matches_trait() {
        for a in 0u64..7 {
            let pa = Packed7::splat(Fp::<7>::new(a));
            let via_inherent = Packed7::neg_inherent(pa);
            let via_trait = pa.neg();
            assert_eq!(via_inherent, via_trait, "neg_inherent({a})");
        }
    }

    #[test]
    fn test_packed7vec_partialeq_equal() {
        let xs: Vec<Fp<7>> = (0..20).map(|i| Fp::<7>::new((i as u64) % 7)).collect();
        let a = Packed7Vec::from_field_slice(&xs);
        let b = Packed7Vec::from_field_slice(&xs);
        assert_eq!(a, b);
    }

    #[test]
    fn test_packed7vec_partialeq_different_values() {
        let xs1: Vec<Fp<7>> = vec![Fp::<7>::new(1), Fp::<7>::new(2)];
        let xs2: Vec<Fp<7>> = vec![Fp::<7>::new(1), Fp::<7>::new(3)];
        let a = Packed7Vec::from_field_slice(&xs1);
        let b = Packed7Vec::from_field_slice(&xs2);
        assert_ne!(a, b);
    }

    #[test]
    fn test_packed7vec_partialeq_different_len() {
        let xs1: Vec<Fp<7>> = vec![Fp::<7>::new(1)];
        let xs2: Vec<Fp<7>> = vec![Fp::<7>::new(1), Fp::<7>::new(1)];
        let a = Packed7Vec::from_field_slice(&xs1);
        let b = Packed7Vec::from_field_slice(&xs2);
        assert_ne!(a, b);
    }

    #[test]
    fn test_packed7vec_debug_contains_lanes() {
        let xs: Vec<Fp<7>> = vec![Fp::<7>::new(3), Fp::<7>::new(6)];
        let v = Packed7Vec::from_field_slice(&xs);
        let s = format!("{v:?}");
        assert!(
            s.contains("lanes"),
            "debug output should contain 'lanes': {s}"
        );
    }

    #[test]
    #[should_panic(expected = "out of range")]
    fn test_packed7vec_get_panic_out_of_range() {
        let v = Packed7Vec::zeros(3);
        let _ = v.get(3);
    }

    #[test]
    #[should_panic(expected = "length mismatch")]
    fn test_packed7vec_add_assign_length_mismatch() {
        let mut a = Packed7Vec::zeros(2);
        let b = Packed7Vec::zeros(3);
        a.add_assign(&b);
    }

    #[test]
    #[should_panic(expected = "length mismatch")]
    fn test_packed7vec_sub_assign_length_mismatch() {
        let mut a = Packed7Vec::zeros(2);
        let b = Packed7Vec::zeros(3);
        a.sub_assign(&b);
    }

    #[test]
    #[should_panic(expected = "length mismatch")]
    fn test_packed7vec_mul_assign_length_mismatch() {
        let mut a = Packed7Vec::zeros(2);
        let b = Packed7Vec::zeros(3);
        a.mul_assign(&b);
    }

    #[test]
    fn test_packed7vec_words_encode_lanes() {
        let xs: Vec<Fp<7>> = vec![Fp::<7>::new(3), Fp::<7>::new(5)];
        let v = Packed7Vec::from_field_slice(&xs);
        assert_eq!(v.words, [(5u64 << 4) | 3u64]);
    }

    #[test]
    fn test_packed7vec_is_empty() {
        assert!(Packed7Vec::zeros(0).is_empty());
        assert!(!Packed7Vec::zeros(1).is_empty());
        assert!(!Packed7Vec::zeros(16).is_empty());
    }

    #[test]
    fn test_packed7vec_neg_assign_correctness() {
        let xs: Vec<Fp<7>> = (0..7).map(|i| Fp::<7>::new(i as u64)).collect();
        let mut v = Packed7Vec::from_field_slice(&xs);
        v.neg_assign();
        for i in 0..7usize {
            let expected = scalar_neg(i as u64);
            assert_eq!(v.get(i).value(), expected, "neg_assign lane {i}");
        }
    }
}

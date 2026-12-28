//! Carry-free Kronecker substitution of two polynomial halves.

use super::{FieldVec, FiniteField, SpFieldMatrix, SparseProductPacking};
#[cfg(test)]
use crate::field::resources::TableKind;
use crate::field::resources::{Resolution, TablePermit};
use crate::field::{CoordinateLayout, PresentationCoordinates};
use crate::gfp::Fp;
use crate::reference::{Routes, SparseForward};

type Halves = [u64; 2];
const WORD_BITS: usize = u64::BITS as usize;

#[derive(Clone, Copy)]
struct Geometry {
    prime: u64,
    degree: usize,
    half: usize,
    bits: usize,
    mask: u64,
    chunk: usize,
}

impl Geometry {
    #[inline]
    fn new(p: u64, degree: usize) -> Option<Self> {
        // Both half-products must replace a coefficient convolution.
        if !(4..=WORD_BITS).contains(&degree) {
            return None;
        }
        let half = degree.div_ceil(2);
        let bits = WORD_BITS / half;
        let mask = (1u64 << bits) - 1;
        let per_product = (p - 1).checked_pow(2)?.checked_mul(4 * half as u64)?;
        let chunk = usize::try_from(mask / per_product).unwrap_or(usize::MAX);
        (chunk > 0).then_some(Self {
            prime: p,
            degree,
            half,
            bits,
            mask,
            chunk,
        })
    }

    #[inline]
    fn pack<F>(
        self,
        values: &[F],
        encode: impl Fn(&F, &mut [u64]) -> Option<()>,
    ) -> Option<Vec<Halves>> {
        let mut scratch = [0; WORD_BITS];
        let digits = &mut scratch[..self.degree];
        let pack_half = |digits: &[u64]| digits.iter().rev().fold(0, |v, d| (v << self.bits) | d);
        let mut result = Vec::with_capacity(values.len());
        for value in values {
            encode(value, digits)?;
            let (lo, hi) = digits.split_at(self.half);
            result.push([pack_half(lo), pack_half(hi)]);
        }
        Some(result)
    }
}

pub(super) enum Fold<T> {
    Linear([T; 2]),
    General(Vec<T>),
}

impl<T> Fold<T> {
    pub(super) fn from_modulus(coefficients: &[u64], mut convert: impl FnMut(u64) -> T) -> Self {
        if coefficients[2..].iter().all(|&c| c == 0) {
            Self::Linear([convert(coefficients[0]), convert(coefficients[1])])
        } else {
            Self::General(coefficients.iter().copied().map(convert).collect())
        }
    }
}

pub(super) struct Packing {
    values: Vec<Halves>,
    // Coefficients of x^degree mod f.
    fold: Fold<u64>,
    mixed: bool,
}

impl Packing {
    fn build<F: FiniteField>(
        matrix: &SpFieldMatrix<F>,
        geometry: Geometry,
        coefficients: &[u64],
        pack: impl FnOnce(&[F]) -> Option<Vec<Halves>>,
    ) -> Option<Self> {
        let mut fits = false;
        let mut mixed = false;
        for bounds in matrix.row_ptr.windows(2) {
            let weight = bounds[1] - bounds[0];
            fits |= (1..=geometry.chunk).contains(&weight);
            mixed |= weight > geometry.chunk;
        }
        if !fits {
            return None;
        }
        let negative = |c| if c == 0 { 0 } else { geometry.prime - c };
        let fold = Fold::from_modulus(coefficients, negative);
        Some(Self {
            values: pack(&matrix.values)?,
            fold,
            mixed,
        })
    }

    pub(super) fn report(&self) -> (SparseProductPacking, usize) {
        let route = if self.mixed {
            SparseProductPacking::MixedConvolution
        } else {
            SparseProductPacking::Convolution
        };
        (route, self.values.len() * size_of::<Halves>())
    }
}

/// A packing in flat coordinates and the basis it was built for.
pub(super) struct FlatPacking {
    enter: Box<[usize]>,
    modulus: Box<[u64]>,
    pub(super) packing: Packing,
}

impl FlatPacking {
    fn serves<const P: u64>(&self, enter: &[usize], modulus: &[Fp<P>]) -> bool {
        *self.enter == *enter
            && self
                .modulus
                .iter()
                .copied()
                .eq(modulus.iter().map(|c| c.value()))
    }
}

impl<F: FiniteField> SpFieldMatrix<F> {
    /// The caller states in `shared` that all of `rhs` shares a handle.
    pub(super) fn convolution_product(
        &self,
        choice: Routes,
        rhs: &[F],
        width: usize,
        shared: bool,
    ) -> Option<FieldVec<F>> {
        if choice.sparse_forward == SparseForward::Native {
            return None;
        }
        let (codec, permit) = self.convolution_permit()?;
        crate::field::packed_powers::with_coordinates!(codec.resolve(), |codec| self
            .convolve(codec, permit, rhs, width, shared))
    }

    /// Packs the entries where forward products convolve.
    pub(super) fn prepare_convolution(&self) {
        if let Some((codec, permit)) = self.convolution_permit() {
            if let Some(geometry) = Geometry::new(codec.characteristic(), codec.degree()) {
                crate::field::packed_powers::with_coordinates!(codec.resolve(), |codec| {
                    self.convolution_packing(&codec, geometry, permit);
                });
            }
        }
    }

    /// The presentation of a convolution, whose packing the matrix retains.
    fn convolution_permit(&self) -> Option<(impl PresentationCoordinates<F> + '_, TablePermit)> {
        let witness = self.values.first()?;
        let codec = witness.presentation_coordinates()?;
        let eligible = codec.degree() >= 4
            && matches!(
                codec.layout(),
                CoordinateLayout::FixedPrimeQuotient | CoordinateLayout::Extension
            );
        let permit = Resolution::of(witness.resource_policy()).admit(eligible)?;
        Some((codec, permit))
    }

    fn convolution_packing(
        &self,
        codec: &impl PresentationCoordinates<F>,
        geometry: Geometry,
        _permit: TablePermit,
    ) -> Option<&Packing> {
        #[cfg(test)]
        TableKind::Convolution.record_lock(self.products.get().is_none());
        let slot = &self.products.get_or_init(Default::default).convolution;
        #[cfg(test)]
        if matches!(slot.get(), Some(Some(_))) {
            TableKind::Convolution.record(|counts| counts.local += 1);
        }
        #[cfg(test)]
        TableKind::Convolution.record_lock(slot.get().is_none());
        let packing = slot.get_or_init(|| {
            let id = codec.field_id();
            if id.base()?.degree() != 1 {
                return None;
            }
            let packing = Packing::build(
                self,
                geometry,
                &id.modulus()?.coefficients()[..geometry.degree],
                |values| geometry.pack(values, |v, digits| codec.encode(v, digits)),
            )?;
            #[cfg(test)]
            TableKind::Convolution.record(|counts| counts.build += 1);
            Some(packing)
        });
        packing.as_ref()
    }

    fn convolve(
        &self,
        codec: impl PresentationCoordinates<F>,
        permit: TablePermit,
        rhs: &[F],
        width: usize,
        shared: bool,
    ) -> Option<FieldVec<F>> {
        let retained = self.products.get().and_then(|p| p.convolution.get());
        if matches!(retained, Some(None)) {
            return None;
        }
        // An operand holding another field's entry declines here, before the
        // matrix retains a packing that its product cannot use.
        let geometry = Geometry::new(codec.characteristic(), codec.degree())?;
        let fixed = F::zero_hint().is_some();
        let packed_rhs = if fixed || shared {
            if !fixed {
                codec.encode(rhs.first()?, &mut [0; WORD_BITS][..codec.degree()])?;
            }
            geometry.pack(rhs, |v, digits| {
                codec.encode_same_field_unchecked(v, digits);
                Some(())
            })?
        } else {
            geometry.pack(rhs, |v, digits| codec.encode(v, digits))?
        };
        let packing = self.convolution_packing(&codec, geometry, permit)?;
        let decode = |value: &mut F, digits: &[u64]| codec.decode_residues(value, |i| digits[i]);
        Some(self.packed_product(rhs, width, geometry, packing, &packed_rhs, decode))
    }

    pub(in crate::field) fn permuted_convolution<const P: u64, const D: usize>(
        &self,
        rhs: &[F],
        width: usize,
        enter: &[usize; D],
        leave: &[usize; D],
        modulus: &[Fp<P>; D],
    ) -> Option<FieldVec<F>> {
        let geometry = Geometry::new(P, D)?;
        let witness = self.values.first()?;
        Resolution::of(witness.resource_policy()).admit(width != 0)?;
        let codec = witness.presentation_coordinates()?;
        let coordinates = |v: &F| {
            let mut digits = [Fp::new(0); D];
            codec.encode_prime::<P, D>(v, &mut digits)?;
            Some(enter.map(|i| digits[i]))
        };
        let build = || {
            let modulus = modulus.map(Fp::value);
            let packing = Packing::build(self, geometry, &modulus, |v| {
                geometry.pack(v, |x, out| {
                    out.copy_from_slice(&coordinates(x)?.map(Fp::value));
                    Some(())
                })
            })?;
            #[cfg(test)]
            TableKind::TowerConvolution.record(|counts| counts.build += 1);
            Some(FlatPacking {
                enter: enter.as_slice().into(),
                modulus: modulus.into(),
                packing,
            })
        };
        #[cfg(test)]
        TableKind::TowerConvolution.record_lock(self.products.get().is_none());
        let slot = &self.products.get_or_init(Default::default).flat_convolution;
        #[cfg(test)]
        if matches!(slot.get(), Some(Some(flat)) if flat.serves(enter, modulus)) {
            TableKind::TowerConvolution.record(|counts| counts.local += 1);
        }
        #[cfg(test)]
        TableKind::TowerConvolution.record_lock(slot.get().is_none());
        let retained = slot.get_or_init(build).as_ref()?;
        // A tower hook may supply another generator on the next call. This
        // call then packs for itself, so the route is that of a first call.
        let other;
        let packing = if retained.serves(enter, modulus) {
            &retained.packing
        } else {
            other = build()?;
            &other.packing
        };
        // Canonical matrix coefficients preserve the RHS's prime-storage scale
        // through convolution and folding, so reduction gives raw output coordinates.
        let packed_rhs = geometry.pack(rhs, |x, out| {
            out.copy_from_slice(&coordinates(x)?.map(Fp::raw_storage));
            Some(())
        })?;
        let decode = |value: &mut F, digits: &[u64]| {
            codec.decode_prime(
                value,
                &leave.map(|i| Fp::<P>::from_raw_storage(digits[i] % P)),
            );
        };
        Some(self.packed_product(rhs, width, geometry, packing, &packed_rhs, decode))
    }

    fn packed_product(
        &self,
        rhs: &[F],
        width: usize,
        geometry: Geometry,
        packing: &Packing,
        packed_rhs: &[Halves],
        decode: impl Fn(&mut F, &[u64]),
    ) -> FieldVec<F> {
        let row_ptr = &self.row_ptr;
        let columns = &self.col_idx;
        let row = |r: usize| {
            let range = row_ptr[r]..row_ptr[r + 1];
            (&columns[range.clone()], &packing.values[range])
        };
        let row_kernel = |cols: &[usize], values: &[Halves], lane: usize, digits: &mut [u64]| {
            geometry.dot(
                cols,
                values,
                &packed_rhs[lane..],
                width,
                &packing.fold,
                digits,
            );
        };
        let witness = &self.values[0];
        let native = |r: usize, lane: usize| {
            let range = row_ptr[r]..row_ptr[r + 1];
            super::native_row_dot(
                &self.values[range.clone()],
                &columns[range],
                witness,
                F::max_unreduced_additions(),
                |v| v,
                |col| &rhs[col * width + lane],
                super::add_whole_product,
            )
        };
        // Workers exchange only digit slices: field descriptors can be thread-local.
        #[cfg(feature = "parallel")]
        if rayon::current_num_threads() > 1 {
            use rayon::prelude::*;
            let row_digits = width * geometry.degree;
            let mut digits = vec![0; self.rows * row_digits];
            digits
                .par_chunks_mut(row_digits)
                .enumerate()
                .for_each(|(r, out)| {
                    let (cols, values) = row(r);
                    if cols.len() <= geometry.chunk {
                        for (lane, digits) in out.chunks_exact_mut(geometry.degree).enumerate() {
                            row_kernel(cols, values, lane, digits);
                        }
                    }
                });
            let mut result = Vec::with_capacity(self.rows * width);
            for (r, out) in digits.chunks_exact(row_digits).enumerate() {
                if row_ptr[r + 1] - row_ptr[r] > geometry.chunk {
                    result.extend((0..width).map(|lane| native(r, lane)));
                } else {
                    result.extend(out.chunks_exact(geometry.degree).map(|digits| {
                        let mut value = witness.clone();
                        decode(&mut value, digits);
                        value
                    }));
                }
            }
            return result.into();
        }
        let mut scratch = [0; WORD_BITS];
        let digits = &mut scratch[..geometry.degree];
        let mut result = Vec::with_capacity(self.rows * width);
        for r in 0..self.rows {
            let (cols, values) = row(r);
            for lane in 0..width {
                if cols.len() > geometry.chunk {
                    result.push(native(r, lane));
                } else {
                    row_kernel(cols, values, lane, digits);
                    // Decoding a stack temporary here would copy each result with
                    // loads that may straddle a cache line, depending on the frame.
                    result.push(witness.clone());
                    decode(result.last_mut().expect("pushed above"), digits);
                }
            }
        }
        result.into()
    }
}

impl Geometry {
    #[inline(always)]
    fn dot(
        self,
        cols: &[usize],
        values: &[Halves],
        rhs: &[Halves],
        width: usize,
        fold: &Fold<u64>,
        out: &mut [u64],
    ) {
        let mut lo = 0u128;
        let mut mix = 0u128;
        let mut hi = 0u128;
        for (&col, &[a, b]) in cols.iter().zip(values) {
            let [c, d] = rhs[col * width];
            lo += u128::from(a) * u128::from(c);
            mix += u128::from(a + b) * u128::from(c + d);
            hi += u128::from(b) * u128::from(d);
        }
        let mid = mix - lo - hi;
        let shift = self.half * self.bits;
        let mask = u64::MAX >> (WORD_BITS - shift);
        // Splice at half-word-polynomial boundaries. The full convolution
        // coefficients are bounded by the (larger) middle-product bound.
        let blocks = [
            lo as u64 & mask,
            (lo >> shift) as u64 + (mid as u64 & mask),
            (mid >> shift) as u64 + (hi as u64 & mask),
            (hi >> shift) as u64,
        ];
        let mut poly = [0u64; 2 * WORD_BITS];
        for (block, coeffs) in blocks.into_iter().zip(poly.chunks_exact_mut(self.half)) {
            let mut word = block;
            for digit in coeffs {
                *digit = word & self.mask;
                word >>= self.bits;
            }
        }
        match fold {
            // With a linear remainder all high coefficients fold directly into
            // the low half. Digits have at most 32 bits and p−1 fits half a digit.
            Fold::Linear([constant, linear]) => {
                let (low, high) = poly.split_at(self.degree);
                let mut previous = 0;
                for ((digit, &lo), &hi) in out.iter_mut().zip(low).zip(high) {
                    *digit = lo + hi * constant + previous * linear;
                    previous = hi;
                }
            }
            Fold::General(folds) => {
                for j in (0..self.degree - 1).rev() {
                    let carry = poly[j + self.degree] % self.prime;
                    for (digit, minus_coefficient) in poly[j..].iter_mut().zip(folds) {
                        *digit += carry * minus_coefficient;
                    }
                }
                out.copy_from_slice(&poly[..self.degree]);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sparse_digit_bound_and_reused_output() {
        let g = Geometry::new(2, 8).unwrap();
        let per_product = 4 * g.half;
        assert_eq!((per_product * g.chunk).ilog2() as usize + 1, g.bits);
        assert_eq!(per_product * (g.chunk + 1), 1 << g.bits);
        assert!(Geometry::new(65521, 4).is_none());
        assert!(Geometry::new(u64::MAX, 8).is_none());

        // Reuse a dirty destination at the carry boundary, then with a zero
        // RHS and an empty row. All eight coordinates must be overwritten.
        let half = (0..g.half).fold(0, |v, _| (v << g.bits) | 1);
        let values = vec![[half; 2]; g.chunk];
        let cols = vec![0; g.chunk];
        let fold = Fold::General(vec![1, 1, 0, 1, 1, 0, 0, 0]);
        let mut out = [u64::MAX; 8];
        g.dot(&cols, &values, &[[half; 2]], 1, &fold, &mut out);
        // (1+x+...+x^7)^2 modulo x^8+x^4+x^3+x+1, in characteristic 2.
        let mut expected = 0x5555u16;
        for i in (8..=14).rev() {
            if expected & (1 << i) != 0 {
                expected ^= (crate::gf2m::POLY_11B as u16) << (i - 8);
            }
        }
        assert_eq!(
            out.map(|x| x & 1),
            std::array::from_fn(|i| u64::from((expected >> i) & 1))
        );
        g.dot(&cols, &values, &[[0; 2]], 1, &fold, &mut out);
        assert_eq!(out, [0; 8]);
        out.fill(u64::MAX);
        g.dot(&[], &[], &[], 1, &fold, &mut out);
        assert_eq!(out, [0; 8]);
    }
}

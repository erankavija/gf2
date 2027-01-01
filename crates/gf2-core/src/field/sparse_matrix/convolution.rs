//! Carry-free Kronecker substitution of two polynomial halves.

use super::row_split::Plan;
use super::{FieldVec, FiniteField, SpFieldMatrix, SparseProductPacking};
#[cfg(test)]
use crate::field::resources::TableKind;
use crate::field::resources::{Resolution, TablePermit};
use crate::field::{CoordinateLayout, PresentationCoordinates};
use crate::gfp::Fp;
use crate::reference::{Routes, RowStrips, SparseForward};
use std::ops::Range;

pub(super) type Halves = [u64; 2];

#[cfg(test)]
thread_local! {
    /// Strips that packed the stored entries of the last matrix this thread packed.
    pub(crate) static CONVOLUTION_PACK_STRIPS: std::cell::Cell<Option<usize>> =
        const { std::cell::Cell::new(None) };
}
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

/// Widening products per entry, which also bound the work of packing one.
pub(super) const PRODUCTS: usize = 3;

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
    fn pack<F: Sync>(
        self,
        values: &[F],
        strips: RowStrips,
        encode: impl Fn(&F, &mut [u64]) -> Option<()> + Sync,
    ) -> Option<Vec<Halves>> {
        self.pack_planned(strips.plan_cells(values.len(), PRODUCTS), values, encode)
    }

    /// [`pack`](Self::pack) for the stored entries of a matrix, over the
    /// entry ranges of `plan`, whose strip count a test build records.
    #[inline]
    fn pack_entries<F: Sync>(
        self,
        values: &[F],
        plan: Option<Plan>,
        encode: impl Fn(&F, &mut [u64]) -> Option<()> + Sync,
    ) -> Option<Vec<Halves>> {
        #[cfg(test)]
        CONVOLUTION_PACK_STRIPS.set(Some(plan.as_ref().map_or(1, Plan::strip_count)));
        self.pack_planned(plan, values, encode)
    }

    #[inline(always)]
    fn pack_planned<F: Sync>(
        self,
        plan: Option<Plan>,
        values: &[F],
        encode: impl Fn(&F, &mut [u64]) -> Option<()> + Sync,
    ) -> Option<Vec<Halves>> {
        if let Some(plan) = plan {
            return self.pack_strips(plan, values, encode);
        }
        let mut scratch = [0; WORD_BITS];
        let digits = &mut scratch[..self.degree];
        let mut result = Vec::with_capacity(values.len());
        for value in values {
            encode(value, digits)?;
            result.push(self.halves(digits));
        }
        Some(result)
    }

    #[inline(always)]
    fn halves(self, digits: &[u64]) -> Halves {
        let pack_half = |digits: &[u64]| digits.iter().rev().fold(0, |v, d| (v << self.bits) | d);
        let (lo, hi) = digits.split_at(self.half);
        [pack_half(lo), pack_half(hi)]
    }

    /// [`pack`](Self::pack) on the pool. Outlined with its own copy of the
    /// geometry, whose fields stay constants in the loop of the caller.
    #[inline(never)]
    fn pack_strips<F: Sync>(
        self,
        plan: Plan,
        values: &[F],
        encode: impl Fn(&F, &mut [u64]) -> Option<()> + Sync,
    ) -> Option<Vec<Halves>> {
        plan.cells([0; 2], |cells, out| {
            let mut scratch = [0; WORD_BITS];
            let digits = &mut scratch[..self.degree];
            out.iter_mut().zip(&values[cells]).all(|(cell, value)| {
                let encoded = encode(value, digits);
                *cell = self.halves(digits);
                encoded.is_some()
            })
        })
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

#[derive(Clone, Copy)]
enum ConvolutionRows {
    All,
    Mixed,
}

impl ConvolutionRows {
    fn classify(row_ptr: &[usize], chunk: usize) -> Option<Self> {
        let mut fits = false;
        let mut mixed = false;
        for bounds in row_ptr.windows(2) {
            let weight = bounds[1] - bounds[0];
            fits |= (1..=chunk).contains(&weight);
            mixed |= weight > chunk;
            if fits && mixed {
                return Some(Self::Mixed);
            }
        }
        fits.then_some(Self::All)
    }
}

pub(super) struct Packing {
    values: Vec<Halves>,
    // Coefficients of x^degree mod f.
    fold: Fold<u64>,
    rows: ConvolutionRows,
}

impl Packing {
    fn build<F: FiniteField>(
        matrix: &SpFieldMatrix<F>,
        geometry: Geometry,
        rows: ConvolutionRows,
        coefficients: &[u64],
        pack: impl FnOnce(&[F]) -> Option<Vec<Halves>>,
    ) -> Option<Self> {
        let negative = |c| if c == 0 { 0 } else { geometry.prime - c };
        let fold = Fold::from_modulus(coefficients, negative);
        Some(Self {
            values: pack(&matrix.values)?,
            fold,
            rows,
        })
    }

    pub(super) fn report(&self) -> (SparseProductPacking, usize) {
        let route = match self.rows {
            ConvolutionRows::All => SparseProductPacking::Convolution,
            ConvolutionRows::Mixed => SparseProductPacking::MixedConvolution,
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

#[cfg(test)]
impl<F: FiniteField> SpFieldMatrix<F> {
    /// Entries per row up to which rows of the given field convolve.
    pub(crate) fn convolution_chunk(characteristic: u64, degree: usize) -> Option<usize> {
        Geometry::new(characteristic, degree).map(|geometry| geometry.chunk)
    }

    /// The words of the retained packing, direct or in flat coordinates.
    pub(crate) fn convolution_words(&self) -> Option<&[[u64; 2]]> {
        let products = self.products.get()?;
        let direct = products.convolution.get().and_then(Option::as_ref);
        let flat = products.flat_convolution.get().and_then(Option::as_ref);
        Some(&direct.or(flat.map(|flat| &flat.packing))?.values)
    }
}

impl<F: FiniteField> SpFieldMatrix<F> {
    /// The caller states in `shared` that all of `rhs` shares a handle.
    pub(super) fn convolution_product<const POOL: bool>(
        &self,
        choice: Routes,
        rhs: &[F],
        width: usize,
        shared: bool,
        strips: RowStrips,
    ) -> Option<FieldVec<F>> {
        if choice.sparse_forward == SparseForward::Native {
            return None;
        }
        let (codec, permit) = self.convolution_permit()?;
        crate::field::packed_powers::with_coordinates!(codec.resolve(), |codec| self
            .convolve::<POOL>(codec, permit, rhs, width, shared, strips))
    }

    /// Packs the entries where forward products convolve.
    pub(super) fn prepare_convolution(&self) {
        if let Some((codec, permit)) = self.convolution_permit() {
            if let Some(geometry) = Geometry::new(codec.characteristic(), codec.degree()) {
                crate::field::packed_powers::with_coordinates!(codec.resolve(), |codec| {
                    if let Some(rows) = self.convolution_rows(geometry, permit) {
                        self.convolution_packing(&codec, geometry, rows, permit, None);
                    }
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

    fn convolution_rows(&self, geometry: Geometry, permit: TablePermit) -> Option<ConvolutionRows> {
        if let Some(retained) = self.products.get().and_then(|p| p.convolution.get()) {
            return Some(retained.as_ref()?.rows);
        }
        let rows = ConvolutionRows::classify(&self.row_ptr, geometry.chunk);
        if rows.is_none() {
            // Refusal depends only on the matrix. A fitting matrix waits for
            // validation of the right-hand side before retaining its packing.
            self.convolution_slot(permit).get_or_init(|| None);
        }
        rows
    }

    fn convolution_slot(&self, _permit: TablePermit) -> &std::sync::OnceLock<Option<Packing>> {
        #[cfg(test)]
        TableKind::Convolution.record_lock(self.products.get().is_none());
        let slot = &self.products.get_or_init(Default::default).convolution;
        #[cfg(test)]
        if matches!(slot.get(), Some(Some(_))) {
            TableKind::Convolution.record(|counts| counts.local += 1);
        }
        #[cfg(test)]
        TableKind::Convolution.record_lock(slot.get().is_none());
        slot
    }

    /// The row strips of a product by `rhs_len` right entries, or `None` for
    /// the calling thread. A first product packs the stored entries on them.
    #[inline(always)]
    fn convolution_plan(&self, rhs_len: usize, width: usize, strips: RowStrips) -> Option<Plan> {
        let units = PRODUCTS.saturating_mul(width);
        strips
            .plan_rows(&self.row_ptr, units)
            .filter(|p| p.shares_convolution(rhs_len, width))
    }

    /// The retained packing of the stored entries, packed by the first caller
    /// in the row strips of `plan`. Racing callers each allocate 16 bytes per
    /// stored entry. Only the winner retains its buffer.
    fn convolution_packing(
        &self,
        codec: &impl PresentationCoordinates<F>,
        geometry: Geometry,
        rows: ConvolutionRows,
        permit: TablePermit,
        plan: Option<&Plan>,
    ) -> Option<&Packing> {
        let slot = self.convolution_slot(permit);
        if let Some(retained) = slot.get() {
            return retained.as_ref();
        }
        // Finish pool work before publication. A worker awaiting strips
        // can steal another first product of this matrix.
        let packing = (|| {
            let id = codec.field_id();
            if id.base()?.degree() != 1 {
                return None;
            }
            let coefficients = &id.modulus()?.coefficients()[..geometry.degree];
            Packing::build(self, geometry, rows, coefficients, |values| {
                let plan = plan.map(|p| p.entries(&self.row_ptr));
                if F::zero_hint().is_some() {
                    // Caller-trusted: every value of a compile-time carrier
                    // belongs to the presentation of the first.
                    geometry.pack_entries(
                        values,
                        plan,
                        #[inline(always)]
                        |v, digits| {
                            codec.encode_same_field_unchecked(v, digits);
                            Some(())
                        },
                    )
                } else {
                    geometry.pack_entries(values, plan, |v, digits| codec.encode(v, digits))
                }
            })
        })();
        slot.get_or_init(|| {
            #[cfg(test)]
            if packing.is_some() {
                TableKind::Convolution.record(|counts| counts.build += 1);
            }
            packing
        })
        .as_ref()
    }

    fn convolve<const POOL: bool>(
        &self,
        codec: impl PresentationCoordinates<F>,
        permit: TablePermit,
        rhs: &[F],
        width: usize,
        shared: bool,
        strips: RowStrips,
    ) -> Option<FieldVec<F>> {
        let strips = if POOL { strips } else { RowStrips::Serial };
        let geometry = Geometry::new(codec.characteristic(), codec.degree())?;
        let rows = self.convolution_rows(geometry, permit)?;
        let fixed = F::zero_hint().is_some();
        #[cfg(test)]
        TableKind::ConvolutionRhs.record(|counts| counts.build += 1);
        let packed_rhs = if fixed || shared {
            if !fixed {
                codec.encode(rhs.first()?, &mut [0; WORD_BITS][..codec.degree()])?;
            }
            // The converter runs once per right entry, inside each strip.
            geometry.pack(
                rhs,
                strips,
                #[inline(always)]
                |v, digits| {
                    codec.encode_same_field_unchecked(v, digits);
                    Some(())
                },
            )?
        } else {
            geometry.pack(rhs, strips, |v, digits| codec.encode(v, digits))?
        };
        let plan = self.convolution_plan(rhs.len(), width, strips);
        let packing = self.convolution_packing(&codec, geometry, rows, permit, plan.as_ref())?;
        let write = |cell: &mut F, digits: &[u64]| codec.decode_residues(cell, |i| digits[i]);
        let derive = || Geometry::new(codec.characteristic(), codec.degree());
        Some(self.packed_product((rhs, &packed_rhs), width, derive, packing, plan, write))
    }

    pub(in crate::field) fn permuted_convolution<const P: u64, const D: usize>(
        &self,
        rhs: &[F],
        width: usize,
        (enter, leave): (&[usize; D], &[usize; D]),
        modulus: &[Fp<P>; D],
        strips: RowStrips,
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
        let build = |plan: Option<&Plan>| {
            let modulus = modulus.map(Fp::value);
            let rows = ConvolutionRows::classify(&self.row_ptr, geometry.chunk)?;
            let packing = Packing::build(self, geometry, rows, &modulus, |v| {
                let plan = plan.map(|p| p.entries(&self.row_ptr));
                geometry.pack_entries(v, plan, |x, out| {
                    out.copy_from_slice(&coordinates(x)?.map(Fp::value));
                    Some(())
                })
            })?;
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
        // A retained refusal needs no plan.
        if matches!(slot.get(), Some(None)) {
            return None;
        }
        let plan = self.convolution_plan(rhs.len(), width, strips);
        // Finish pool work before publication, as `convolution_packing` does.
        let retained = match slot.get() {
            Some(retained) => retained,
            None => {
                let built = build(plan.as_ref());
                slot.get_or_init(|| {
                    #[cfg(test)]
                    if built.is_some() {
                        TableKind::TowerConvolution.record(|counts| counts.build += 1);
                    }
                    built
                })
            }
        }
        .as_ref()?;
        // A tower hook may supply another generator on the next call. This
        // call then packs for itself, so the route is that of a first call.
        let other;
        let packing = if retained.serves(enter, modulus) {
            &retained.packing
        } else {
            other = build(plan.as_ref())?;
            #[cfg(test)]
            TableKind::TowerConvolution.record(|counts| counts.build += 1);
            &other.packing
        };
        // Canonical matrix coefficients preserve the RHS's prime-storage scale
        // through convolution and folding, so reduction gives raw output coordinates.
        #[cfg(test)]
        TableKind::ConvolutionRhs.record(|counts| counts.build += 1);
        let packed_rhs = geometry.pack(rhs, strips, |x, out| {
            out.copy_from_slice(&coordinates(x)?.map(Fp::raw_storage));
            Some(())
        })?;
        let write = |cell: &mut F, digits: &[u64]| {
            codec.decode_prime(
                cell,
                &leave.map(|i| Fp::<P>::from_raw_storage(digits[i] % P)),
            );
        };
        let derive = || Geometry::new(P, D);
        Some(self.packed_product((rhs, &packed_rhs), width, derive, packing, plan, write))
    }

    fn packed_product(
        &self,
        operand: (&[F], &[Halves]),
        width: usize,
        derive: impl Fn() -> Option<Geometry> + Sync,
        packing: &Packing,
        plan: Option<Plan>,
        write: impl Fn(&mut F, &[u64]) + Sync,
    ) -> FieldVec<F> {
        let zero = self.values[0].zero_like();
        let kernel = |rows: Range<usize>, out: &mut [F]| {
            self.packed_rows(operand, width, &derive, packing, &write, rows, out);
        };
        if let Some(plan) = plan {
            return plan.rows(width, &zero, kernel).into();
        }
        let mut out = vec![zero; self.rows * width];
        kernel(0..self.rows, &mut out);
        out.into()
    }

    /// Writes `rows` into `out`, for the serial route and for each strip. It
    /// calls `derive` for its own geometry: over a compile-time field that makes
    /// the degree a constant of the loops, which a value from the caller is not.
    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    fn packed_rows(
        &self,
        (rhs, packed_rhs): (&[F], &[Halves]),
        width: usize,
        derive: &impl Fn() -> Option<Geometry>,
        packing: &Packing,
        write: &impl Fn(&mut F, &[u64]),
        rows: Range<usize>,
        out: &mut [F],
    ) {
        let geometry = derive().expect("both operands are packed");
        let mut scratch = [0; WORD_BITS];
        let digits = &mut scratch[..geometry.degree];
        for (r, cells) in rows.zip(out.chunks_exact_mut(width)) {
            let range = self.row_ptr[r]..self.row_ptr[r + 1];
            let (cols, values) = (&self.col_idx[range.clone()], &packing.values[range.clone()]);
            for (lane, cell) in cells.iter_mut().enumerate() {
                if cols.len() > geometry.chunk {
                    *cell = super::native_row_dot(
                        &self.values[range.clone()],
                        cols,
                        &self.values[0],
                        F::max_unreduced_additions(),
                        |v| v,
                        |col| &rhs[col * width + lane],
                        super::add_whole_product,
                    );
                } else {
                    geometry.dot(
                        cols,
                        values,
                        &packed_rhs[lane..],
                        width,
                        &packing.fold,
                        digits,
                    );
                    write(cell, digits);
                }
            }
        }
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

    use crate::field::matrix::FieldMatrix;
    use crate::field::resources::take_table_observations;
    use crate::field::sparse_matrix::SPARSE_CARRIER;
    use crate::field::{ConstField, FlatPresentation, FlatShape};
    use crate::gfpn::{ConstQuotient, ConstQuotientConfig, CubicExt, ExtConfig, QuadraticExt};
    use crate::reference::{Routes, TowerPresentation};

    // z^2 = y and y^3 = 3 over the 31-element field give z^6 = 3.
    struct Cubic;
    impl ExtConfig for Cubic {
        type BaseField = Fp<31>;
        const NON_RESIDUE: Fp<31> = Fp::new(3);
    }
    struct Tower;
    impl ExtConfig for Tower {
        type BaseField = CubicExt<Cubic>;
        const NON_RESIDUE: Self::BaseField = CubicExt::new(Fp::new(0), Fp::new(1), Fp::new(0));
        fn quadratic_flat(
            shape: FlatShape,
        ) -> Option<FlatPresentation<QuadraticExt<Self>, impl FiniteField>> {
            let generator = QuadraticExt::new(CubicExt::zero(), CubicExt::one());
            ConstQuotient::<6, Flat>::for_tower(shape, generator)
        }
    }
    struct Flat;
    impl ConstQuotientConfig<6> for Flat {
        type BaseField = Fp<31>;
        const MODULUS: [Fp<31>; 6] = {
            let mut modulus = [Fp::new(0); 6];
            modulus[0] = Fp::new(28);
            modulus
        };
    }

    /// Right-hand sides packed by each of two products by one matrix whose
    /// rows have the given weights, times a vector and times two columns.
    fn packed_right_sides<F: ConstField>(generator: F, weights: &[usize]) -> [[usize; 2]; 2] {
        const COLS: usize = 200;
        let mut power = F::one();
        let mut next = || {
            power = power * (generator + F::one());
            power
        };
        let mut entries = Vec::new();
        for (row, &weight) in weights.iter().enumerate() {
            entries.extend((0..weight).map(|col| (row, col, next())));
        }
        let routes = Routes::AUTOMATIC.with_tower(TowerPresentation::Flat);
        [1, 2].map(|width| {
            let a = SpFieldMatrix::from_coo(weights.len(), COLS, entries.clone());
            let b: Vec<F> = (0..COLS * width).map(|_| next()).collect();
            let mut expected = vec![F::zero(); weights.len() * width];
            for (row, col, value) in &entries {
                for lane in 0..width {
                    expected[row * width + lane] += *value * b[col * width + lane];
                }
            }
            [(); 2].map(|()| {
                take_table_observations();
                SPARSE_CARRIER.take();
                let product = if width == 1 {
                    a.matvec_dispatch(routes, &b.clone().into())
                } else {
                    let b = FieldMatrix::from_row_major(COLS, width, b.clone().into());
                    let product = a.matmat_dispatch(routes, &b);
                    product.as_data_slice().to_vec().into()
                };
                assert_eq!(product.as_slice(), expected);
                let flat = std::any::type_name::<ConstQuotient<6, Flat>>();
                assert_eq!(SPARSE_CARRIER.take(), Some(flat));
                take_table_observations()[TableKind::ConvolutionRhs].build
            })
        })
    }

    #[test]
    fn rows_that_all_exceed_the_convolution_pack_no_right_hand_side() {
        let chunk = Geometry::new(31, 6).unwrap().chunk;
        assert_eq!(chunk, 194);
        let flat = ConstQuotient::<6, Flat>::indeterminate();
        let tower = QuadraticExt::<Tower>::new(CubicExt::zero(), CubicExt::one());
        for long in [vec![0, 0], vec![chunk + 1], vec![chunk + 1, 0, chunk + 6]] {
            assert_eq!(packed_right_sides(flat, &long), [[0; 2]; 2], "{long:?}");
            assert_eq!(packed_right_sides(tower, &long), [[0; 2]; 2], "{long:?}");
        }
        // One row that fits brings the convolution back in every product.
        for mixed in [
            vec![chunk],
            vec![chunk + 1, 0, chunk],
            vec![0, 1, chunk + 1],
        ] {
            assert_eq!(packed_right_sides(flat, &mixed), [[1; 2]; 2], "{mixed:?}");
            assert_eq!(packed_right_sides(tower, &mixed), [[1; 2]; 2], "{mixed:?}");
        }
    }

    #[test]
    fn a_refused_convolution_is_retained() {
        let one = ConstQuotient::<6, Flat>::one();
        let row = |weight| SpFieldMatrix::from_coo(1, 200, (0..weight).map(|c| (0, c, one)));
        let refused = |a: &SpFieldMatrix<_>| {
            let slot = a.products.get().and_then(|p| p.convolution.get());
            slot.map(Option::is_none)
        };
        let x = FieldVec::from(vec![one; 200]);
        for (weight, expected) in [(194, false), (195, true)] {
            let a = row(weight);
            assert_eq!(refused(&a), None);
            a.matvec(&x);
            assert_eq!(refused(&a), Some(expected), "{weight}");
        }
    }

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

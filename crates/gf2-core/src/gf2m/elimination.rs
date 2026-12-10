//! Byte-packed Schur products over GF(2^8) and elimination leaves over GF(2^4) and GF(2^8).

use super::byte_table::{
    classical_capability, gemm_bytes, GemmShape, Gf256GemmBlocking, Gf256SplitTables,
};
use super::newton_john::{PackedResidue, TypeWitness};
use super::wide_config::scalar_dispatch;
use crate::field::matrix::{gemm_axpy_route, GemmAxpyRoute, MatView, MatViewMut};
use crate::field::FiniteField;

/// Byte conversion is valid after the carrier admits its degree and width.
pub(super) trait ByteCarrier: PackedResidue {
    #[inline(always)]
    fn quartic_reduction(_: Self::Witness<'_>) -> Option<u8> {
        None
    }
    fn eligible(w: Self::Witness<'_>) -> bool;
    fn tables(w: Self::Witness<'_>) -> &'static Gf256SplitTables;
    fn byte(&self) -> u8;
    fn element(w: Self::Witness<'_>, byte: u8) -> Self;

    /// Stores, or with `ADD` accumulates, the element numbered `byte`.
    #[inline]
    fn set_byte<const ADD: bool>(&mut self, w: Self::Witness<'_>, byte: u8) {
        let element = Self::element(w, byte);
        if ADD {
            *self += element;
        } else {
            *self = element;
        }
    }
}

impl<const N: usize, Cfg: super::Gf2mWideConfig<N>> ByteCarrier for super::Gf2mWide<N, Cfg> {
    #[inline(always)]
    fn quartic_reduction(_: TypeWitness<Self>) -> Option<u8> {
        const {
            if N == 1 && Cfg::M == 4 && !scalar_dispatch::<N, Cfg>() {
                Some(Cfg::MODULUS[0] as u8)
            } else {
                None
            }
        }
    }
    #[inline(always)]
    fn eligible(_: TypeWitness<Self>) -> bool {
        const { N == 1 && Cfg::M == 8 && !scalar_dispatch::<N, Cfg>() }
    }
    fn tables(_: TypeWitness<Self>) -> &'static Gf256SplitTables {
        super::byte_table::split_tables(Cfg::MODULUS[0] as u8)
    }
    fn byte(&self) -> u8 {
        self.words()[0] as u8
    }
    fn element(_: TypeWitness<Self>, byte: u8) -> Self {
        Self::from_u64(u64::from(byte))
    }
}

impl<Cfg: super::Gf2mWideConfig<1>> ByteCarrier for super::Gf2mByte<Cfg> {
    #[inline(always)]
    fn quartic_reduction(_: TypeWitness<Self>) -> Option<u8> {
        const {
            if Cfg::M == 4 && !scalar_dispatch::<1, Cfg>() {
                Some(Cfg::MODULUS[0] as u8)
            } else {
                None
            }
        }
    }
    #[inline(always)]
    fn eligible(_: TypeWitness<Self>) -> bool {
        const { Cfg::M == 8 && !scalar_dispatch::<1, Cfg>() }
    }
    fn tables(_: TypeWitness<Self>) -> &'static Gf256SplitTables {
        Self::tables()
    }
    fn byte(&self) -> u8 {
        self.value()
    }
    fn element(_: TypeWitness<Self>, byte: u8) -> Self {
        Self::new(byte)
    }
}

pub(super) fn panel_lane<F: ByteCarrier>(w: F::Witness<'_>) -> Option<crate::field::PlePanelLane> {
    ((F::eligible(w) || F::quartic_reduction(w).is_some()) && classical_capability(true).classical)
        .then_some(crate::field::PlePanelLane::Byte)
}

/// Buffers the binary-extension Schur, triangular-leaf and panel-base hooks
/// keep in a caller's elimination workspace.
pub(super) struct Scratch<F> {
    bytes: [Vec<u8>; 3],
    panel: Vec<u8>,
    elements: Vec<F>,
    pub(super) wide: super::newton_john::Workspace,
}

impl<F> Default for Scratch<F> {
    fn default() -> Self {
        Self {
            bytes: Default::default(),
            panel: Vec::new(),
            elements: Vec::new(),
            wide: Default::default(),
        }
    }
}

impl<F: FiniteField> crate::field::panel_gemm::RetainedWorkspace for Scratch<F> {
    fn idle_buffer_bytes(&mut self) -> usize {
        self.bytes.iter().map(Vec::capacity).sum::<usize>()
            + self.panel.capacity()
            + self.elements.capacity() * size_of::<F>()
            + self.wide.capacity_bytes()
    }
}

/// Runs `f` on the scratch lent by the caller, or on fresh buffers.
pub(super) fn with_scratch<F: FiniteField, R>(
    lent: Option<&mut crate::field::panel_gemm::WorkspacePart>,
    f: impl FnOnce(&mut Scratch<F>) -> R,
) -> R {
    match lent {
        Some(part) => f(part.get()),
        None => f(&mut Scratch::default()),
    }
}

/// Appends the bytes of `view` in row-major order.
fn pack<F: ByteCarrier>(view: &MatView<'_, F>, packed: &mut Vec<u8>) {
    packed.reserve(view.rows() * view.cols());
    for i in 0..view.rows() {
        packed.extend(view.row_slice(i).iter().map(F::byte));
    }
}

pub(super) fn schur<F: ByteCarrier>(
    w: F::Witness<'_>,
    a: &MatView<'_, F>,
    b: &MatView<'_, F>,
    out: &mut MatViewMut<'_, F>,
    scratch: &mut Scratch<F>,
) -> bool {
    let (m, k, n) = (a.rows(), a.cols(), b.cols());
    if !F::eligible(w)
        || panel_lane::<F>(w).is_none()
        || gemm_axpy_route(m, k, n) != GemmAxpyRoute::WholeGemm
    {
        return false;
    }
    assert_eq!(b.rows(), k);
    assert_eq!((out.rows(), out.cols()), (m, n));
    // Local vectors keep their lengths in registers across the pushes.
    let [mut left, mut right, mut product] = std::mem::take(&mut scratch.bytes);
    left.clear();
    pack(a, &mut left);
    // An aligned right operand spares `gemm_bytes` its aligning copy.
    let strip = crate::gf256_region(false).gemm_strip;
    right.clear();
    right.reserve(k * n + strip - 1);
    let offset = right.as_ptr().align_offset(strip);
    right.resize(offset, 0);
    pack(b, &mut right);
    // `gemm_bytes` zeroes the product itself.
    product.resize(m * n, 0);
    gemm_bytes(
        F::tables(w),
        &GemmShape { m, k, n },
        Gf256GemmBlocking::structural(),
        &left,
        &right[offset..],
        &mut product,
        false,
    );
    for i in 0..m {
        for (dst, &p) in out
            .row_slice_mut(i)
            .iter_mut()
            .zip(&product[i * n..(i + 1) * n])
        {
            dst.set_byte::<true>(w, p);
        }
    }
    scratch.bytes = [left, right, product];
    true
}

pub(super) fn ple_panel<F: ByteCarrier>(
    w: F::Witness<'_>,
    matrix: &mut [F],
    stride: usize,
    cols: std::ops::Range<usize>,
    perm: &mut [usize],
    pivot_cols: &mut Vec<usize>,
    scratch: &mut Scratch<F>,
) -> usize {
    let (m, width) = (perm.len(), cols.len());
    if m == 0 || width == 0 {
        return 0;
    }
    let region = crate::gf256_region(false);
    let strip = region.gemm_strip;
    // A tall panel updates all remaining rows with one region operation per column.
    // Offset adjacent packed columns when their starts repeat an even cache-line stride.
    let pitch = if F::quartic_reduction(w).is_some()
        && m.is_multiple_of(crate::tuning::host_caches().line.max(1).saturating_mul(2))
    {
        m + strip
    } else {
        m
    };
    // Half a strip past alignment fixes the region kernels' trip counts wherever
    // the allocator places the buffer.
    let mut storage = std::mem::take(&mut scratch.panel);
    storage.clear();
    storage.resize(width * pitch + strip, 0);
    let skip = (storage.as_ptr().align_offset(strip) + strip / 2) % strip;
    let panel = &mut storage[skip..skip + width * pitch];
    for (i, row) in matrix.chunks_exact(stride).take(m).enumerate() {
        for (column, v) in panel.chunks_exact_mut(pitch).zip(&row[cols.clone()]) {
            column[i] = v.byte();
        }
    }
    let small;
    let tables: &[_] = if let Some(reduction) = F::quartic_reduction(w) {
        small = super::byte_table::build::<16>(reduction);
        &small
    } else {
        F::tables(w)
    };
    let mut rank = 0;
    for col in 0..width {
        let start = col * pitch + rank;
        let Some(offset) = panel[start..col * pitch + m].iter().position(|&v| v != 0) else {
            continue;
        };
        if offset != 0 {
            let p = rank + offset;
            for column in panel.chunks_exact_mut(pitch) {
                column.swap(rank, p);
            }
            let (top, bottom) = matrix.split_at_mut(p * stride);
            top[rank * stride..(rank + 1) * stride].swap_with_slice(&mut bottom[..stride]);
            perm.swap(rank, p);
        }
        let (left, right) = panel.split_at_mut((col + 1) * pitch);
        let inv = F::element(w, left[start])
            .inv()
            .expect("nonzero pivot")
            .byte();
        let factors = &mut left[start + 1..col * pitch + m];
        (region.scale)(&tables[usize::from(inv)], factors);
        for column in right.chunks_exact_mut(pitch) {
            let coeff = column[rank];
            if coeff != 0 {
                (region.mul_add)(
                    &tables[usize::from(coeff)],
                    factors,
                    &mut column[rank + 1..m],
                );
            }
        }
        pivot_cols.push(cols.start + col);
        rank += 1;
        if rank == m {
            break;
        }
    }
    for (i, row) in matrix.chunks_exact_mut(stride).take(m).enumerate() {
        for (dst, column) in row[cols.clone()].iter_mut().zip(panel.chunks_exact(pitch)) {
            dst.set_byte::<false>(w, column[i]);
        }
    }
    scratch.panel = storage;
    rank
}

/// Solves an admitted triangular leaf with one pack of its right-hand sides.
/// The polynomial-basis codec supplies the same byte numbering as the panels.
pub(super) fn triangular<F: FiniteField, const UPPER: bool>(
    a: &MatView<'_, F>,
    b: &mut MatViewMut<'_, F>,
    scratch: &mut Scratch<F>,
    diagonal: crate::field::matrix::UnitDiag,
) -> Option<()> {
    use crate::field::{CoordinateLayout, PlePanelLane, PresentationCoordinates};

    let (m, n) = (a.rows(), b.cols());
    let degree = F::cardinality_log2_hint()? as usize;
    if !matches!(degree, 4 | 8)
        || F::simd_ple_panel_lane(None) != Some(PlePanelLane::Byte)
        || m == 0
        || n == 0
        || gemm_axpy_route(m, m, n) != GemmAxpyRoute::WholeGemm
    {
        return None;
    }
    let codec = a.row_slice(0)[0].presentation_coordinates()?;
    if codec.layout() != CoordinateLayout::Binary
        || codec.degree() != degree
        || codec.characteristic() != 2
    {
        return None;
    }
    // Decode each field element once for scattering the solved rows.
    let order = 1usize << degree;
    // Local vectors keep their lengths in registers. The admitted carriers'
    // codecs accept every element, so no `?` below drops them.
    let mut elements = std::mem::take(&mut scratch.elements);
    let mut rhs = std::mem::take(&mut scratch.bytes[0]);
    // The carriers have type-fixed moduli, so a filled table stays valid.
    // Every byte indexes it, so the scatter needs no bounds check.
    if elements.len() != 256 {
        elements.clear();
        elements.extend((0..256).map(|v| {
            let digits: [u64; 8] = std::array::from_fn(|bit| ((v >> bit) & 1) as u64);
            let mut element = a.row_slice(0)[0].zero_like();
            if v < order {
                codec.decode(&mut element, &digits[..degree]);
            }
            element
        }));
    }
    let table: &[F; 256] = elements[..].try_into().expect("a 256-entry table");
    // The highest basis monomial times x is the modulus tail.
    let reduction = codec.encode_u16_unchecked(&(table[order / 2].clone() * &table[2]))?;
    let small;
    let tables: &[_] = if degree == 4 {
        small = super::byte_table::build::<16>(reduction as u8);
        &small
    } else {
        super::byte_table::split_tables(reduction as u8)
    };
    let region = crate::gf256_region(false);
    rhs.clear();
    rhs.reserve(m * n);
    for i in 0..m {
        for v in b.as_view().row_slice(i) {
            rhs.push(codec.encode_u16_unchecked(v)? as u8);
        }
    }
    for step in 0..m {
        let i = if UPPER { m - 1 - step } else { step };
        let (before, tail) = rhs.split_at_mut(i * n);
        let (pivot, after) = tail.split_at_mut(n);
        let diag = &a.row_slice(i)[i];
        if diagonal == crate::field::matrix::UnitDiag::Stored && !diag.is_one() {
            let inv = diag.inv().unwrap_or_else(|| {
                let op = if UPPER { "trsm_upper" } else { "trsm_lower" };
                panic!("{op}: zero pivot at A[{i}, {i}] = 0 — matrix is singular");
            });
            (region.scale)(
                &tables[usize::from(codec.encode_u16_unchecked(&inv)?)],
                pivot,
            );
        }
        let (start, remaining) = if UPPER { (0, before) } else { (i + 1, after) };
        for (k, row) in remaining.chunks_exact_mut(n).enumerate() {
            let coeff = codec.encode_u16_unchecked(&a.row_slice(start + k)[i])?;
            if coeff != 0 {
                (region.mul_add)(&tables[usize::from(coeff)], pivot, row);
            }
        }
    }
    for (i, row) in rhs.chunks_exact(n).enumerate() {
        for (dst, &v) in b.row_slice_mut(i).iter_mut().zip(row) {
            dst.clone_from(&table[usize::from(v)]);
        }
    }
    scratch.elements = elements;
    scratch.bytes[0] = rhs;
    Some(())
}

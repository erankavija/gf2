//! Byte-packed Schur products over GF(2^8) and elimination leaves over GF(2^4) and GF(2^8).

use super::byte_table::{
    classical_capability, gemm_bytes, GemmShape, Gf256GemmBlocking, Gf256SplitTables,
};
use super::wide_config::scalar_dispatch;
use crate::field::matrix::{gemm_axpy_route, GemmAxpyRoute, MatView, MatViewMut};
use crate::field::FiniteField;

/// Byte conversion is valid after the carrier admits its degree and width.
pub(super) trait ByteCarrier: FiniteField {
    const QUARTIC_REDUCTION: Option<u8> = None;
    const ELIGIBLE: bool;
    fn tables() -> &'static Gf256SplitTables;
    fn byte(&self) -> u8;
    fn element(byte: u8) -> Self;
}

impl<const N: usize, Cfg: super::Gf2mWideConfig<N>> ByteCarrier for super::Gf2mWide<N, Cfg> {
    const QUARTIC_REDUCTION: Option<u8> = if N == 1 && Cfg::M == 4 && !scalar_dispatch::<N, Cfg>() {
        Some(Cfg::MODULUS[0] as u8)
    } else {
        None
    };
    const ELIGIBLE: bool = N == 1 && Cfg::M == 8 && !scalar_dispatch::<N, Cfg>();
    fn tables() -> &'static Gf256SplitTables {
        super::byte_table::split_tables(Cfg::MODULUS[0] as u8)
    }
    fn byte(&self) -> u8 {
        self.words()[0] as u8
    }
    fn element(byte: u8) -> Self {
        Self::from_u64(u64::from(byte))
    }
}

impl<Cfg: super::Gf2mWideConfig<1>> ByteCarrier for super::Gf256<Cfg> {
    const ELIGIBLE: bool = !scalar_dispatch::<1, Cfg>();
    fn tables() -> &'static Gf256SplitTables {
        Self::tables()
    }
    fn byte(&self) -> u8 {
        self.value()
    }
    fn element(byte: u8) -> Self {
        Self::new(byte)
    }
}

pub(super) fn panel_lane<F: ByteCarrier>() -> Option<crate::field::PlePanelLane> {
    ((F::ELIGIBLE || F::QUARTIC_REDUCTION.is_some()) && classical_capability(true).classical)
        .then_some(crate::field::PlePanelLane::Byte)
}

fn pack<F: ByteCarrier>(view: &MatView<'_, F>) -> Vec<u8> {
    let mut packed = Vec::with_capacity(view.rows() * view.cols());
    for i in 0..view.rows() {
        packed.extend(view.row_slice(i).iter().map(F::byte));
    }
    packed
}

pub(super) fn schur<F: ByteCarrier>(
    a: &MatView<'_, F>,
    b: &MatView<'_, F>,
    out: &mut MatViewMut<'_, F>,
) -> bool {
    let (m, k, n) = (a.rows(), a.cols(), b.cols());
    if !F::ELIGIBLE
        || panel_lane::<F>().is_none()
        || gemm_axpy_route(m, k, n) != GemmAxpyRoute::WholeGemm
    {
        return false;
    }
    assert_eq!(b.rows(), k);
    assert_eq!((out.rows(), out.cols()), (m, n));
    let left = pack(a);
    let right = pack(b);
    let mut product = vec![0; m * n];
    gemm_bytes(
        F::tables(),
        &GemmShape { m, k, n },
        Gf256GemmBlocking::structural(),
        &left,
        &right,
        &mut product,
        false,
    );
    for i in 0..m {
        for (dst, &p) in out
            .row_slice_mut(i)
            .iter_mut()
            .zip(&product[i * n..(i + 1) * n])
        {
            *dst += F::element(p);
        }
    }
    true
}

pub(super) fn ple_panel<F: ByteCarrier>(
    matrix: &mut [F],
    stride: usize,
    cols: std::ops::Range<usize>,
    perm: &mut [usize],
    pivot_cols: &mut Vec<usize>,
) -> usize {
    let (m, width) = (perm.len(), cols.len());
    if m == 0 || width == 0 {
        return 0;
    }
    // A tall panel updates all remaining rows with one region operation per column.
    let region = crate::gf256_region(false);
    // Offset adjacent packed columns when their starts repeat an even cache-line stride.
    let pitch = if F::QUARTIC_REDUCTION.is_some()
        && m.is_multiple_of(crate::tuning::host_caches().line.max(1).saturating_mul(2))
    {
        m + region.gemm_strip
    } else {
        m
    };
    let mut panel = vec![0; width * pitch];
    for (i, row) in matrix.chunks_exact(stride).take(m).enumerate() {
        for (column, v) in panel.chunks_exact_mut(pitch).zip(&row[cols.clone()]) {
            column[i] = v.byte();
        }
    }
    let small;
    let tables: &[_] = if let Some(reduction) = F::QUARTIC_REDUCTION {
        small = super::byte_table::build::<16>(reduction);
        &small
    } else {
        F::tables()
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
        let inv = F::element(left[start]).inv().expect("nonzero pivot").byte();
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
            *dst = F::element(column[i]);
        }
    }
    rank
}

/// Solves an admitted triangular leaf with one pack of its right-hand sides.
/// The polynomial-basis codec supplies the same byte numbering as the panels.
pub(crate) fn triangular<F: FiniteField, const UPPER: bool>(
    a: &MatView<'_, F>,
    b: &mut MatViewMut<'_, F>,
) -> Option<()> {
    use crate::field::{CoordinateLayout, PlePanelLane, PresentationCoordinates};

    let (m, n) = (a.rows(), b.cols());
    let degree = F::cardinality_log2_hint()? as usize;
    if !matches!(degree, 4 | 8)
        || F::simd_ple_panel_lane() != Some(PlePanelLane::Byte)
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
    let elements: Vec<F> = (0..order)
        .map(|v| {
            let digits: [u64; 8] = std::array::from_fn(|bit| ((v >> bit) & 1) as u64);
            let mut element = a.row_slice(0)[0].zero_like();
            codec.decode(&mut element, &digits[..degree]);
            element
        })
        .collect();
    // The highest basis monomial times x is the modulus tail.
    let reduction = codec.encode_u16_unchecked(&(elements[order / 2].clone() * &elements[2]))?;
    let small;
    let tables: &[_] = if degree == 4 {
        small = super::byte_table::build::<16>(reduction as u8);
        &small
    } else {
        super::byte_table::split_tables(reduction as u8)
    };
    let region = crate::gf256_region(false);
    let mut rhs = Vec::with_capacity(m * n);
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
        if !diag.is_one() {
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
            dst.clone_from(&elements[usize::from(v)]);
        }
    }
    Some(())
}

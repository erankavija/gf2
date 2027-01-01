//! Byte-packed Schur products, triangular solves and triangular products over
//! GF(2^8), and elimination leaves over GF(2^4) and GF(2^8).

use super::byte_table::{
    classical_capability, gemm_bytes_aligning, gemm_packed, GemmPlan, GemmShape, Gf256GemmBlocking,
    Gf256SplitTables,
};
use super::newton_john::{PackedResidue, TypeWitness};
use crate::field::matrix::{gemm_axpy_route, GemmAxpyRoute, MatView, MatViewMut, UnitDiag};
use crate::field::resources::Resolution;
use crate::field::triangular::{TriangularBlocks, TriangularOp};
use crate::field::FiniteField;
use crate::reference::{FusedAdmission, Gf256Product, Routes};
use gf2_kernels_simd::gf256_region::{Gf256RegionFns, SplitTable};

/// Byte conversion is valid after the carrier admits its degree and width.
/// A runtime carrier's hooks check its witness before entering this module.
pub(super) trait ByteCarrier: PackedResidue {
    const QUARTIC_REDUCTION: Option<u8> = None;
    const ELIGIBLE: bool;
    fn tables(w: Self::Witness<'_>) -> &'static Gf256SplitTables;
    fn byte(&self) -> u8;
    fn element(w: Self::Witness<'_>, byte: u8) -> Self;

    /// Whether `self` belongs to the field `w` identifies. A carrier whose
    /// type fixes the field has no other.
    #[inline]
    fn in_field(&self, _w: Self::Witness<'_>) -> bool {
        true
    }

    /// [`in_field`](Self::in_field) of every entry of `row`.
    #[inline]
    fn row_in_field(w: Self::Witness<'_>, row: &[Self]) -> bool {
        row.iter().all(|v| v.in_field(w))
    }

    fn append_row(w: Self::Witness<'_>, row: &[Self], packed: &mut Vec<u8>) -> bool {
        let mut in_field = true;
        packed.extend(row.iter().map(|v| {
            in_field &= v.in_field(w);
            v.byte()
        }));
        in_field
    }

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

impl<const N: usize, Cfg: super::Gf2mWideConfig<N>, R: crate::field::resources::ResourceMarker>
    ByteCarrier for super::Gf2mWide<N, Cfg, R>
{
    const QUARTIC_REDUCTION: Option<u8> = if Self::BYTE_TABLES && Cfg::M == 4 {
        Some(Cfg::MODULUS[0] as u8)
    } else {
        None
    };
    const ELIGIBLE: bool = Self::BYTE_TABLES && Cfg::M == 8;
    fn tables(_: TypeWitness<Self>) -> &'static Gf256SplitTables {
        Self::BYTE_PERMIT
            .expect("admitted byte carrier")
            .byte_products(8, Cfg::MODULUS[0] as u8)
    }
    fn byte(&self) -> u8 {
        self.words()[0] as u8
    }
    fn element(_: TypeWitness<Self>, byte: u8) -> Self {
        Self::from_u64(u64::from(byte))
    }
}

impl<Cfg: super::Gf2mWideConfig<1>, R: crate::field::resources::ResourceMarker> ByteCarrier
    for super::Gf2mByte<Cfg, R>
{
    const QUARTIC_REDUCTION: Option<u8> = if Cfg::M == 4 && Self::BYTE_PERMIT.is_some() {
        Some(Cfg::MODULUS[0] as u8)
    } else {
        None
    };
    const ELIGIBLE: bool = Cfg::M == 8 && Self::BYTE_PERMIT.is_some();
    fn tables(_: TypeWitness<Self>) -> &'static Gf256SplitTables {
        Self::tables().expect("admitted byte carrier")
    }
    fn byte(&self) -> u8 {
        self.value()
    }
    fn element(_: TypeWitness<Self>, byte: u8) -> Self {
        Self::new(byte)
    }
    fn append_row(_: TypeWitness<Self>, row: &[Self], packed: &mut Vec<u8>) -> bool {
        packed.extend_from_slice(Self::as_byte_slice(row));
        true
    }
}

pub(super) fn panel_lane<F: ByteCarrier>(
    product: Gf256Product,
) -> Option<crate::field::PlePanelLane> {
    ((F::ELIGIBLE || F::QUARTIC_REDUCTION.is_some())
        && classical_capability(product, true).classical)
        .then_some(crate::field::PlePanelLane::Byte)
}

/// Buffers the binary-extension Schur, triangular and panel-base hooks
/// keep in a caller's elimination workspace.
pub(super) struct Scratch<F> {
    pub(super) bytes: [Vec<u8>; 3],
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

/// Payload bytes in this thread's idle byte decoding table for `F`.
#[cfg(all(test, feature = "parallel"))]
pub(crate) fn retained_byte_decode_bytes<F: FiniteField>() -> usize {
    crate::field::panel_gemm::inspect_idle::<Scratch<F>, _>(|scratch| {
        scratch.elements.capacity() * size_of::<F>()
    })
    .unwrap_or(0)
}

/// Runs `f` on the scratch lent by the caller, or on fresh buffers.
/// Passing `witness` as an argument keeps a const carrier's zero-sized
/// witness out of the closure's captures.
pub(super) fn with_scratch<F: FiniteField, W, R>(
    lent: Option<&mut crate::field::panel_gemm::WorkspacePart>,
    witness: W,
    f: impl FnOnce(W, &mut Scratch<F>) -> R,
) -> R {
    match lent {
        Some(part) => f(witness, part.get()),
        None => f(witness, &mut Scratch::default()),
    }
}

/// Whether every element of `view` belongs to the field `w` identifies.
pub(super) fn view_in_field<F: ByteCarrier>(w: F::Witness<'_>, view: &MatView<'_, F>) -> bool {
    (0..view.rows()).all(|i| F::row_in_field(w, view.row_slice(i)))
}

/// [`pack`] of a unit lower triangular `view`, whose other entries are not read.
fn pack_unit_lower<F: ByteCarrier>(
    w: F::Witness<'_>,
    view: &MatView<'_, F>,
    packed: &mut Vec<u8>,
) -> bool {
    let n = view.cols();
    packed.reserve(view.rows() * n);
    (0..view.rows()).all(|i| {
        let in_field = F::append_row(w, &view.row_slice(i)[..i], packed);
        packed.push(1);
        packed.resize((i + 1) * n, 0);
        in_field
    })
}

/// The three byte buffers of the lent part's scratch for a whole product, or
/// `None` for a lone call.
pub(super) fn lent_bytes<F: FiniteField>(
    lent: Option<&mut crate::field::panel_gemm::WorkspacePart>,
) -> Option<&mut [Vec<u8>; 3]> {
    lent.map(|part| &mut part.get::<Scratch<F>>().bytes)
}

/// Appends the bytes of `view` in row-major order and reports whether every
/// element belongs to the field `w` identifies.
fn pack<F: ByteCarrier>(
    w: F::Witness<'_>,
    view: &MatView<'_, F>,
    packed: &mut Vec<u8>,
    padding: usize,
) -> bool {
    packed.reserve(view.rows() * (view.cols() + padding));
    let mut in_field = true;
    for i in 0..view.rows() {
        in_field &= F::append_row(w, view.row_slice(i), packed);
        if padding > 0 {
            packed.resize(packed.len() + padding, 0);
        }
    }
    in_field
}

pub(super) fn schur<F: ByteCarrier>(
    choice: Routes,
    w: F::Witness<'_>,
    a: &MatView<'_, F>,
    b: &MatView<'_, F>,
    out: &mut MatViewMut<'_, F>,
    scratch: &mut Scratch<F>,
) -> bool {
    let (m, k, n) = (a.rows(), a.cols(), b.cols());
    if !F::ELIGIBLE
        || panel_lane::<F>(choice.gf256_product).is_none()
        || !choice.fused_admission.admits((m, k, n), || {
            // Admission compares the packed update with the route a declined
            // update takes. Below the whole product of the AXPY route that
            // is field multiply/add pairs. Charge packing both panels,
            // selecting each table, clearing and scattering the result.
            // Columns short of a strip run in the kernel's scalar tail, a
            // visit per byte: one column costs three visits a term against a
            // pair, two columns break even per term and lose the packing,
            // and `n` columns from three on pay once `mk(n - 2)` exceeds the
            // passes `kn + 2mn`.
            let strip = crate::gf256_region(false).gemm_strip;
            let visits = (n / strip + n % strip) as u128;
            let (rows, depth, cols) = (m as u128, k as u128, n as u128);
            2 * rows * depth * cols > rows * depth * (visits + 2) + depth * cols + 2 * rows * cols
                // Where the AXPY route selects the whole product, a declined
                // update of a carrier with the classical product gathers both
                // operands, runs that product and writes it back. The fused
                // update is the same product without those copies, at every
                // width, one column included. The AXPY key enters this rule
                // only as the definition of that route.
                || (gemm_axpy_route(m, k, n) == GemmAxpyRoute::WholeGemm
                    && a.row_slice(0)[0]
                        .gemm_capability_for(choice, m, k, n)
                        .classical)
        })
    {
        return false;
    }
    assert_eq!(b.rows(), k);
    assert_eq!((out.rows(), out.cols()), (m, n));
    // Local vectors keep their lengths in registers across the pushes.
    let [mut left, mut right, mut product] = std::mem::take(&mut scratch.bytes);
    left.clear();
    let mut in_field = pack(w, a, &mut left, 0);
    let shape = GemmShape { m, k, n };
    let blocking = Gf256GemmBlocking::structural();
    let layout = GemmPlan::new(choice, &shape, blocking, false);
    right.clear();
    right.reserve(k * layout.stride + (layout.alignment - 1));
    let offset = right.as_ptr().align_offset(layout.alignment);
    right.resize(offset, 0);
    in_field &= pack(w, b, &mut right, layout.stride - n);
    if !in_field {
        scratch.bytes = [left, right, product];
        return false;
    }
    // `gemm_packed` zeroes the product itself.
    product.resize(m * n, 0);
    gemm_packed(
        F::tables(w),
        &shape,
        blocking,
        &left,
        &right[offset..],
        &mut product,
        layout,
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

/// Runs a panel PLE on the packed window, returning its rank, or `None` before
/// any write when an element of the window lies outside the field `w`
/// identifies.
pub(super) fn ple_panel<F: ByteCarrier>(
    w: F::Witness<'_>,
    matrix: &mut [F],
    stride: usize,
    cols: std::ops::Range<usize>,
    perm: &mut [usize],
    pivot_cols: &mut Vec<usize>,
    scratch: &mut Scratch<F>,
) -> Option<usize> {
    let (m, width) = (perm.len(), cols.len());
    if m == 0 || width == 0 {
        return Some(0);
    }
    let region = crate::gf256_region(false);
    let strip = region.gemm_strip;
    // A tall panel updates all remaining rows with one region operation per column.
    // Offset adjacent packed columns when their starts repeat an even cache-line stride.
    let pitch = if F::QUARTIC_REDUCTION.is_some()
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
        let row = &row[cols.clone()];
        // Apart from the copy, whose loop then unrolls.
        if !F::row_in_field(w, row) {
            scratch.panel = storage;
            return None;
        }
        for (column, v) in panel.chunks_exact_mut(pitch).zip(row) {
            column[i] = v.byte();
        }
    }
    let small;
    let tables: &[_] = if let Some(reduction) = F::QUARTIC_REDUCTION {
        small = Resolution::of(matrix[cols.start].resource_policy())
            .admit(true)?
            .quartic_split(reduction);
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
        (region.scale_fn)(&tables[usize::from(inv)], factors);
        for column in right.chunks_exact_mut(pitch) {
            let coeff = column[rank];
            if coeff != 0 {
                (region.mul_add_fn)(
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
    Some(rank)
}

/// Solves an admitted triangular leaf with one pack of its right-hand sides.
/// The polynomial-basis codec supplies the same byte numbering as the panels.
pub(super) fn triangular<F: PackedResidue, const UPPER: bool>(
    product: Gf256Product,
    admission: FusedAdmission,
    a: &MatView<'_, F>,
    b: &mut MatViewMut<'_, F>,
    scratch: &mut Scratch<F>,
    diagonal: UnitDiag,
) -> Option<()> {
    use crate::field::{CoordinateLayout, PlePanelLane, PresentationCoordinates};

    let (m, n) = (a.rows(), b.cols());
    let degree = F::cardinality_log2_hint()? as usize;
    if !matches!(degree, 4 | 8)
        || F::simd_ple_panel_lane(product, None) != Some(PlePanelLane::Byte)
        // The decode table is lent across leaves.
        || !admission.admits((m, m, n), || leaf_pays::<F>(degree, m, n))
    {
        return None;
    }
    let permit = Resolution::of(a.row_slice(0)[0].resource_policy()).admit(true)?;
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
    #[cfg(test)]
    crate::field::resources::TableKind::ByteDecode.record(|counts| counts.local += 1);
    let mut elements = std::mem::take(&mut scratch.elements);
    let mut rhs = std::mem::take(&mut scratch.bytes[0]);
    // The carriers have type-fixed moduli, so a filled table stays valid.
    // Every byte indexes it, so the scatter needs no bounds check.
    if elements.len() != 256 {
        #[cfg(test)]
        crate::field::resources::TableKind::ByteDecode.record(|counts| counts.build += 1);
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
        small = permit.quartic_split(reduction as u8);
        &small
    } else {
        permit.byte_products(8, reduction as u8)
    };
    let region = crate::gf256_region(false);
    encode_rows(&b.as_view(), &mut rhs, |v| codec.encode_u16_unchecked(v))?;
    substitute::<F, UPPER>(a, &mut rhs, n, tables, region, diagonal, |v| {
        codec.encode_u16_unchecked(v)
    })?;
    decode_rows(&rhs, table, b);
    scratch.elements = elements;
    scratch.bytes[0] = rhs;
    Some(())
}

/// Whether packed substitution on a dense strict triangle of order `m` costs
/// less than the direct row updates of `F`, of `degree` bits, on `n`
/// right-hand sides.
///
/// A coefficient is loaded and encoded once. A strip or tail byte takes two
/// loads, a split-table product, an XOR and a store. The portable strip is
/// one byte, the tail's product at every width. Each right-hand side moves in
/// and out. Short of a strip, one column therefore costs eleven a term and
/// pays once the terms saved outnumber those passes: from order 12 against
/// carry-less updates, and at no order against split-table updates, which
/// are the tail's own product. On the portable strip a carrier whose direct
/// products resolve bound tables takes the exception in the body.
fn leaf_pays<F: PackedResidue>(degree: usize, m: usize, n: usize) -> bool {
    let strip = crate::gf256_region(false).gemm_strip;
    let row = if strip == 1 || n < strip {
        9 * n
    } else {
        10 * n.div_ceil(strip)
    } as u128;
    let (m, n) = (m as u128, n as u128);
    let terms = m * (m - 1) / 2;
    if strip == 1 && F::DIRECT.bound_tables {
        // Exception, @/issue/c4acabf4. The direct update resolves the bound
        // tables per element and the leaf has set-up; the counts above hold
        // neither, and the portable byte equals the modelled update. Until
        // both lanes price the direct update and the set-up by operation
        // count, this carrier keeps its earlier admission on the portable
        // strip: a direct term at two, each encoded coefficient and byte
        // update at one, both right-hand-side passes and a cold decode
        // table. The table is lent, so the charge overstates the leaf and
        // errs toward the direct route.
        return 2 * terms * n > terms * (1 + n) + 2 * m * n + 256 + (1 << degree);
    }
    terms * F::DIRECT.update * n > terms * (2 + row) + 5 * m * n
}

/// Packs the rows of `b`, one byte per element. Declines with `None` where
/// `encode` does. Not inlined, as [`substitute`] is not.
#[inline(never)]
fn encode_rows<F: FiniteField>(
    b: &MatView<'_, F>,
    packed: &mut Vec<u8>,
    encode: impl Fn(&F) -> Option<u16>,
) -> Option<()> {
    let n = b.cols();
    packed.resize(b.rows() * n, 0);
    for (i, row) in packed.chunks_exact_mut(n).enumerate() {
        for (dst, v) in row.iter_mut().zip(b.row_slice(i)) {
            *dst = encode(v)? as u8;
        }
    }
    Some(())
}

/// Writes packed rows back through the decoded elements of `table`. Not
/// inlined, as [`substitute`] is not.
#[inline(never)]
fn decode_rows<F: FiniteField>(packed: &[u8], table: &[F; 256], b: &mut MatViewMut<'_, F>) {
    let n = b.cols();
    for (i, row) in packed.chunks_exact(n).enumerate() {
        for (dst, &v) in b.row_slice_mut(i).iter_mut().zip(row) {
            dst.clone_from(&table[usize::from(v)]);
        }
    }
}

/// Solves `a · x = rhs` in place on the packed right-hand sides `rhs`, `n`
/// bytes per row, numbering the elements of `a` by `encode`. Declines with
/// `None` where `encode` does.
///
/// Not inlined: inside its callers the loop's live values raise the register
/// pressure of their pack and scatter loops.
#[inline(never)]
fn substitute<F: FiniteField, const UPPER: bool>(
    a: &MatView<'_, F>,
    rhs: &mut [u8],
    n: usize,
    tables: &[SplitTable],
    region: &Gf256RegionFns,
    diagonal: UnitDiag,
    encode: impl Fn(&F) -> Option<u16>,
) -> Option<()> {
    let m = a.rows();
    for step in 0..m {
        let i = if UPPER { m - 1 - step } else { step };
        let (before, tail) = rhs.split_at_mut(i * n);
        let (pivot, after) = tail.split_at_mut(n);
        let diag = &a.row_slice(i)[i];
        if diagonal == UnitDiag::Stored && !diag.is_one() {
            let inv = diag.inv().unwrap_or_else(|| {
                let op = if UPPER { "trsm_upper" } else { "trsm_lower" };
                panic!("{op}: zero pivot at A[{i}, {i}] = 0 — matrix is singular");
            });
            (region.scale_fn)(&tables[usize::from(encode(&inv)?)], pivot);
        }
        let (start, remaining) = if UPPER { (0, before) } else { (i + 1, after) };
        for (k, row) in remaining.chunks_exact_mut(n).enumerate() {
            let coeff = encode(&a.row_slice(start + k)[i])?;
            if coeff != 0 {
                (region.mul_add_fn)(&tables[usize::from(coeff)], pivot, row);
            }
        }
    }
    Some(())
}

/// `row += coefficients · rows` on packed rows of the length of `row`.
fn add_multiples<F: ByteCarrier>(
    coefficients: &[F],
    rows: &[u8],
    row: &mut [u8],
    tables: &Gf256SplitTables,
    region: &Gf256RegionFns,
) {
    for (c, other) in coefficients.iter().zip(rows.chunks_exact(row.len())) {
        let c = c.byte();
        if c != 0 {
            (region.mul_add_fn)(&tables[usize::from(c)], other, row);
        }
    }
}

/// Multiplies `rhs` in place by the triangle of `a`, on `n` bytes per row.
fn accumulate<F: ByteCarrier, const UPPER: bool>(
    a: &MatView<'_, F>,
    rhs: &mut [u8],
    n: usize,
    tables: &Gf256SplitTables,
    region: &Gf256RegionFns,
) {
    let m = a.rows();
    for step in 0..m {
        // A row reads itself and rows not yet replaced.
        let i = if UPPER { step } else { m - 1 - step };
        let coefficients = a.row_slice(i);
        let (before, tail) = rhs.split_at_mut(i * n);
        let (row, after) = tail.split_at_mut(n);
        (region.scale_fn)(&tables[usize::from(coefficients[i].byte())], row);
        let (coefficients, others) = if UPPER {
            (&coefficients[i + 1..], &*after)
        } else {
            (&coefficients[..i], &*before)
        };
        add_multiples(coefficients, others, row, tables, region);
    }
}

/// What the blocks of one packed operation share.
struct PackedTriangle<'s> {
    choice: Routes,
    solve: bool,
    tables: &'static Gf256SplitTables,
    diagonal: UnitDiag,
    blocks: TriangularBlocks,
    /// The left operand, the product and the aligned right operand of an update.
    update: [&'s mut Vec<u8>; 3],
}

impl PackedTriangle<'_> {
    /// Runs the operation as [`run`](Self::run) does, on the panels of
    /// `blocks` one after the other.
    fn run_panels<F: ByteCarrier, const UPPER: bool>(
        &mut self,
        a: &MatView<'_, F>,
        rhs: &mut [u8],
        n: usize,
    ) {
        let (m, panel) = (a.rows(), self.blocks.panel);
        if !self.blocks.splits_panels(m) {
            return self.run::<F, UPPER>(a, rhs, n);
        }
        // Panels start at multiples of their order, so the last may be shorter.
        let count = m.div_ceil(panel);
        for step in 0..count {
            // A solve updates the rows it has yet to solve, and a product the
            // rows it has already multiplied.
            let block = if self.solve != UPPER {
                step
            } else {
                count - 1 - step
            };
            let start = block * panel;
            let end = m.min(start + panel);
            let (above, tail) = rhs.split_at_mut(start * n);
            let (from, below) = tail.split_at_mut((end - start) * n);
            let (into_rows, into) = if UPPER {
                (0..start, above)
            } else {
                (end..m, below)
            };
            let diagonal = a.submat(start..end, start..end);
            if self.solve {
                self.run::<F, UPPER>(&diagonal, from, n);
            }
            if !into_rows.is_empty() {
                self.update(&a.submat(into_rows, start..end), from, into, n);
            }
            if !self.solve {
                self.run::<F, UPPER>(&diagonal, from, n);
            }
        }
    }

    /// Solves `a · x = rhs`, or multiplies `rhs` by `a`, in place on `n` bytes
    /// per row, halving `a` down to the leaf order.
    fn run<F: ByteCarrier, const UPPER: bool>(
        &mut self,
        a: &MatView<'_, F>,
        rhs: &mut [u8],
        n: usize,
    ) {
        let m = a.rows();
        if self.blocks.is_direct(m) {
            let region = crate::gf256_region(false);
            let (tables, diagonal) = (self.tables, self.diagonal);
            if self.solve {
                let encode = |v: &F| Some(u16::from(v.byte()));
                let solved = substitute::<F, UPPER>(a, rhs, n, tables, region, diagonal, encode);
                debug_assert!(solved.is_some());
            } else {
                accumulate::<F, UPPER>(a, rhs, n, tables, region);
            }
            return;
        }
        let h = m / 2;
        let (top, bottom) = rhs.split_at_mut(h * n);
        let (first, last) = (a.submat(0..h, 0..h), a.submat(h..m, h..m));
        // The off-diagonal block carries the rows `from` into the rows `into`.
        let (off, (from_block, from), (into_block, into)) = if UPPER {
            (a.submat(0..h, h..m), (last, bottom), (first, top))
        } else {
            (a.submat(h..m, 0..h), (first, top), (last, bottom))
        };
        if self.solve {
            self.run::<F, UPPER>(&from_block, from, n);
            self.update(&off, from, into, n);
            self.run::<F, UPPER>(&into_block, into, n);
        } else {
            self.run::<F, UPPER>(&into_block, into, n);
            self.update(&off, from, into, n);
            self.run::<F, UPPER>(&from_block, from, n);
        }
    }

    /// `out += a · rows` on packed rows, which in characteristic two also
    /// subtracts.
    fn update<F: ByteCarrier>(
        &mut self,
        a: &MatView<'_, F>,
        rows: &[u8],
        out: &mut [u8],
        n: usize,
    ) {
        let (m, k) = (a.rows(), a.cols());
        let region = crate::gf256_region(false);
        if !self.choice.fused_admission.admits((m, k, n), || {
            gemm_axpy_route(m, k, n) == GemmAxpyRoute::WholeGemm
        }) {
            // The vector kernel falls back on every short row. Select its
            // portable body once for the entire off-diagonal update.
            let region = if n < region.gemm_strip {
                crate::gf256_region(true)
            } else {
                region
            };
            for (i, row) in out.chunks_exact_mut(n).enumerate() {
                add_multiples(a.row_slice(i), rows, row, self.tables, region);
            }
            return;
        }
        let [left, product, aligned] = &mut self.update;
        left.clear();
        left.reserve(m * k);
        for i in 0..m {
            left.extend(a.row_slice(i).iter().map(F::byte));
        }
        // The product zeroes its output itself.
        product.resize(m * n, 0);
        gemm_bytes_aligning(
            self.choice,
            self.tables,
            &GemmShape { m, k, n },
            Gf256GemmBlocking::structural(),
            left,
            rows,
            product,
            false,
            Some(aligned),
        );
        (region.xor_fn)(out, product);
    }
}

/// Admission of a packed triangle that replaces sums over the columns of its
/// right-hand sides.
#[inline]
pub(crate) fn admits_triangle(admission: FusedAdmission, m: usize, n: usize) -> bool {
    admission.admits((m, m, n), || {
        // Reuse the checked triangle across RHS columns. Estimate one
        // coefficient read per term against validating the triangle and
        // validating, packing and scattering the right-hand sides. One
        // column has no second read to save and declines at every order.
        let (m, n) = (m as u128, n as u128);
        let terms = m * (m - 1) / 2;
        terms * n > terms + m + 3 * m * n
    })
}

/// Applies `op` to `b` over the GF(2^8) carrier whose field `w` identifies,
/// with one pack of `b` and direct loops on the diagonal blocks that `blocks`
/// leaves whole. An implicit `diagonal` applies to solves only. Declines before any
/// write or table read unless `b` and the triangle of `a` the operation reads
/// lie in that field. A triangle that `blocks` leaves whole is a leaf and is
/// admitted as one, against the row updates it replaces.
pub(super) fn triangular_carrier<F: ByteCarrier, const UPPER: bool>(
    choice: Routes,
    w: F::Witness<'_>,
    (op, diagonal): (TriangularOp, UnitDiag),
    a: &MatView<'_, F>,
    b: &mut MatViewMut<'_, F>,
    scratch: &mut Scratch<F>,
    blocks: TriangularBlocks,
) -> bool {
    let (m, n) = (a.rows(), b.cols());
    let admitted = if blocks.is_direct(m) {
        choice
            .fused_admission
            .admits((m, m, n), || leaf_pays::<F>(8, m, n))
    } else {
        admits_triangle(choice.fused_admission, m, n)
    };
    if !F::ELIGIBLE || panel_lane::<F>(choice.gf256_product).is_none() || !admitted {
        return false;
    }
    // Row `i` of `a` contributes its diagonal entry when stored, and its
    // entries right of the diagonal (`UPPER`) or left of it.
    let stored = usize::from(diagonal == UnitDiag::Stored);
    let a_in_field = (0..m).all(|i| {
        let row = a.row_slice(i);
        let read = if UPPER {
            &row[i + 1 - stored..m]
        } else {
            &row[..i + stored]
        };
        F::row_in_field(w, read)
    });
    let mut rhs = std::mem::take(&mut scratch.bytes[0]);
    rhs.clear();
    let packed = a_in_field
        && if op == TriangularOp::MultiplyUnitLower {
            pack_unit_lower(w, &b.as_view(), &mut rhs)
        } else {
            pack(w, &b.as_view(), &mut rhs, 0)
        };
    if !packed {
        scratch.bytes[0] = rhs;
        return false;
    }
    let [_, product, aligned] = &mut scratch.bytes;
    PackedTriangle {
        choice,
        solve: op == TriangularOp::Solve,
        tables: F::tables(w),
        diagonal,
        blocks,
        update: [&mut scratch.panel, product, aligned],
    }
    .run_panels::<F, UPPER>(a, &mut rhs, n);
    for (i, row) in rhs.chunks_exact(n).enumerate() {
        let cells = b.row_slice_mut(i);
        if op == TriangularOp::MultiplyUnitLower {
            // The packing did not check these, and storing a byte keeps the
            // field of its destination.
            for dst in cells[i..].iter_mut().filter(|dst| !dst.in_field(w)) {
                *dst = F::element(w, 0);
            }
        }
        for (dst, &v) in cells.iter_mut().zip(row) {
            dst.set_byte::<false>(w, v);
        }
    }
    scratch.bytes[0] = rhs;
    true
}

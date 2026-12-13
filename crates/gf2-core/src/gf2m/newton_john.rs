//! Packed row tables for one-word binary extension products.

use std::alloc::Layout;
use std::marker::PhantomData;

use super::byte_table::GemmShape;
use super::{Gf2mByte, Gf2mWide, Gf2mWideConfig};
use crate::compute::HostCaches;
use crate::field::matrix::{MatView, MatViewMut};
use crate::field::FiniteField;
use crate::kernels::ops::resolve_xor_table_rows_accumulate;
use crate::tuning::{self, SkinnyOutputGemm, SkinnyOutputParams, SkinnyOutputRoute};

const WORD_BYTES: usize = size_of::<u64>();

fn slots_per_word(degree: usize) -> usize {
    u64::BITS as usize / degree.next_power_of_two()
}

pub(super) fn skinny_output_params(degree: usize, caches: HostCaches) -> SkinnyOutputParams {
    let order = 1 << degree;
    let slots = slots_per_word(degree);
    SkinnyOutputParams {
        auto_enabled: true,
        min_rows: order + degree,
        min_inner: 1,
        min_cols: 1,
        max_cols: slots.saturating_mul(caches.line / WORD_BYTES),
        cols_per_group: slots,
        bytes_per_group: WORD_BYTES * order,
        resident_depth: 1,
        padded_output: false,
        max_bytes: caches.l1d / 2,
    }
}

/// Zero-sized witness of a carrier whose type fixes its field.
pub(super) struct TypeWitness<F>(PhantomData<fn() -> F>);

impl<F> TypeWitness<F> {
    pub(super) const fn new() -> Self {
        Self(PhantomData)
    }
}

impl<F> Clone for TypeWitness<F> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<F> Copy for TypeWitness<F> {}

/// Residues occupying a single packed lane of a Newton–John table.
pub(super) trait PackedResidue: FiniteField {
    /// Identifies the field. A [`TypeWitness`] keeps the degree and modulus
    /// compile-time constants for carriers whose type fixes the field.
    type Witness<'a>: Copy
    where
        Self: 'a;
    fn degree(w: Self::Witness<'_>) -> usize;
    fn modulus_low(w: Self::Witness<'_>) -> u64;
    fn residue(&self) -> u64;
    fn store_residue<const ADD: bool>(&mut self, value: u64);

    #[inline]
    fn copy_coefficients(src: &[Self], dst: &mut [u8]) {
        for (byte, value) in dst.iter_mut().zip(src) {
            *byte = value.residue() as u8;
        }
    }

    #[inline]
    fn pack(w: Self::Witness<'_>, lanes: &[Self]) -> u64 {
        pack_lanes(w, lanes)
    }

    #[inline]
    fn unpack<const ADD: bool>(w: Self::Witness<'_>, word: u64, lanes: &mut [Self]) {
        unpack_lanes::<ADD, _>(w, word, lanes);
    }
}

#[inline]
fn pack_lanes<F: PackedResidue>(w: F::Witness<'_>, lanes: &[F]) -> u64 {
    lanes.iter().rev().fold(0, |word, value| {
        (word << F::degree(w).next_power_of_two()) | value.residue()
    })
}

#[inline]
fn unpack_lanes<const ADD: bool, F: PackedResidue>(w: F::Witness<'_>, word: u64, lanes: &mut [F]) {
    let bits = F::degree(w).next_power_of_two();
    let mask = (1 << F::degree(w)) - 1;
    for (i, dst) in lanes.iter_mut().enumerate() {
        dst.store_residue::<ADD>((word >> (i * bits)) & mask);
    }
}

impl<const N: usize, Cfg: Gf2mWideConfig<N>> PackedResidue for Gf2mWide<N, Cfg> {
    type Witness<'a> = TypeWitness<Self>;
    #[inline]
    fn degree(_: TypeWitness<Self>) -> usize {
        Cfg::M
    }
    #[inline]
    fn modulus_low(_: TypeWitness<Self>) -> u64 {
        Cfg::MODULUS[0]
    }
    #[inline]
    fn residue(&self) -> u64 {
        self.words()[0]
    }

    #[inline]
    fn store_residue<const ADD: bool>(&mut self, value: u64) {
        let mut words = [0; N];
        words[0] = value;
        let element = Self::from_words(words);
        if ADD {
            *self += element;
        } else {
            *self = element;
        }
    }
}

impl<Cfg: Gf2mWideConfig<1>> PackedResidue for Gf2mByte<Cfg> {
    type Witness<'a> = TypeWitness<Self>;
    #[inline]
    fn degree(_: TypeWitness<Self>) -> usize {
        Cfg::M
    }
    #[inline]
    fn modulus_low(_: TypeWitness<Self>) -> u64 {
        Cfg::MODULUS[0]
    }
    #[inline]
    fn residue(&self) -> u64 {
        u64::from(self.value())
    }

    #[inline]
    fn store_residue<const ADD: bool>(&mut self, value: u64) {
        let element = Self::new(value as u8);
        if ADD {
            *self += element;
        } else {
            *self = element;
        }
    }

    #[inline]
    fn copy_coefficients(src: &[Self], dst: &mut [u8]) {
        dst.copy_from_slice(Self::as_byte_slice(src));
    }

    #[inline]
    fn pack(w: TypeWitness<Self>, lanes: &[Self]) -> u64 {
        // A full quartic word pairs columns i and i+8 in the two nibbles
        // of byte i. The table operations act independently on each nibble.
        match (Cfg::M, Self::as_byte_slice(lanes).as_chunks::<8>()) {
            (4, ([lo, hi], [])) => u64::from_le_bytes(*lo) | (u64::from_le_bytes(*hi) << 4),
            (5..=8, ([bytes], [])) => u64::from_le_bytes(*bytes),
            _ => pack_lanes(w, lanes),
        }
    }

    #[inline]
    fn unpack<const ADD: bool>(w: TypeWitness<Self>, word: u64, lanes: &mut [Self]) {
        let store = |dst: &mut [u8; 8], mut bits| {
            if ADD {
                bits ^= u64::from_le_bytes(*dst);
            }
            *dst = u64::to_le_bytes(bits);
        };
        match (
            Cfg::M,
            Self::as_byte_slice_mut_unchecked(lanes).as_chunks_mut::<8>(),
        ) {
            (4, ([lo, hi], [])) => {
                let mask = 0x0f0f_0f0f_0f0f_0f0f;
                store(lo, word & mask);
                store(hi, (word >> 4) & mask);
            }
            (5..=8, ([bytes], [])) => store(bytes, word),
            _ => unpack_lanes::<ADD, _>(w, word, lanes),
        }
    }
}

struct Packing {
    degree: usize,
    slot_bits: usize,
    slots: usize,
    order: usize,
    shift_mask: u64,
    high_mask: u64,
    modulus_low: u64,
}

impl Packing {
    fn new(degree: usize, modulus_low: u64) -> Self {
        let slot_bits = degree.next_power_of_two();
        let slots = slots_per_word(degree);
        let lanes = u64::MAX / ((1 << slot_bits) - 1);
        let high = 1 << (degree - 1);
        Self {
            degree,
            slot_bits,
            slots,
            order: 1 << degree,
            shift_mask: lanes * (high - 1),
            high_mask: lanes * high,
            modulus_low,
        }
    }

    #[inline]
    fn times_x(&self, word: u64) -> u64 {
        // Move each lane's carry to its low bit before applying the modulus.
        let carries = (word & self.high_mask) >> (self.degree - 1);
        ((word & self.shift_mask) << 1) ^ (carries * self.modulus_low)
    }

    fn table<F: PackedResidue>(w: F::Witness<'_>, b_row: &[F], table: &mut [u64], words: usize) {
        match words {
            1 => Self::fill_table(w, b_row, table, 1),
            2 => Self::fill_table(w, b_row, table, 2),
            4 => Self::fill_table(w, b_row, table, 4),
            8 => Self::fill_table(w, b_row, table, 8),
            16 => Self::fill_table(w, b_row, table, 16),
            _ => Self::fill_table(w, b_row, table, words),
        }
    }

    #[inline(always)]
    fn fill_table<F: PackedResidue>(
        w: F::Witness<'_>,
        b_row: &[F],
        table: &mut [u64],
        words: usize,
    ) {
        let packing = Self::new(F::degree(w), F::modulus_low(w));
        table[..words].fill(0);
        let chunks = b_row.chunks_exact(packing.slots);
        let tail = chunks.remainder();
        for (dst, residues) in table[words..2 * words].iter_mut().zip(chunks) {
            *dst = F::pack(w, residues);
        }
        if !tail.is_empty() {
            table[2 * words - 1] = F::pack(w, tail);
        }

        // Direct coefficient order: T[2^r + s] = T[2^r] XOR T[s].
        for bit in 1..F::degree(w) {
            let basis = 1 << bit;
            let (earlier, block) = table.split_at_mut(basis * words);
            let (power, sums) = block[..basis * words].split_at_mut(words);
            for (dst, &src) in power.iter_mut().zip(&earlier[(basis / 2) * words..]) {
                *dst = packing.times_x(src);
            }
            for (sum, lower) in sums
                .chunks_exact_mut(words)
                .zip(earlier[words..].chunks_exact(words))
            {
                for ((dst, &x), &y) in sum.iter_mut().zip(power.iter()).zip(lower) {
                    *dst = x ^ y;
                }
            }
        }
    }

    fn widen<const ADD: bool, F: PackedResidue>(w: F::Witness<'_>, packed: &[u64], out: &mut [F]) {
        let mut chunks = out.chunks_exact_mut(slots_per_word(F::degree(w)));
        let full = chunks.len();
        for (residues, &word) in chunks.by_ref().zip(packed) {
            F::unpack::<ADD>(w, word, residues);
        }
        let tail = chunks.into_remainder();
        if !tail.is_empty() {
            F::unpack::<ADD>(w, packed[full], tail);
        }
    }

    /// One packed 32-bit result per lookup, indexed directly by the left residue.
    fn quartic_u32_gemm<const ADD: bool, F: PackedResidue>(
        &self,
        w: F::Witness<'_>,
        a: &MatView<'_, F>,
        b: &MatView<'_, F>,
        word_group_depth: usize,
        out: &mut MatViewMut<'_, F>,
        work: &mut Workspace,
    ) {
        let k = a.cols();
        // Two 16-entry u32 tables fit in the planned space of one u64 table.
        let depth = k.min(word_group_depth.saturating_mul(2));
        work.narrow_tables.resize(depth, [0; 16]);
        work.narrow_sums.clear();
        work.narrow_sums.resize(a.rows(), 0);
        for start in (0..k).step_by(depth) {
            let tables = &mut work.narrow_tables[..depth.min(k - start)];
            for (p, table) in tables.iter_mut().enumerate() {
                Self::table(w, b.row_slice(start + p), &mut work.narrow_row, 1);
                *table = work.narrow_row.map(|entry| entry as u32);
            }

            for (i, sum) in work.narrow_sums.iter_mut().enumerate() {
                let left = a.row_slice(i);
                let mut acc = *sum;
                for (coefficient, table) in left[start..].iter().zip(tables.iter()) {
                    acc ^= table[(coefficient.residue() & 0xf) as usize];
                }
                *sum = acc;
            }
        }
        for (i, &sum) in work.narrow_sums.iter().enumerate() {
            Self::widen::<ADD, F>(w, &[u64::from(sum)], out.row_slice_mut(i));
        }
    }
}

#[derive(Default)]
pub(super) struct Workspace {
    coefficients: Vec<u8>,
    tables: Vec<u64>,
    sums: Vec<u64>,
    narrow_tables: Vec<[u32; 16]>,
    narrow_sums: Vec<u32>,
    narrow_row: [u64; 16],
}

struct Plan {
    tile_cols: usize,
    group_depth: usize,
    table_allocation: usize,
    line_bytes: usize,
    output_words: usize,
}

impl Plan {
    fn new(
        shape: &GemmShape,
        packing: &Packing,
        options: Option<SkinnyOutputGemm>,
    ) -> Option<Self> {
        let GemmShape { m, k, n } = *shape;
        if m == 0 || k == 0 || n == 0 {
            return None;
        }

        let options = options.unwrap_or_else(|| tuning::active().gemm().skinny_output());
        let caches = tuning::host_caches();
        let limits = skinny_output_params(packing.degree, caches);
        let group_bytes = limits.bytes_per_group;
        let line_words = limits.max_cols / packing.slots;
        let max_bytes = limits.max_bytes;
        if !tuning::admit_skinny_output((m, k, n), options, limits) {
            return None;
        }

        let row_words = n.div_ceil(packing.slots);
        let (tile_words, budget) = if options.route == SkinnyOutputRoute::ForceSkinny {
            // Forced products tile at word boundaries and always allow one
            // word's table, even if the cache budget cannot hold it.
            let budget = options
                .slab_bytes
                .map_or(max_bytes, |b| b.get())
                .max(group_bytes);
            // Balance packed words per lookup against the number of resident
            // coefficient tables, rounding the width up to full cache lines.
            let balanced = (budget / group_bytes)
                .isqrt()
                .next_power_of_two()
                .max(line_words);
            let tile_words = options
                .max_cols
                .map_or(balanced, |cols| cols.get() / packing.slots);
            (
                row_words.min(tile_words.max(1)).min(budget / group_bytes),
                budget,
            )
        } else {
            (
                row_words,
                options.max_bytes.map_or(max_bytes, |bytes| bytes.get()),
            )
        };
        let tile_cols = n.min(tile_words.saturating_mul(packing.slots));
        let group_depth = k.min(budget.checked_div(tile_words.checked_mul(group_bytes)?)?);
        if group_depth == 0 {
            return None;
        }

        let table_words = group_depth
            .checked_mul(tile_words)?
            .checked_mul(packing.order)?;
        let output_words = m.checked_mul(tile_words)?;
        let line_bytes = caches.line.max(WORD_BYTES).checked_next_power_of_two()?;
        let table_allocation = table_words.checked_add(line_bytes / WORD_BYTES - 1)?;
        Layout::array::<u64>(table_allocation).ok()?;
        Layout::array::<u64>(output_words).ok()?;
        Some(Self {
            tile_cols,
            group_depth,
            table_allocation,
            line_bytes,
            output_words,
        })
    }
}

pub(super) fn try_gemm<F: PackedResidue>(
    w: F::Witness<'_>,
    a: &[F],
    b: &[F],
    shape: GemmShape,
    out: &mut [F],
) -> bool {
    let GemmShape { m, k, n } = shape;
    if k == 0
        || n == 0
        || m.checked_mul(k) != Some(a.len())
        || k.checked_mul(n) != Some(b.len())
        || m.checked_mul(n) != Some(out.len())
    {
        return false;
    }
    Workspace::default().product::<false, F>(
        w,
        &MatView::from_rows(a, k),
        &MatView::from_rows(b, n),
        &mut MatViewMut::from_rows(out, n),
        None,
    )
}

#[cfg(not(verify_lean))]
pub(super) fn try_schur<F: super::elimination::ByteCarrier>(
    w: F::Witness<'_>,
    a: &MatView<'_, F>,
    b: &MatView<'_, F>,
    out: &mut MatViewMut<'_, F>,
    scratch: Option<&mut crate::field::panel_gemm::WorkspacePart>,
) -> bool {
    use super::elimination::{schur, view_in_field, with_scratch, Scratch};
    use crate::field::matrix::{gemm_axpy_route, GemmAxpyRoute};

    let mut options = tuning::active().gemm().skinny_output();
    if F::degree(w) == 8 && options.route != SkinnyOutputRoute::ForceSkinny {
        return with_scratch(scratch, w, |w, s| schur(w, a, b, out, s));
    }
    let (m, k, n) = (a.rows(), a.cols(), b.cols());
    if options.route == SkinnyOutputRoute::Baseline
        || m == 0
        || k == 0
        || n == 0
        || gemm_axpy_route(m, k, n) != GemmAxpyRoute::WholeGemm
    {
        return false;
    }
    assert_eq!(b.rows(), k);
    assert_eq!((out.rows(), out.cols()), (m, n));
    // The packing below reads residues unchecked; `out` is checked by the caller.
    if !view_in_field(w, a) || !view_in_field(w, b) {
        return false;
    }
    // Schur updates can be wide. Stream cache-sized output tiles.
    options.route = SkinnyOutputRoute::ForceSkinny;
    with_scratch(scratch, w, |w, s: &mut Scratch<F>| {
        s.wide.product::<true, F>(w, a, b, out, Some(options))
    })
}

impl Workspace {
    pub(super) fn capacity_bytes(&self) -> usize {
        self.coefficients.capacity()
            + (self.tables.capacity() + self.sums.capacity()) * size_of::<u64>()
            + self.narrow_tables.capacity() * size_of::<[u32; 16]>()
            + self.narrow_sums.capacity() * size_of::<u32>()
    }

    fn product<const ADD: bool, F: PackedResidue>(
        &mut self,
        w: F::Witness<'_>,
        a: &MatView<'_, F>,
        b: &MatView<'_, F>,
        out: &mut MatViewMut<'_, F>,
        options: Option<SkinnyOutputGemm>,
    ) -> bool {
        let (m, k, n) = (a.rows(), a.cols(), b.cols());
        let packing = Packing::new(F::degree(w), F::modulus_low(w));
        let Some(plan) = Plan::new(&GemmShape { m, k, n }, &packing, options) else {
            return false;
        };
        if F::degree(w) == 4 && n <= u32::BITS as usize / packing.slot_bits {
            packing.quartic_u32_gemm::<ADD, F>(w, a, b, plan.group_depth, out, self);
            return true;
        }

        self.coefficients.resize(m * k, 0);
        // Emit at least a cache line per slab, keeping the source rows together.
        let rows_per_line = plan.line_bytes.div_ceil(plan.group_depth);
        for row in (0..m).step_by(rows_per_line) {
            let bottom = m.min(row.saturating_add(rows_per_line));
            for depth in (0..k).step_by(plan.group_depth) {
                let width = plan.group_depth.min(k - depth);
                let start = depth * m + row * width;
                let mut slab = &mut self.coefficients[start..start + (bottom - row) * width];
                for i in row..bottom {
                    let (dst, rest) = slab.split_at_mut(width);
                    F::copy_coefficients(&a.row_slice(i)[depth..depth + width], dst);
                    slab = rest;
                }
            }
        }
        // A whole-line entry occupies the minimum number of cache lines.
        self.tables.resize(plan.table_allocation, 0);
        let offset = self.tables.as_ptr().align_offset(plan.line_bytes);
        let storage = &mut self.tables[offset..];
        self.sums.clear();
        self.sums.reserve(plan.output_words);
        for col in (0..n).step_by(plan.tile_cols) {
            let cols = plan.tile_cols.min(n - col);
            let words = cols.div_ceil(packing.slots);
            self.sums.clear();
            self.sums.resize(m * words, 0);
            let table_stride = packing.order * words;
            let accumulate = resolve_xor_table_rows_accumulate(words);

            for depth in (0..k).step_by(plan.group_depth) {
                let end = depth + plan.group_depth.min(k - depth);
                let tables = &mut storage[..(end - depth) * table_stride];
                for (p, table) in (depth..end).zip(tables.chunks_exact_mut(table_stride)) {
                    Packing::table(w, &b.row_slice(p)[col..col + cols], table, words);
                }

                accumulate(
                    &mut self.sums,
                    words,
                    &self.coefficients[depth * m..end * m],
                    end - depth,
                    tables,
                    packing.order,
                );
            }
            for (i, packed) in self.sums.chunks_exact(words).enumerate() {
                Packing::widen::<ADD, F>(w, packed, &mut out.row_slice_mut(i)[col..col + cols]);
            }
        }
        true
    }
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) mod observation {
    use std::cell::Cell;

    /// Outcome of the one-word small-degree row-major product hook.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum SmallDegreeGemmRoute {
        /// Newton–John declined and dispatch continued.
        Baseline,
        /// The packed Newton–John kernel populated the result.
        NewtonJohn,
    }

    thread_local! {
        // Restored by field::matrix::observation_cells.
        pub(crate) static LAST: Cell<Option<SmallDegreeGemmRoute>> = const { Cell::new(None) };
    }

    pub(in crate::gf2m) fn record(accepted: bool) {
        let route = if accepted {
            SmallDegreeGemmRoute::NewtonJohn
        } else {
            SmallDegreeGemmRoute::Baseline
        };
        LAST.set(Some(route));
    }

    /// Takes this thread's latest hook outcome. Returns `None` if the hook
    /// has not run since the previous observation.
    pub fn take_small_degree_gemm_route() -> Option<SmallDegreeGemmRoute> {
        LAST.take()
    }
}

#[cfg(any(test, feature = "test-support"))]
pub(super) use observation::record as record_route;
#[cfg(any(test, feature = "test-support"))]
pub use observation::{take_small_degree_gemm_route, SmallDegreeGemmRoute};

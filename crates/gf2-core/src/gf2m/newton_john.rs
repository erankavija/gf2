//! Packed row tables for one-word binary extension products.

use std::alloc::Layout;

use super::byte_table::GemmShape;
use super::{Gf2mWide, Gf2mWideConfig};
use crate::compute::HostCaches;
use crate::field::matrix::{MatView, MatViewMut};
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

    fn table<const N: usize, Cfg: Gf2mWideConfig<N>>(
        b_row: &[Gf2mWide<N, Cfg>],
        table: &mut [u64],
        words: usize,
    ) {
        match words {
            1 => Self::fill_table(b_row, table, 1),
            2 => Self::fill_table(b_row, table, 2),
            4 => Self::fill_table(b_row, table, 4),
            8 => Self::fill_table(b_row, table, 8),
            16 => Self::fill_table(b_row, table, 16),
            _ => Self::fill_table(b_row, table, words),
        }
    }

    #[inline(always)]
    fn fill_table<const N: usize, Cfg: Gf2mWideConfig<N>>(
        b_row: &[Gf2mWide<N, Cfg>],
        table: &mut [u64],
        words: usize,
    ) {
        let packing = Self::new(Cfg::M, Cfg::MODULUS[0]);
        let pack = |residues: &[Gf2mWide<N, Cfg>]| {
            residues.iter().rev().fold(0, |word, value| {
                (word << packing.slot_bits) | value.words()[0]
            })
        };
        table[..words].fill(0);
        let chunks = b_row.chunks_exact(packing.slots);
        let tail = chunks.remainder();
        for (dst, residues) in table[words..2 * words].iter_mut().zip(chunks) {
            *dst = pack(residues);
        }
        if !tail.is_empty() {
            table[2 * words - 1] = pack(tail);
        }

        // Direct coefficient order: T[2^r + s] = T[2^r] XOR T[s].
        for bit in 1..Cfg::M {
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

    fn widen<const ADD: bool, const N: usize, Cfg: Gf2mWideConfig<N>>(
        packed: &[u64],
        out: &mut [Gf2mWide<N, Cfg>],
    ) {
        let bits = Cfg::M.next_power_of_two();
        let mask = (1 << Cfg::M) - 1;
        let unpack = |word: u64, dst: &mut [Gf2mWide<N, Cfg>]| {
            for (i, dst) in dst.iter_mut().enumerate() {
                let mut words = [0; N];
                words[0] = (word >> (i * bits)) & mask;
                let value = Gf2mWide::from_words(words);
                if ADD {
                    *dst += value;
                } else {
                    *dst = value;
                }
            }
        };
        let mut chunks = out.chunks_exact_mut(slots_per_word(Cfg::M));
        let full = chunks.len();
        for (residues, &word) in chunks.by_ref().zip(packed) {
            unpack(word, residues);
        }
        let tail = chunks.into_remainder();
        if !tail.is_empty() {
            unpack(packed[full], tail);
        }
    }

    /// One packed 32-bit result per lookup, indexed directly by the wide left residue.
    fn quartic_u32_gemm<const ADD: bool, const N: usize, Cfg: Gf2mWideConfig<N>>(
        &self,
        a: &MatView<'_, Gf2mWide<N, Cfg>>,
        b: &MatView<'_, Gf2mWide<N, Cfg>>,
        word_group_depth: usize,
        out: &mut MatViewMut<'_, Gf2mWide<N, Cfg>>,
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
                Self::table(b.row_slice(start + p), &mut work.narrow_row, 1);
                *table = work.narrow_row.map(|entry| entry as u32);
            }

            for (i, sum) in work.narrow_sums.iter_mut().enumerate() {
                let left = a.row_slice(i);
                let mut acc = *sum;
                for (coefficient, table) in left[start..].iter().zip(tables.iter()) {
                    acc ^= table[(coefficient.words()[0] & 0xf) as usize];
                }
                *sum = acc;
            }
        }
        for (i, &sum) in work.narrow_sums.iter().enumerate() {
            Self::widen::<ADD, N, Cfg>(&[u64::from(sum)], out.row_slice_mut(i));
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

#[inline(always)]
fn accumulate_row<const W: usize>(
    left: &[u8],
    row: &mut [u64; W],
    entries: &[[u64; W]],
    order: usize,
) {
    let mut sums = *row;
    for (p, &index) in left.iter().enumerate() {
        let product = &entries[p * order + (usize::from(index) & (order - 1))];
        for (sum, &value) in sums.iter_mut().zip(product) {
            *sum ^= value;
        }
    }
    *row = sums;
}

#[inline(always)]
fn accumulate_words<const W: usize>(
    coefficients: &[u8],
    tables: &[u64],
    order: usize,
    depth: usize,
    out: &mut [u64],
) {
    let (entries, _) = tables.as_chunks::<W>();
    let (rows, _) = out.as_chunks_mut::<W>();
    // A complete word of byte coefficients gives the compiler a fixed trip count.
    const D: usize = size_of::<u64>();
    if depth == D {
        let entries = &entries[..D * order];
        for (left, row) in coefficients.as_chunks::<D>().0.iter().zip(rows) {
            accumulate_row(left, row, entries, order);
        }
    } else {
        let entries = &entries[..depth * order];
        for (left, row) in coefficients.chunks_exact(depth).zip(rows) {
            accumulate_row(left, row, entries, order);
        }
    }
}

fn accumulate<const N: usize, Cfg: Gf2mWideConfig<N>>(
    coefficients: &[u8],
    tables: &[u64],
    words: usize,
    depth: usize,
    out: &mut [u64],
) {
    let order = 1 << Cfg::M;
    // Keep a complete power-of-two tile in registers across coefficient lookups.
    match words {
        1 => accumulate_words::<1>(coefficients, tables, order, depth, out),
        2 => accumulate_words::<2>(coefficients, tables, order, depth, out),
        4 => accumulate_words::<4>(coefficients, tables, order, depth, out),
        8 => accumulate_words::<8>(coefficients, tables, order, depth, out),
        16 => accumulate_words::<16>(coefficients, tables, order, depth, out),
        _ => {
            for (left, row) in coefficients
                .chunks_exact(depth)
                .zip(out.chunks_exact_mut(words))
            {
                for (&index, table) in left.iter().zip(tables.chunks_exact(order * words)) {
                    let start = usize::from(index) * words;
                    for (sum, &value) in row.iter_mut().zip(&table[start..start + words]) {
                        *sum ^= value;
                    }
                }
            }
        }
    }
}

pub(super) fn try_gemm<const N: usize, Cfg: Gf2mWideConfig<N>>(
    a: &[Gf2mWide<N, Cfg>],
    b: &[Gf2mWide<N, Cfg>],
    shape: GemmShape,
    out: &mut [Gf2mWide<N, Cfg>],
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
    Workspace::default().product::<false, N, Cfg>(
        &MatView::from_rows(a, k),
        &MatView::from_rows(b, n),
        &mut MatViewMut::from_rows(out, n),
        None,
    )
}

impl Workspace {
    pub(super) fn capacity_bytes(&self) -> usize {
        self.coefficients.capacity()
            + (self.tables.capacity() + self.sums.capacity()) * size_of::<u64>()
            + self.narrow_tables.capacity() * size_of::<[u32; 16]>()
            + self.narrow_sums.capacity() * size_of::<u32>()
    }

    pub(super) fn product<const ADD: bool, const N: usize, Cfg: Gf2mWideConfig<N>>(
        &mut self,
        a: &MatView<'_, Gf2mWide<N, Cfg>>,
        b: &MatView<'_, Gf2mWide<N, Cfg>>,
        out: &mut MatViewMut<'_, Gf2mWide<N, Cfg>>,
        options: Option<SkinnyOutputGemm>,
    ) -> bool {
        let (m, k, n) = (a.rows(), a.cols(), b.cols());
        let packing = Packing::new(Cfg::M, Cfg::MODULUS[0]);
        let Some(plan) = Plan::new(&GemmShape { m, k, n }, &packing, options) else {
            return false;
        };
        if Cfg::M == 4 && n <= u32::BITS as usize / packing.slot_bits {
            packing.quartic_u32_gemm::<ADD, N, Cfg>(a, b, plan.group_depth, out, self);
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
                let dst = &mut self.coefficients[start..start + (bottom - row) * width];
                for (i, dst) in (row..bottom).zip(dst.chunks_exact_mut(width)) {
                    for (dst, value) in dst.iter_mut().zip(&a.row_slice(i)[depth..depth + width]) {
                        *dst = value.words()[0] as u8;
                    }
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

            for depth in (0..k).step_by(plan.group_depth) {
                let end = depth + plan.group_depth.min(k - depth);
                let tables = &mut storage[..(end - depth) * table_stride];
                for (p, table) in (depth..end).zip(tables.chunks_exact_mut(table_stride)) {
                    Packing::table(&b.row_slice(p)[col..col + cols], table, words);
                }

                accumulate::<N, Cfg>(
                    &self.coefficients[depth * m..end * m],
                    tables,
                    words,
                    end - depth,
                    &mut self.sums,
                );
            }
            for (i, packed) in self.sums.chunks_exact(words).enumerate() {
                Packing::widen::<ADD, N, Cfg>(packed, &mut out.row_slice_mut(i)[col..col + cols]);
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
        /// The hook declined and dispatch continued.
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

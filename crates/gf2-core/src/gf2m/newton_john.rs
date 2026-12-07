//! Packed row tables for owned, one-word binary extension products.

use std::alloc::Layout;

use super::byte_table::GemmShape;
use super::{Gf2mWide, Gf2mWideConfig};
use crate::compute::HostCaches;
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
        &self,
        b_row: &[Gf2mWide<N, Cfg>],
        table: &mut [u64],
        words: usize,
    ) {
        table[..words].fill(0);
        for (dst, residues) in table[words..2 * words]
            .iter_mut()
            .zip(b_row.chunks(self.slots))
        {
            *dst = residues.iter().enumerate().fold(0, |word, (i, value)| {
                word | (value.words()[0] << (i * self.slot_bits))
            });
        }

        // Direct coefficient order: T[2^r + s] = T[2^r] XOR T[s].
        for bit in 1..self.degree {
            let basis = 1 << bit;
            let (earlier, block) = table.split_at_mut(basis * words);
            let (power, sums) = block[..basis * words].split_at_mut(words);
            for (dst, &src) in power.iter_mut().zip(&earlier[(basis / 2) * words..]) {
                *dst = self.times_x(src);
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

    fn widen<const N: usize, Cfg: Gf2mWideConfig<N>>(
        &self,
        packed: &[u64],
        out: &mut [Gf2mWide<N, Cfg>],
    ) {
        let mask = (self.order - 1) as u64;
        for (&word, residues) in packed.iter().zip(out.chunks_mut(self.slots)) {
            for (i, dst) in residues.iter_mut().enumerate() {
                let mut words = [0; N];
                words[0] = (word >> (i * self.slot_bits)) & mask;
                *dst = Gf2mWide::from_words(words);
            }
        }
    }

    /// One packed 32-bit result per lookup, indexed directly by the wide left residue.
    fn quartic_u32_gemm<const N: usize, Cfg: Gf2mWideConfig<N>>(
        &self,
        a: &[Gf2mWide<N, Cfg>],
        b: &[Gf2mWide<N, Cfg>],
        shape: &GemmShape,
        word_group_depth: usize,
        out: &mut [Gf2mWide<N, Cfg>],
    ) {
        let GemmShape { m, k, n } = *shape;
        // Two 16-entry u32 tables fit in the planned space of one u64 table.
        let depth = k.min(word_group_depth.saturating_mul(2));
        let mut storage = vec![[0u32; 16]; depth];
        let mut sums = vec![0u32; m];
        for (slab, right) in b.chunks(depth * n).enumerate() {
            let tables = &mut storage[..right.len() / n];
            for (row, table) in right.chunks_exact(n).zip(tables.iter_mut()) {
                let mut wide = [0; 16];
                self.table(row, &mut wide, 1);
                *table = wide.map(|entry| entry as u32);
            }

            let start = slab * depth;
            for (left, sum) in a.chunks_exact(k).zip(&mut sums) {
                let mut acc = *sum;
                for (coefficient, table) in left[start..].iter().zip(tables.iter()) {
                    acc ^= table[(coefficient.words()[0] & 0xf) as usize];
                }
                *sum = acc;
            }
        }
        for (sum, row) in sums.into_iter().zip(out.chunks_exact_mut(n)) {
            self.widen(&[u64::from(sum)], row);
        }
    }
}

struct Workspace {
    tile_cols: usize,
    group_depth: usize,
    table_words: usize,
    output_words: usize,
}

impl Workspace {
    fn plan(
        shape: &GemmShape,
        packing: &Packing,
        lengths: [usize; 3],
        options: Option<SkinnyOutputGemm>,
    ) -> Option<Self> {
        let GemmShape { m, k, n } = *shape;
        if m == 0
            || k == 0
            || n == 0
            || [m.checked_mul(k)?, k.checked_mul(n)?, m.checked_mul(n)?] != lengths
        {
            return None;
        }

        let options = options.unwrap_or_else(|| tuning::active().gemm().skinny_output());
        let limits = skinny_output_params(packing.degree, tuning::host_caches());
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
            let budget = max_bytes.max(group_bytes);
            (
                row_words.min(line_words.max(1)).min(budget / group_bytes),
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
        Layout::array::<u64>(table_words).ok()?;
        Layout::array::<u64>(output_words).ok()?;
        Some(Self {
            tile_cols,
            group_depth,
            table_words,
            output_words,
        })
    }
}

#[inline]
fn accumulate(coefficients: &[u8], tables: &[u64], order: usize, out: &mut [u64]) {
    match out {
        [word] => {
            let mut sum = *word;
            for (&index, table) in coefficients.iter().zip(tables.chunks_exact(order)) {
                sum ^= table[usize::from(index)];
            }
            *word = sum;
        }
        [low, high] => {
            let (mut low_sum, mut high_sum) = (*low, *high);
            let (entries, _) = tables.as_chunks::<2>();
            for (&index, table) in coefficients.iter().zip(entries.chunks_exact(order)) {
                let [low_product, high_product] = table[usize::from(index)];
                low_sum ^= low_product;
                high_sum ^= high_product;
            }
            (*low, *high) = (low_sum, high_sum);
        }
        row => {
            let words = row.len();
            for (&index, table) in coefficients.iter().zip(tables.chunks_exact(order * words)) {
                let start = usize::from(index) * words;
                for (sum, &value) in row.iter_mut().zip(&table[start..start + words]) {
                    *sum ^= value;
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
    options: Option<SkinnyOutputGemm>,
) -> bool {
    let packing = Packing::new(Cfg::M, Cfg::MODULUS[0]);
    let Some(workspace) = Workspace::plan(&shape, &packing, [a.len(), b.len(), out.len()], options)
    else {
        return false;
    };
    if Cfg::M == 4 && shape.n <= u32::BITS as usize / packing.slot_bits {
        packing.quartic_u32_gemm(a, b, &shape, workspace.group_depth, out);
        return true;
    }

    let a: Vec<_> = a.iter().map(|value| value.words()[0] as u8).collect();
    let mut table_storage = vec![0; workspace.table_words];
    let mut packed_out = Vec::with_capacity(workspace.output_words);
    let GemmShape { m, k, n } = shape;

    for col in (0..n).step_by(workspace.tile_cols) {
        let cols = workspace.tile_cols.min(n - col);
        let words = cols.div_ceil(packing.slots);
        packed_out.clear();
        packed_out.resize(m * words, 0);
        let table_stride = packing.order * words;

        for depth in (0..k).step_by(workspace.group_depth) {
            let end = depth + workspace.group_depth.min(k - depth);
            let tables = &mut table_storage[..(end - depth) * table_stride];
            for (p, table) in (depth..end).zip(tables.chunks_exact_mut(table_stride)) {
                let start = p * n + col;
                packing.table(&b[start..start + cols], table, words);
            }

            for (left, row) in a.chunks_exact(k).zip(packed_out.chunks_exact_mut(words)) {
                accumulate(&left[depth..end], tables, packing.order, row);
            }
        }
        for (packed, row) in packed_out.chunks_exact(words).zip(out.chunks_exact_mut(n)) {
            packing.widen(packed, &mut row[col..col + cols]);
        }
    }
    true
}

#[cfg(any(test, feature = "test-support"))]
mod observation {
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
        static LAST: Cell<Option<SmallDegreeGemmRoute>> = const { Cell::new(None) };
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

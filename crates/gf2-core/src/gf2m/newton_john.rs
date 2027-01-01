//! Packed row tables for one-word binary extension products.

use std::alloc::Layout;
use std::marker::PhantomData;
use std::num::NonZeroUsize;

use super::byte_table::GemmShape;
use super::{Gf2mByte, Gf2mWide, Gf2mWideConfig};
use crate::compute::HostCaches;
use crate::field::matrix::{MatView, MatViewMut};
use crate::field::resources::ResourceMarker;
use crate::field::FiniteField;
use crate::kernels::ops::bind_xor_table_rows_accumulate;
use crate::reference::Routes;
use crate::tuning::{self, SkinnyOutputGemm, SkinnyOutputParams, SkinnyOutputRoute};

mod square_product;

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

#[cfg(test)]
thread_local! {
    pub(crate) static ROW_TABLE_BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Cost of the direct field arithmetic a fused update replaces. Admission
/// counts one for every arithmetic operation, load and store of either route.
pub(super) struct DirectCost {
    /// One term of an inner product.
    pub(super) term: u128,
    /// Closing an inner product and scaling both summands by a unit.
    pub(super) cell: u128,
    /// One reduced product added to a stored element.
    pub(super) update: u128,
    /// Every product also resolves the calling thread's bound tables, which
    /// the counts leave out.
    pub(super) bound_tables: bool,
}

impl DirectCost {
    /// Unreduced carry-less products. A cell joins two accumulators (3),
    /// reduces (15), forms two unit products (6 each) and adds. An update
    /// takes three products, two shifts, two reduction XORs and a mask.
    const CARRYLESS: Self = Self {
        term: 4,
        cell: 31,
        update: 12,
        bound_tables: false,
    };
    /// Split-table products: table address, mask, shift, two lookups, XOR.
    const SPLIT_TABLE: Self = Self {
        term: 9,
        cell: 13,
        update: 10,
        bound_tables: true,
    };
}

/// Residues occupying a single packed lane of a Newton–John table.
pub(super) trait PackedResidue: FiniteField {
    /// Identifies the field. A [`TypeWitness`] keeps the degree and modulus
    /// compile-time constants for carriers whose type fixes the field.
    type Witness<'a>: Copy
    where
        Self: 'a;
    const DIRECT: DirectCost = DirectCost::CARRYLESS;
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

impl<const N: usize, Cfg: Gf2mWideConfig<N>, R: crate::field::resources::ResourceMarker>
    PackedResidue for Gf2mWide<N, Cfg, R>
{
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
        let element = Self::from_words_unchecked(words);
        if ADD {
            *self += element;
        } else {
            *self = element;
        }
    }
}

impl<Cfg: Gf2mWideConfig<1>, R: ResourceMarker> PackedResidue for Gf2mByte<Cfg, R> {
    type Witness<'a> = TypeWitness<Self>;
    const DIRECT: DirectCost = DirectCost::SPLIT_TABLE;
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
        #[cfg(test)]
        ROW_TABLE_BUILDS.with(|count| count.set(count.get() + 1));
        table[..words].fill(0);
        let chunks = b_row.chunks_exact(packing.slots);
        let tail = chunks.remainder();
        let (full, padding) = table[words..2 * words].split_at_mut(chunks.len());
        for (dst, residues) in full.iter_mut().zip(chunks) {
            *dst = F::pack(w, residues);
        }
        // Words past the tail feed only lanes beyond the tile, which widening
        // never reads, so they keep whatever an earlier row left there.
        if let Some(word) = padding.first_mut().filter(|_| !tail.is_empty()) {
            *word = F::pack(w, tail);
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
    // Balance packed words per lookup against the number of resident
    // coefficient tables, rounding up to at least a cache line.
    fn balanced_words(budget: usize, group_bytes: usize, line_words: usize) -> usize {
        (budget / group_bytes)
            .isqrt()
            .next_power_of_two()
            .max(line_words)
    }

    fn new(
        routes: Routes,
        shape: &GemmShape,
        packing: &Packing,
        options: Option<SkinnyOutputGemm>,
    ) -> Option<Self> {
        let GemmShape { m, k, n } = *shape;
        if m == 0 || k == 0 || n == 0 {
            return None;
        }

        let options = options.unwrap_or_else(|| tuning::skinny_output(routes));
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
            let balanced = Self::balanced_words(budget, group_bytes, line_words);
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

struct GroupedPlan {
    coefficients: usize,
    entries: usize,
    group_depth: usize,
    groups: usize,
    entry_bytes: usize,
    tile_cols: usize,
    block_rows: usize,
    table_allocation: usize,
    backend: crate::reference::BitBackend,
}

impl GroupedPlan {
    fn new(
        routes: Routes,
        n: usize,
        packing: &Packing,
        options: SkinnyOutputGemm,
        caches: HostCaches,
    ) -> Option<Self> {
        if n == 0 || options.route == SkinnyOutputRoute::Baseline {
            return None;
        }
        let max_coefficients = u8::BITS as usize / packing.degree;
        if max_coefficients == 1 {
            let plan = Self::with_coefficients(routes, n, packing, 1, options, caches)?;
            return (options.route == SkinnyOutputRoute::ForceSkinny || plan.beats_split_lookup(n))
                .then_some(plan);
        }
        (2..=max_coefficients)
            .rev()
            .find_map(|g| Self::with_coefficients(routes, n, packing, g, options, caches))
    }

    fn beats_split_lookup(&self, n: usize) -> bool {
        let tiles = n.div_ceil(self.tile_cols) as u128;
        let slabs = self.groups.div_ceil(self.group_depth) as u128;
        let n = n as u128;
        // Logical bytes per tile, after cancelling one square dimension:
        // one entry and key per selection, three entries per build, two per slab pass.
        let entry_traffic = n + 3 * self.entries as u128 + 2 * slabs;
        let tiled = tiles * (self.entry_bytes as u128 * entry_traffic + n);
        // The byte product looks up a low and a high nibble for each result lane.
        tiled < 2 * n * n
    }

    fn with_coefficients(
        routes: Routes,
        n: usize,
        packing: &Packing,
        coefficients: usize,
        options: SkinnyOutputGemm,
        caches: HostCaches,
    ) -> Option<Self> {
        let entries = 1 << (coefficients * packing.degree);
        #[cfg(feature = "simd")]
        let vector_words = crate::simd::maybe_simd().map_or(1, |bundle| bundle.vector_words);
        #[cfg(not(feature = "simd"))]
        let vector_words = 1;
        let entry_bytes = caches
            .line
            .max(vector_words * WORD_BYTES)
            .checked_next_power_of_two()?;
        let words = entry_bytes / WORD_BYTES;
        let tile_cols = words.checked_mul(packing.slots)?;
        let table_bytes = entry_bytes.checked_mul(entries)?;
        let private_bytes = options.max_bytes.map_or(caches.l2, NonZeroUsize::get);
        let slab_bytes = options.slab_bytes.map_or(caches.l2 / 4, NonZeroUsize::get);
        let shared = skinny_output_params(packing.degree, caches);
        let limits = SkinnyOutputParams {
            // Charge two reads and a store per entry against the saved lookups.
            min_rows: if coefficients == 1 {
                shared.min_rows
            } else {
                (3 * entries).div_ceil(coefficients - 1)
            },
            max_cols: usize::MAX,
            cols_per_group: tile_cols,
            bytes_per_group: table_bytes,
            max_bytes: slab_bytes,
            ..shared
        };
        if options.route == SkinnyOutputRoute::Auto
            && (!limits.admits_minima((n, n, n), options)
                || options.max_cols.is_some_and(|cap| n > cap.get())
                || !limits.fits(n, n.min(tile_cols), options))
        {
            return None;
        }

        // Keep the high-coefficient multiples, slab, right input strips and at
        // least one accumulator row with its slab indices in private cache.
        let high_bytes = if coefficients > 1 {
            packing.order.checked_mul(entry_bytes)?
        } else {
            0
        };
        let available = private_bytes.checked_sub(high_bytes)?;
        let group_bytes = table_bytes.checked_add(coefficients.checked_mul(tile_cols)?)?;
        let groups = n.div_ceil(coefficients);
        let group_depth = groups
            .min(slab_bytes / table_bytes)
            .min(available.checked_sub(entry_bytes)? / group_bytes.checked_add(1)?);
        if group_depth == 0 {
            return None;
        }
        let block_rows =
            n.min((available - group_depth * group_bytes) / entry_bytes.checked_add(group_depth)?);
        let table_words = group_depth.checked_mul(table_bytes / WORD_BYTES)?;
        let table_allocation = table_words.checked_add(words - 1)?;
        Layout::array::<u64>(table_allocation).ok()?;
        Layout::array::<u64>(n.checked_mul(words)?).ok()?;
        Layout::array::<u8>(n.checked_mul(groups)?).ok()?;
        Some(Self {
            coefficients,
            entries,
            group_depth,
            groups,
            entry_bytes,
            tile_cols,
            block_rows,
            table_allocation,
            backend: routes.bit_backend,
        })
    }

    fn pack_indices<const G: usize, Cfg: Gf2mWideConfig<1>, R: ResourceMarker>(
        &self,
        a: &[Gf2mByte<Cfg, R>],
        n: usize,
        indices: &mut [u8],
    ) {
        let index = |digits: &[u8; G]| digits.iter().rev().fold(0, |key, &d| (key << Cfg::M) | d);
        for start in (0..self.groups).step_by(self.group_depth) {
            let depth = self.group_depth.min(self.groups - start);
            let slab = &mut indices[start * n..(start + depth) * n];
            let first = start * G;
            let end = n.min((start + depth) * G);
            for (src, dst) in Gf2mByte::as_byte_slice(a)
                .chunks_exact(n)
                .zip(slab.chunks_exact_mut(depth))
            {
                let (groups, tail) = src[first..end].as_chunks::<G>();
                for (digits, key) in groups.iter().zip(dst.iter_mut()) {
                    *key = index(digits);
                }
                if !tail.is_empty() {
                    let mut padded = [0; G];
                    padded[..tail.len()].copy_from_slice(tail);
                    dst[groups.len()] = index(&padded);
                }
            }
        }
    }

    fn product<Cfg: Gf2mWideConfig<1>, R: ResourceMarker>(
        &self,
        w: TypeWitness<Gf2mByte<Cfg, R>>,
        a: &[Gf2mByte<Cfg, R>],
        b: &[Gf2mByte<Cfg, R>],
        out: &mut [Gf2mByte<Cfg, R>],
        n: usize,
        indices: &mut Vec<u8>,
    ) {
        let words = self.entry_bytes / WORD_BYTES;
        let order = 1 << Cfg::M;
        let table_words = words * self.entries;
        indices.resize(n * self.groups, 0);
        match self.coefficients {
            1 => self.pack_indices::<1, _, _>(a, n, indices),
            2 => self.pack_indices::<2, _, _>(a, n, indices),
            3 => self.pack_indices::<3, _, _>(a, n, indices),
            4 => self.pack_indices::<4, _, _>(a, n, indices),
            _ => unreachable!("byte indices hold at most four extension-field coefficients"),
        }
        let mut storage = vec![0u64; self.table_allocation];
        let offset = storage.as_ptr().align_offset(self.entry_bytes);
        let tables = &mut storage[offset..];
        let mut high = vec![
            0;
            if self.coefficients > 1 {
                order * words
            } else {
                0
            }
        ];
        let mut sums = vec![0; n * words];
        let accumulate =
            bind_xor_table_rows_accumulate(Routes::AUTOMATIC.with_bit_backend(self.backend), words);
        for col in (0..n).step_by(self.tile_cols) {
            let cols = self.tile_cols.min(n - col);
            sums.fill(0);
            for start in (0..self.groups).step_by(self.group_depth) {
                let depth = self.group_depth.min(self.groups - start);
                let tables = &mut tables[..depth * table_words];
                for (g, table) in (start..).zip(tables.chunks_exact_mut(table_words)) {
                    let p = g * self.coefficients;
                    let row = |r: usize| &b[r * n + col..][..cols];
                    let mut prefix = order * words;
                    Packing::table(w, row(p), &mut table[..prefix], words);
                    // A zero-padded index only reaches the populated prefix.
                    for r in p + 1..n.min(p + self.coefficients) {
                        Packing::table(w, row(r), &mut high, words);
                        let (low, combined) = table[..prefix * order].split_at_mut(prefix);
                        extend_table(low, &high, combined, words);
                        prefix *= order;
                    }
                }
                let slab = &indices[start * n..(start + depth) * n];
                for (rows, keys) in sums
                    .chunks_mut(self.block_rows * words)
                    .zip(slab.chunks(self.block_rows * depth))
                {
                    accumulate(rows, words, keys, depth, tables, self.entries);
                }
            }
            for (packed, row) in sums.chunks_exact(words).zip(out.chunks_exact_mut(n)) {
                Packing::widen::<false, _>(w, packed, &mut row[col..col + cols]);
            }
        }
    }
}

fn extend_table(low: &[u64], high: &[u64], combined: &mut [u64], words: usize) {
    #[inline(always)]
    fn fill(low: &[u64], high: &[u64], combined: &mut [u64], words: usize) {
        for (block, multiple) in combined
            .chunks_exact_mut(low.len())
            .zip(high[words..].chunks_exact(words))
        {
            for (entry, lower) in block.chunks_exact_mut(words).zip(low.chunks_exact(words)) {
                for ((dst, &x), &y) in entry.iter_mut().zip(lower).zip(multiple) {
                    *dst = x ^ y;
                }
            }
        }
    }
    match words {
        4 => fill(low, high, combined, 4),
        8 => fill(low, high, combined, 8),
        16 => fill(low, high, combined, 16),
        _ => fill(low, high, combined, words),
    }
}

enum SquareRetry {
    Rows(SkinnyOutputGemm),
    Grouped(GroupedPlan),
}

fn square_retry(
    routes: Routes,
    n: usize,
    packing: &Packing,
    mut options: SkinnyOutputGemm,
    caches: HostCaches,
) -> Option<SquareRetry> {
    if options.route != SkinnyOutputRoute::Auto {
        return None;
    }
    let private_bytes = options.max_bytes.map_or(caches.l2, NonZeroUsize::get);
    if n.checked_mul(n)? <= private_bytes / 2 {
        let limits = skinny_output_params(packing.degree, caches);
        let slab = options
            .slab_bytes
            .map_or(limits.max_bytes, NonZeroUsize::get);
        let budget = slab.min(
            options
                .max_bytes
                .map_or(limits.max_bytes, NonZeroUsize::get),
        );
        let words = Plan::balanced_words(slab, limits.bytes_per_group, caches.line / WORD_BYTES);
        options.max_cols = options
            .max_cols
            .or(NonZeroUsize::new(words.saturating_mul(packing.slots)));
        options.max_bytes = NonZeroUsize::new(budget);
        Some(SquareRetry::Rows(options))
    } else {
        GroupedPlan::new(routes, n, packing, options, caches).map(SquareRetry::Grouped)
    }
}

/// Check the same plans before gathering views. Only byte storage
/// offers a second plan for squares.
pub(super) fn admitted(
    routes: Routes,
    degree: usize,
    modulus: u64,
    shape: GemmShape,
    byte_storage: bool,
) -> bool {
    let packing = Packing::new(degree, modulus);
    if Plan::new(routes, &shape, &packing, None).is_some() {
        return true;
    }
    let GemmShape { m, k, n } = shape;
    if !byte_storage || n == 0 || m != n || k != n {
        return false;
    }
    match square_retry(
        routes,
        n,
        &packing,
        tuning::skinny_output(routes),
        tuning::host_caches(),
    ) {
        Some(SquareRetry::Rows(options)) => {
            Plan::new(routes, &shape, &packing, Some(options)).is_some()
        }
        Some(SquareRetry::Grouped(_)) => true,
        None => false,
    }
}

/// Offers the shared plan first, then cache-resident rows or tiled groups for squares.
pub(super) fn try_byte_gemm<Cfg: Gf2mWideConfig<1>, R: ResourceMarker>(
    routes: Routes,
    w: TypeWitness<Gf2mByte<Cfg, R>>,
    a: &[Gf2mByte<Cfg, R>],
    b: &[Gf2mByte<Cfg, R>],
    shape: GemmShape,
    out: &mut [Gf2mByte<Cfg, R>],
    mut scratch: Option<&mut crate::field::panel_gemm::WorkspacePart>,
) -> bool {
    if Cfg::M >= u8::BITS as usize {
        return false;
    }
    let GemmShape { m, k, n } = shape;
    let scalar = super::wide_config::scalar_dispatch::<1, Cfg>();
    let accepted = !scalar && try_gemm(routes, w, a, b, shape, out);
    #[cfg(any(test, feature = "test-support"))]
    record_route(accepted);
    if accepted || scalar {
        return accepted;
    }
    if m != n
        || k != n
        || n == 0
        || n.checked_mul(n) != Some(a.len())
        || b.len() != a.len()
        || out.len() != a.len()
    {
        return false;
    }
    let options = tuning::skinny_output(routes);
    let caches = tuning::host_caches();
    let packing = Packing::new(Cfg::M, Cfg::MODULUS[0]);
    let plan = match square_retry(routes, n, &packing, options, caches) {
        None => return false,
        Some(SquareRetry::Grouped(plan)) => plan,
        Some(SquareRetry::Rows(options)) => {
            let accepted = Workspace::default().product::<false, _>(
                routes,
                w,
                &MatView::from_rows(a, n),
                &MatView::from_rows(b, n),
                &mut MatViewMut::from_rows(out, n),
                Some(options),
            );
            #[cfg(any(test, feature = "test-support"))]
            record_route(accepted);
            return accepted;
        }
    };
    if plan.coefficients == 1
        && square_product::try_product(
            routes,
            [a, b],
            out,
            n,
            options,
            caches,
            scratch.as_deref_mut(),
        )
    {
        return true;
    }
    let mut local = Vec::new();
    let indices = super::byte_table::lent_bytes::<Gf2mByte<Cfg, R>>(scratch)
        .map_or(&mut local, |[left, _, _]| left);
    plan.product(w, a, b, out, n, indices);
    #[cfg(any(test, feature = "test-support"))]
    observation::LAST.set(Some(SmallDegreeGemmRoute::Grouped {
        coefficients: plan.coefficients,
    }));
    true
}

pub(super) fn try_gemm<F: PackedResidue>(
    routes: Routes,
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
        routes,
        w,
        &MatView::from_rows(a, k),
        &MatView::from_rows(b, n),
        &mut MatViewMut::from_rows(out, n),
        None,
    )
}

#[cfg(not(verify_lean))]
pub(super) fn try_schur<F: super::elimination::ByteCarrier>(
    routes: Routes,
    w: F::Witness<'_>,
    a: &MatView<'_, F>,
    b: &MatView<'_, F>,
    out: &mut MatViewMut<'_, F>,
    scratch: Option<&mut crate::field::panel_gemm::WorkspacePart>,
) -> bool {
    use super::elimination::{schur, view_in_field, with_scratch, Scratch};

    let mut options = tuning::skinny_output(routes);
    if F::degree(w) == 8 && options.route != SkinnyOutputRoute::ForceSkinny {
        return with_scratch(scratch, w, |w, s| schur(routes, w, a, b, out, s));
    }
    let (m, k, n) = (a.rows(), a.cols(), b.cols());
    if options.route == SkinnyOutputRoute::Baseline
        || !routes.fused_admission.admits((m, k, n), || {
            // Each inner index builds one table and reads it once per row,
            // a vector of words at a time.
            let degree = F::degree(w);
            let lanes = (crate::gf256_region(false).gemm_strip / WORD_BYTES).max(1);
            let vectors = n.div_ceil(slots_per_word(degree)).div_ceil(lanes) as u128;
            let narrow = degree == 4 && n <= u32::BITS as usize / degree;
            let (m, k, n) = (m as u128, k as u128, n as u128);
            // Zero and one, then a shifted and reduced entry per basis
            // element, then XORs of two entries.
            let basis = degree as u128 - 1;
            let build = 2 + 8 * basis + 4 * ((1 << degree) - 2 - basis);
            // Every coefficient is copied, then masked, scaled and offset
            // to its table entry. Narrow quartics index the left operand in
            // place and convert each table of sixteen words.
            let left = if narrow {
                32 * k + 3 * m * k
            } else {
                6 * m * k
            };
            let packed = k * vectors * (build + 2 * m) + left + 3 * k * n + 5 * m * n;
            options.route == SkinnyOutputRoute::ForceSkinny
                || m * n * (F::DIRECT.term * k + F::DIRECT.cell) > packed
        })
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
        s.wide
            .product::<true, F>(routes, w, a, b, out, Some(options))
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
        routes: Routes,
        w: F::Witness<'_>,
        a: &MatView<'_, F>,
        b: &MatView<'_, F>,
        out: &mut MatViewMut<'_, F>,
        options: Option<SkinnyOutputGemm>,
    ) -> bool {
        let (m, k, n) = (a.rows(), a.cols(), b.cols());
        let packing = Packing::new(F::degree(w), F::modulus_low(w));
        let Some(plan) = Plan::new(routes, &GemmShape { m, k, n }, &packing, options) else {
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
            let accumulate = bind_xor_table_rows_accumulate(routes, words);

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
        /// Product reconstructed from coprime polynomial residues and infinity.
        Crt,
        /// Product interpolated over a proper subfield.
        Tower,
        /// A group of one or more coefficients indexes a tiled packed table.
        Grouped {
            /// Number of left coefficients per lookup.
            coefficients: usize,
        },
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernels::ops::{SCALAR_BINDINGS, SIMD_BINDINGS};
    use crate::reference::BitBackend;

    struct Config<const DEGREE: usize, const MODULUS: u64>;

    impl<const DEGREE: usize, const MODULUS: u64> Gf2mWideConfig<1> for Config<DEGREE, MODULUS> {
        const M: usize = DEGREE;
        const MODULUS: [u64; 1] = [MODULUS];
    }

    #[test]
    fn short_rows_widen_from_their_own_words() {
        type Byte = Gf2mByte<Config<4, 9>>;
        let words = 8;
        let mut table = vec![u64::MAX; 16 * words];
        for cols in [1, 15, 16, 17, 63, 64, 65] {
            let row: Vec<Byte> = (0..cols).map(|j| Byte::new((j % 15 + 1) as u8)).collect();
            // Stale words past the row stand for an earlier, wider tile.
            table.fill(u64::MAX);
            Packing::table(TypeWitness::new(), &row, &mut table, words);
            // Entry 1 is the row itself; its widened lanes reproduce it exactly.
            let mut widened = vec![Byte::new(0); cols];
            Packing::widen::<false, _>(TypeWitness::new(), &table[words..2 * words], &mut widened);
            assert_eq!(widened, row, "cols={cols}");
        }
    }

    const CACHES: HostCaches = HostCaches {
        line: 64,
        l1d: 32 << 10,
        l2: 512 << 10,
    };

    #[test]
    fn quadratic_group_width_follows_reuse_and_slab_capacity() {
        let packing = Packing::new(2, 3);
        let width = |n, slab_bytes| {
            let options = SkinnyOutputGemm {
                slab_bytes: NonZeroUsize::new(slab_bytes),
                ..SkinnyOutputGemm::default()
            };
            GroupedPlan::new(Routes::AUTOMATIC, n, &packing, options, CACHES)
                .map(|p| p.coefficients)
        };
        for (n, expected) in [
            (47, None),
            (48, Some(2)),
            (95, Some(2)),
            (96, Some(3)),
            (255, Some(3)),
            (256, Some(4)),
        ] {
            assert_eq!(width(n, CACHES.l2 / 4), expected);
        }
        for (entries, expected) in [(256, Some(4)), (255, Some(3)), (63, Some(2)), (15, None)] {
            assert_eq!(width(1024, entries * CACHES.line), expected);
        }
    }

    #[test]
    fn single_table_reuse_must_cover_slab_passes() {
        let packing = Packing::new(7, 3);
        let width = |tables| {
            let options = SkinnyOutputGemm {
                slab_bytes: NonZeroUsize::new(tables * packing.order * CACHES.line),
                ..SkinnyOutputGemm::default()
            };
            GroupedPlan::new(Routes::AUTOMATIC, 1024, &packing, options, CACHES)
                .map(|p| p.coefficients)
        };
        assert_eq!(width(1), None);
        assert_eq!(width(8), Some(1));
    }

    fn check_diagonal<Cfg: Gf2mWideConfig<1>>(
        n: usize,
        multiply: impl FnOnce(&[Gf2mByte<Cfg>], &[Gf2mByte<Cfg>], &mut [Gf2mByte<Cfg>]),
    ) {
        let mut seed = 0x9eed_0046;
        let mut random = || Gf2mByte::<Cfg>::new(crate::rng::splitmix64(&mut seed) as u8);
        let left: Vec<_> = (0..n * n).map(|_| random()).collect();
        let mut right = vec![Gf2mByte::new(0); n * n];
        for j in 0..n {
            right[j * n + j] = random();
        }
        let mut out = vec![Gf2mByte::new(15); n * n];
        multiply(&left, &right, &mut out);
        for (i, dst) in out.iter().enumerate() {
            let j = i % n;
            let wide = Gf2mWide::<1, Cfg>::from;
            assert_eq!(
                u64::from(dst.value()),
                (wide(left[i]) * wide(right[j * n + j])).words()[0]
            );
        }
    }

    fn check_extension<Cfg: Gf2mWideConfig<1>>() {
        let options = SkinnyOutputGemm {
            route: SkinnyOutputRoute::ForceSkinny,
            ..SkinnyOutputGemm::default()
        };
        for n in [1, 63, 64, 65, 257] {
            for backend in [
                BitBackend::Automatic,
                BitBackend::Scalar,
                BitBackend::SimdFrom(0),
            ] {
                let routes = Routes::AUTOMATIC.with_bit_backend(backend);
                let bound = [&SCALAR_BINDINGS, &SIMD_BINDINGS];
                bound.iter().for_each(|cell| cell.set(0));
                check_diagonal::<Cfg>(n, |left, right, out| {
                    let operands = [left, right];
                    assert!(square_product::try_product(
                        routes, operands, out, n, options, CACHES, None
                    ));
                });
                let simd = crate::simd::maybe_simd().is_some();
                let [scalar, vector] = bound.map(|cell| cell.get() > 0);
                match backend {
                    BitBackend::Automatic => {}
                    BitBackend::Scalar => assert!(scalar && !vector),
                    BitBackend::SimdFrom(_) => assert!(scalar != simd && vector == simd),
                }
            }
        }
    }

    #[test]
    fn forced_extension_products_match_wide_across_tile_tails() {
        check_extension::<Config<3, 5>>();
        check_extension::<Config<4, 9>>();
        check_extension::<Config<5, 5>>();
        check_extension::<Config<6, 3>>();
    }

    fn check_forced_groups<Cfg: Gf2mWideConfig<1>>(coefficients: usize) {
        let packing = Packing::new(Cfg::M, Cfg::MODULUS[0]);
        let table_bytes = (1 << (Cfg::M * coefficients)) * CACHES.line;
        let options = SkinnyOutputGemm {
            route: SkinnyOutputRoute::ForceSkinny,
            slab_bytes: NonZeroUsize::new(2 * table_bytes),
            max_bytes: NonZeroUsize::new(2 * table_bytes + (4 << 10)),
            ..SkinnyOutputGemm::default()
        };
        for n in [0, 1, 15, 16, 17, 63, 64, 65, 256, 257, 258, 259] {
            let plan = GroupedPlan::new(Routes::AUTOMATIC, n, &packing, options, CACHES);
            if n == 0 {
                assert!(plan.is_none());
                continue;
            }
            let plan = plan.unwrap();
            assert_eq!(plan.coefficients, coefficients);
            if n == 257 {
                assert!(plan.block_rows < n);
                assert!(
                    !n.is_multiple_of(plan.tile_cols)
                        && !plan.groups.is_multiple_of(plan.group_depth)
                );
            }
            check_diagonal::<Cfg>(n, |left, right, out| {
                plan.product(TypeWitness::new(), left, right, out, n, &mut Vec::new());
            });
        }
    }

    #[test]
    fn forced_groups_match_wide_across_tile_and_slab_tails() {
        check_forced_groups::<Config<2, 3>>(4);
        check_forced_groups::<Config<3, 5>>(2);
        check_forced_groups::<Config<4, 9>>(2);
    }
}
